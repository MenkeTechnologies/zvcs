use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use gix::bstr::ByteSlice;
use std::io::{Read, Write};
use std::process::ExitCode;

use gix::hash::ObjectId;
use gix::prelude::ObjectIdExt;
use gix::revision::walk::Sorting;
use gix::traverse::commit::simple::CommitTimeOrder;

use super::log::{approxidate, get_commit_format, rev_list_pretty_body, wildmatch, Pretty};
use super::list_objects_filter::{self, Situation, LOFR_DO_SHOW, LOFR_MARK_SEEN, LOFR_SKIP_TREE};
use crate::revfilter::{compile_patterns, CommitFilter, Dialect};

/// The usage block stock git prints on a usage error, verbatim. git exits 129
/// for these, not 1, so the block travels with an explicit exit code rather
/// than through `anyhow`.
const USAGE: &str = r"usage: git rev-list [<options>] <commit>... [--] [<path>...]

  limiting output:
    --max-count=<n>
    --max-age=<epoch>
    --min-age=<epoch>
    --sparse
    --no-merges
    --min-parents=<n>
    --no-min-parents
    --max-parents=<n>
    --no-max-parents
    --remove-empty
    --all
    --branches
    --tags
    --remotes
    --stdin
    --exclude-hidden=[fetch|receive|uploadpack]
    --quiet
  ordering output:
    --topo-order
    --date-order
    --reverse
  formatting output:
    --parents
    --children
    --objects | --objects-edge
    --disk-usage[=human]
    --unpacked
    --header | --pretty
    --[no-]object-names
    --abbrev=<n> | --no-abbrev
    --abbrev-commit
    --left-right
    --count
    -z
  special purpose:
    --bisect
    --bisect-vars
    --bisect-all
";

/// Print the usage block and return git's usage exit code.
fn usage_error() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// Print a `fatal:` line and return git's fatal exit code.
fn fatal(message: &str) -> ExitCode {
    crate::fatal::write_report("fatal: ", message);
    ExitCode::from(128)
}

/// Whether `open_bitmap()` (pack-bitmap.c) would find a reachability bitmap to
/// load: a multi-pack bitmap or a pack bitmap in `objects/pack`. Only presence
/// is asked — see the `--use-bitmap-index` gate in [`rev_list`].
fn has_reachability_bitmap(repo: &gix::Repository) -> bool {
    let pack_dir = repo.objects.store_ref().path().join("pack");
    std::fs::read_dir(pack_dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".bitmap"))
    })
}

/// `test_bitmap_walk()` (pack-bitmap.c:2791-2860, git 2.55.0).
///
/// ```c
/// if (!(bitmap_git = prepare_bitmap_git(revs->repo)))
///         die(_("failed to load bitmap indexes"));
///
/// if (revs->pending.nr != 1)
///         die(_("you must specify exactly one commit to test"));
///
/// fprintf_ln(stderr, "Bitmap v%d test (%d entries%s, %d total)", …);
/// ```
///
/// The verification proper decompresses the named commit's bitmap, reports its
/// width, its `ewah_checksum()` and which pack or multi-pack index held it, then
/// walks the history for real and compares the two object sets:
///
/// ```text
/// Bitmap v1 test (5 entries loaded, 5 total)
/// Found bitmap for 'b3908a4b5db61d6adaaaaa08d672572d6240e199'. 64 bits / 7844dc46 checksum
/// Located via pack 'c0c20beec0f8cdfc7b825ef5cfe1edc2ed7667b6'.
/// OK!
/// ```
///
/// # The `Verifying bitmap entries` meter is not drawn
///
/// git's is not gated on a terminal — `is_foreground_fd()` (progress.c:106-110)
/// answers yes for a pipe or a file, since `tcgetpgrp()` fails on both — so
/// stock writes it into a redirected stderr as well. It is left out here for
/// the same reason `index-pack` leaves its meters out: this tree draws no
/// progress. Everything else on stderr is byte-for-byte what stock writes.
fn test_bitmap_walk(repo: &gix::Repository, seeds: &[Seed], pending: &[Pending]) -> Result<ExitCode> {
    let bitmapped = match open_bitmap(repo) {
        Ok(Some(bitmapped)) => bitmapped,
        // `error()` has already said what was wrong with the file; git's
        // `prepare_bitmap_git()` then hands back NULL and the caller dies.
        Ok(None) => return Ok(fatal("failed to load bitmap indexes")),
        Err(code) => return Ok(code),
    };

    // `revs->pending` holds the objects `handle_revision_arg()` queued, each
    // exactly as it was named and before any peeling. This tree splits that
    // list in two: an operand that is already a commit lands in `seeds`, a tag,
    // tree or blob lands in `pending`, and peeling a tag records the tag *and*
    // yields the commit underneath it, so one tag operand shows up once in each
    // list. Discounting the tags recovers git's count, and with a single
    // operand the first unpeeled object is the head of `pending` when there is
    // one and the seed otherwise.
    //
    // A tree or blob operand is recorded twice — once on the way through
    // `handle_commit()`'s tree arm and once by the `pend_non_commit()` retry —
    // so the list is read by object id. The cost is that two operands naming
    // the *same* tree count once here where git counts two, and say "doesn't
    // have an indexed bitmap" where git says "exactly one commit"; both are
    // 128, and both ways of writing it are a mistake.
    let mut named: Vec<&Pending> = Vec::new();
    for entry in pending {
        if !named.iter().any(|seen| seen.id == entry.id) {
            named.push(entry);
        }
    }
    let tags_peeled = named
        .iter()
        .filter(|entry| entry.kind == gix::object::Kind::Tag)
        .count();
    let pending_nr = seeds.len() + named.len() - tags_peeled;
    if pending_nr != 1 {
        return Ok(fatal("you must specify exactly one commit to test"));
    }
    let (root, uninteresting) = named.first().map_or_else(
        || {
            let seed = seeds.first().expect("one pending object, and it is the seed");
            (seed.id, seed.uninteresting)
        },
        |entry| (entry.id, entry.uninteresting),
    );

    let bitmap = bitmapped.bitmap();
    eprintln!(
        "Bitmap v{version} test ({entries} entries{loaded}, {total} total)",
        version = bitmap.version,
        entries = bitmap.entry_count,
        loaded = if bitmap.has_lookup_table() { "" } else { " loaded" },
        // `bitmap_total_entry_count()` sums the chain of multi-pack index
        // layers; a bitmap written by this tree is never incremental, so the
        // sum is the one file's own count.
        total = bitmap.entry_count,
    );

    let stored = bitmapped
        .index_position_of(&root)
        .and_then(|at| bitmap.bitmap_for(at).ok().flatten());
    let Some(stored) = stored else {
        return Ok(fatal(&format!("commit '{root}' doesn't have an indexed bitmap")));
    };

    eprintln!(
        "Found bitmap for '{root}'. {bits} bits / {checksum:08x} checksum",
        bits = stored.num_bits(),
        checksum = stored.checksum(),
    );
    eprintln!("{}", bitmapped.located_via());

    let result = stored.to_bitmap_words();
    // An operand written `^<rev>` is queued `UNINTERESTING`, and a walk whose
    // only tip is excluded shows nothing — so the comparison is against an
    // empty set, which is the mismatch git reports.
    let walked = if uninteresting {
        Ok(Vec::new())
    } else {
        walk_into_bitmap(repo, root, &bitmapped)
    };
    match walked {
        Err(message) => Ok(fatal(&message)),
        Ok(walked) => {
            if gix::odb::pack::bitmap_index::bitmap_words_equal(&result, &walked) {
                eprintln!("OK!");
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(fatal("mismatch in bitmap results"))
            }
        }
    }
}

/// The `.bitmap` `prepare_bitmap_git()` opened, with whichever index resolves
/// its two coordinate systems.
enum Bitmapped {
    /// One pack's bitmap, whose bits address pack positions — the pack read in
    /// offset order — and whose entries name commits by `.idx` position.
    Pack {
        bitmap: gix::odb::pack::bitmap_index::File,
        index: gix::odb::pack::index::File,
        /// Every object's pack offset, ascending; an object's bit is where its
        /// own offset sorts here, which is git's `offset_to_pack_pos()`.
        offsets: Vec<u64>,
    },
    /// A multi-pack index's bitmap, whose bits address pseudo-pack order and
    /// whose entries name commits by `OIDL` position.
    Midx {
        bitmap: gix::odb::pack::bitmap_index::File,
        index: gix::odb::pack::multi_index::File,
        /// `RIDX` inverted: the bit an object's lexicographic position takes.
        bit_of_lexicographic: Vec<u32>,
    },
}

impl Bitmapped {
    fn bitmap(&self) -> &gix::odb::pack::bitmap_index::File {
        match self {
            Bitmapped::Pack { bitmap, .. } | Bitmapped::Midx { bitmap, .. } => bitmap,
        }
    }

    /// Where `id` sorts in object-id order, which is how an entry names its
    /// commit — git's `nth_bitmap_object_oid()` read backwards.
    fn index_position_of(&self, id: &gix::hash::oid) -> Option<u32> {
        match self {
            Bitmapped::Pack { index, .. } => index.lookup(id),
            Bitmapped::Midx { index, .. } => index.lookup(id),
        }
    }

    /// Which bit stands for `id`, git's `bitmap_position()` (pack-bitmap.c
    /// :1095-1104) without the extended index, which only a walk that adds
    /// unpacked objects to the bitmap ever fills.
    fn bit_position_of(&self, id: &gix::hash::oid) -> Option<u32> {
        match self {
            Bitmapped::Pack { index, offsets, .. } => {
                let offset = index.pack_offset_at_index(index.lookup(id)?);
                offsets.binary_search(&offset).ok().map(|at| at as u32)
            }
            Bitmapped::Midx {
                index,
                bit_of_lexicographic,
                ..
            } => bit_of_lexicographic.get(index.lookup(id)? as usize).copied(),
        }
    }

    /// git's `Located via …` line, which names the pack by its trailing
    /// checksum and a multi-pack index by its own.
    fn located_via(&self) -> String {
        match self {
            Bitmapped::Pack { index, .. } => format!("Located via pack '{}'.", index.pack_checksum()),
            Bitmapped::Midx { index, .. } => format!("Located via MIDX '{}'.", index.checksum()),
        }
    }
}

/// `open_bitmap()` (pack-bitmap.c:721-738) followed by `load_bitmap()`: the
/// multi-pack index's `.bitmap` if the object store has one, else the first
/// pack `.bitmap` that reads.
///
/// `Ok(None)` is git's "there was nothing to open", `Err(())` is a file that was
/// opened and rejected — which has already printed its own `error:` line, as
/// `error()` does before returning -1.
///
/// Alternate object directories are not searched. git walks `odb->sources`; this
/// looks in the repository's own `objects/pack` only, so a bitmap that lives
/// solely in an alternate is not found.
fn open_bitmap(repo: &gix::Repository) -> Result<Option<Bitmapped>, ExitCode> {
    let pack_dir = repo.objects.store_ref().path().join("pack");
    let hash = repo.object_hash();

    let mut names: Vec<std::ffi::OsString> = match std::fs::read_dir(&pack_dir) {
        Ok(entries) => entries.flatten().map(|entry| entry.file_name()).collect(),
        Err(_) => return Ok(None),
    };
    names.sort();

    // A multi-pack bitmap is named after the multi-pack index's checksum, and
    // wins over every pack bitmap that is also present.
    if let Some(name) = names
        .iter()
        .find(|name| is_midx_bitmap(&name.to_string_lossy()))
    {
        let index = match gix::odb::pack::multi_index::File::at(pack_dir.join("multi-pack-index"), None) {
            Ok(index) => index,
            Err(_) => return Ok(None),
        };
        let bitmap = match gix::odb::pack::bitmap_index::File::at(&pack_dir.join(name), hash, index.num_objects())
        {
            Ok(bitmap) => bitmap,
            Err(err) => return Err(rejected(&err)),
        };
        if bitmap.checksum != index.checksum() {
            eprintln!("error: checksum doesn't match in MIDX and bitmap");
            return Err(fatal("failed to load bitmap indexes"));
        }
        // `load_midx_revindex()` failing is a warning and then a give-up, since
        // the bits cannot be read back into object ids without it.
        let Some(pack_order) = index.pack_order() else {
            eprintln!("warning: multi-pack bitmap is missing required reverse index");
            return Err(fatal("failed to load bitmap indexes"));
        };
        let mut bit_of_lexicographic = vec![0u32; pack_order.len()];
        for (bit, lexicographic) in pack_order.iter().enumerate() {
            match bit_of_lexicographic.get_mut(*lexicographic as usize) {
                Some(slot) => *slot = bit as u32,
                None => {
                    eprintln!("warning: multi-pack bitmap is missing required reverse index");
                    return Err(fatal("failed to load bitmap indexes"));
                }
            }
        }
        return Ok(Some(Bitmapped::Midx {
            bitmap,
            index,
            bit_of_lexicographic,
        }));
    }

    // git stops at the first pack bitmap it can read and traces the rest as
    // "ignoring extra bitmap file"; its pack order is the object store's, this
    // one's is the directory's, which only differs when a repository carries
    // more than one bitmap — a state git itself calls a duplicate.
    for name in &names {
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".bitmap") else {
            continue;
        };
        let index = match gix::odb::pack::index::File::at(pack_dir.join(format!("{stem}.idx")), hash) {
            Ok(index) => index,
            Err(_) => continue,
        };
        let bitmap =
            match gix::odb::pack::bitmap_index::File::at(&pack_dir.join(name.as_ref()), hash, index.num_objects()) {
                Ok(bitmap) => bitmap,
                Err(err) => return Err(rejected(&err)),
            };
        let offsets = index.sorted_offsets();
        return Ok(Some(Bitmapped::Pack {
            bitmap,
            index,
            offsets,
        }));
    }

    Ok(None)
}

/// What git does with a `.bitmap` it opened and could not use: say what was
/// wrong with it, then give up loading bitmaps at all.
///
/// `BUG()` is the exception. It names the C source position, prints no `error:`
/// prefix and aborts, which a shell reports as 134 rather than git's own 128.
fn rejected(err: &gix::odb::pack::bitmap_index::decode::Error) -> ExitCode {
    if err.is_bug() {
        eprintln!("{err}");
        return ExitCode::from(134);
    }
    for line in err.error_lines() {
        eprintln!("error: {line}");
    }
    fatal("failed to load bitmap indexes")
}

/// `multi-pack-index-<checksum>.bitmap`, the name `midx_bitmap_filename()`
/// builds for a non-chained multi-pack index.
fn is_midx_bitmap(name: &str) -> bool {
    name.strip_prefix("multi-pack-index-")
        .and_then(|rest| rest.strip_suffix(".bitmap"))
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The walk `test_bitmap_walk()` compares the stored bitmap against: every
/// commit reachable from `root` and every tree and blob they reach, each one
/// looked up in the bitmap's own object order and checked against the four type
/// bitmaps (`test_show_commit()` and `test_show_object()`, pack-bitmap.c
/// :2716-2745).
///
/// The error string is what git's `die()` would have said, without its prefix.
fn walk_into_bitmap(repo: &gix::Repository, root: ObjectId, bitmapped: &Bitmapped) -> Result<Vec<u64>, String> {
    let bitmap = bitmapped.bitmap();
    let types = [
        (gix::object::Kind::Commit, bitmap.commits.to_bitmap_words()),
        (gix::object::Kind::Tree, bitmap.trees.to_bitmap_words()),
        (gix::object::Kind::Blob, bitmap.blobs.to_bitmap_words()),
        (gix::object::Kind::Tag, bitmap.tags.to_bitmap_words()),
    ];
    let mut base: Vec<u64> = Vec::new();

    let mark = |id: ObjectId, kind: gix::object::Kind, base: &mut Vec<u64>| -> Result<(), String> {
        let Some(pos) = bitmapped.bit_position_of(&id) else {
            return Err(format!("object not in bitmap: '{id}'"));
        };
        let pos = pos as usize;
        let found: Vec<gix::object::Kind> = types
            .iter()
            .filter(|(_, words)| words.get(pos / 64).is_some_and(|word| word & (1 << (pos % 64)) != 0))
            .map(|(kind, _)| *kind)
            .collect();
        match found.as_slice() {
            [] => return Err(format!("object '{id}' not found in type bitmaps")),
            [one] if *one == kind => {}
            [one] => {
                return Err(format!(
                    "object '{id}': real type '{}', expected: '{}'",
                    kind,
                    one
                ))
            }
            _ => return Err(format!("object '{id}' does not have a unique type")),
        }
        if base.len() <= pos / 64 {
            base.resize(pos / 64 + 1, 0);
        }
        base[pos / 64] |= 1 << (pos % 64);
        Ok(())
    };

    let walk = repo
        .rev_walk(Some(root))
        .all()
        .map_err(|_| "revision walk setup failed".to_string())?;

    let mut trees: Vec<ObjectId> = Vec::new();
    for info in walk {
        let info = info.map_err(|_| "revision walk setup failed".to_string())?;
        let id = info.id;
        mark(id, gix::object::Kind::Commit, &mut base)?;
        if let Some(tree) = commit_tree(repo, id) {
            trees.push(tree);
        }
    }

    let mut seen: HashSet<ObjectId> = HashSet::new();
    while let Some(tree) = trees.pop() {
        if !seen.insert(tree) {
            continue;
        }
        mark(tree, gix::object::Kind::Tree, &mut base)?;
        let Ok(object) = repo.find_object(tree) else {
            return Err(format!("object not in bitmap: '{tree}'"));
        };
        let object = object.into_tree();
        let Ok(parsed) = object.decode().map(|tree| tree.entries.clone()) else {
            return Err(format!("object not in bitmap: '{tree}'"));
        };
        for entry in parsed {
            let id = entry.oid.to_owned();
            if entry.mode.is_tree() {
                trees.push(id);
            } else if entry.mode.is_commit() {
                // A gitlink names a commit in another repository, which is not
                // part of this pack and which git's walk does not show either.
            } else if seen.insert(id) {
                mark(id, gix::object::Kind::Blob, &mut base)?;
            }
        }
    }

    Ok(base)
}

/// Print a diagnostic that already carries its own prefixes and newline, and
/// return git's fatal exit code.
///
/// [`fatal`]'s counterpart for a message that may be more than one line: a
/// symmetric range whose endpoint is not a commit makes `setup_revisions()` write
/// `lookup_commit_reference()`'s `error:` note *ahead* of the `fatal:`, so the two
/// travel as one string and neither line may be re-prefixed.
fn fatal_text(text: &str) -> ExitCode {
    eprint!("{text}");
    ExitCode::from(128)
}

/// Everything `setup_revisions()` writes for a revision argument it could not
/// resolve, shared with `git log` — `rev-list` runs the same `setup_revisions()`.
///
/// Prefixes and trailing newline included, which is why it pairs with
/// [`fatal_text`] rather than [`fatal`]: this is the only producer of the seed
/// walk's `Err(String)`, so that whole channel carries finished stderr text.
fn unresolvable(repo: &gix::Repository, spec: &str) -> String {
    super::log::bad_revision_message_in(repo, spec)
}

/// [`unresolvable`] with `handle_revision_arg()`'s `REVARG_CANNOT_BE_FILENAME` in
/// hand.
///
/// ```c
/// if (seen_dashdash)
///         revarg_opt |= REVARG_CANNOT_BE_FILENAME;
/// …
/// if (handle_revision_arg(arg, revs, flags, revarg_opt)) {
///         if (seen_dashdash || *arg == '^')
///                 die(_("bad revision '%s'"), arg);
/// ```
///
/// (`revision.c:3035-3036`, `revision.c:3080-3087`.) An argument vector that
/// carries a `--` anywhere, and every line `read_revisions_from_stdin()` reads,
/// take the short `bad revision '<arg>'` instead of `verify_filename()`'s
/// "ambiguous argument" block — stock 2.55.0 answers
/// `fatal: bad revision 'nosuchrev'` for `git rev-list nosuchrev -- base.txt`.
fn unresolvable_in(repo: &gix::Repository, spec: &str, cant_be_filename: bool) -> String {
    super::log::bad_revision_message_in_gated(repo, spec, cant_be_filename)
}

/// Reject a malformed integer flag value exactly as git does: `fatal: '<v>': not
/// an integer`, exit 128 — not the 129 usage path.
fn not_an_integer(value: &str) -> ExitCode {
    fatal(&format!("'{value}': not an integer"))
}

/// Parse a flag value the way `strtol_i()` does: `strtol` skips leading whitespace, takes
/// an optional sign and base-10 digits, and anything trailing — a space included — is
/// refused. `0x10`, `3abc`, `"1 "`, an empty string, and out-of-range values all fail,
/// and git then dies "not an integer".
fn parse_git_int(value: &str) -> Option<i64> {
    value
        .trim_start_matches(|c: char| matches!(c, ' ' | '\t'..='\r'))
        .parse::<i64>()
        .ok()
}

/// How commits are ordered before filtering and limiting.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    /// Commit date, newest first — git's default.
    Date,
    /// `--topo-order`: no parent before all its children, branches kept contiguous.
    Topo,
    /// `--date-order`: no parent before all its children, otherwise by date.
    DateTopo,
    /// `--author-date-order`: the same walk, breaking ties by *author* date
    /// (`REV_SORT_BY_AUTHOR_DATE`, revision.c:2456-2458). The commit date a walk
    /// normally orders by is the one a rebase or an amend rewrites; the author
    /// date survives both.
    AuthorDateTopo,
}

/// Where one argument in the scanned vector came from.
///
/// `read_revisions_from_stdin()` (`revision.c:2937-2983`) reads its lines from
/// inside `setup_revisions()`'s own loop, so they are spliced into the vector at
/// the `--stdin` position — but they are not argv, and the reader treats them
/// differently in four ways: only pseudo-options are accepted, a failed revision
/// is `bad revision '<line>'` rather than a pathspec, `--end-of-options` switches
/// the option test off for the rest of the block, and the reader keeps its **own**
/// `int flags = 0` — so an argv `--not` written before `--stdin` does not reach
/// the stdin lines, and a `--not` among them does not reach the argv that follows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Argv,
    /// A `--stdin` line read before any `--end-of-options`.
    Stdin,
    /// A `--stdin` line read after one, which is a revision whatever it looks like.
    StdinAfterEndOfOptions,
    /// The sentinel closing a spliced block: restores the `--not` state the argv
    /// scan held when `--stdin` was reached.
    StdinEnd(bool),
}

/// The `die()`s `handle_revision_opt()` raises while parsing the side-selecting
/// options, against what the options already read have set (revision.c:2486-2517):
///
/// ```c
/// } else if (!strcmp(arg, "--left-only")) {
///         if (revs->right_only)
///                 die(_("options '%s' and '%s' cannot be used together"),
///                     "--left-only", "--right-only/--cherry");
/// } else if (!strcmp(arg, "--right-only")) {
///         if (revs->left_only)
///                 die(…, "--right-only", "--left-only");
/// } else if (!strcmp(arg, "--cherry")) {
///         if (revs->left_only)
///                 die(…, "--cherry", "--left-only");
/// } else if (!strcmp(arg, "--cherry-mark")) {
///         if (revs->cherry_pick)
///                 die(…, "--cherry-mark", "--cherry-pick");
/// } else if (!strcmp(arg, "--cherry-pick")) {
///         if (revs->cherry_mark)
///                 die(…, "--cherry-pick", "--cherry-mark");
/// ```
///
/// The message is the `die()` text without its `fatal: ` prefix. `--cherry` sets
/// `right_only` and `cherry_mark`, so it conflicts with a later `--left-only` or
/// `--cherry-pick` through those. Shared by `rev-list` and `log`, and by the
/// sequencer's `cherry-pick`/`revert` walk.
pub(crate) fn side_option_conflict(
    arg: &str,
    left_only: bool,
    right_only: bool,
    cherry_mark: bool,
    cherry_pick: bool,
) -> Option<String> {
    let (first, second) = match arg {
        "--left-only" if right_only => ("--left-only", "--right-only/--cherry"),
        "--right-only" if left_only => ("--right-only", "--left-only"),
        "--cherry" if left_only => ("--cherry", "--left-only"),
        "--cherry-mark" if cherry_pick => ("--cherry-mark", "--cherry-pick"),
        "--cherry-pick" if cherry_mark => ("--cherry-pick", "--cherry-mark"),
        _ => return None,
    };
    Some(format!("options '{first}' and '{second}' cannot be used together"))
}

/// `--maximal-only`: which of `processed` — the commits `process_parents()`
/// handled, in the order it handled them — `get_commit_action()` does not ignore
/// for carrying `CHILD_VISITED` (revision.c:4180). Each processed commit marks
/// the parents it goes on to (after `try_to_simplify_commit()`, which is what
/// `parents` answers; the first only under `--first-parent`, revision.c:
/// 1150-1205).
///
/// A limited walk (`limit_list()`) processes everything before the first commit
/// is handed out, so every mark is in place when any commit is judged. A
/// streaming walk judges each commit as it pops, right after its own parents
/// were marked — a commit popped before any of its children (a tip another tip
/// reaches but that sorts ahead of it) is still shown. Shared by `rev-list` and
/// `log`.
pub(super) fn maximal_passes(
    processed: &[ObjectId],
    parents: impl Fn(&ObjectId) -> Vec<ObjectId>,
    first_parent: bool,
    limited: bool,
) -> HashSet<ObjectId> {
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut shown: HashSet<ObjectId> = HashSet::new();
    for id in processed {
        if !limited && !visited.contains(id) {
            shown.insert(*id);
        }
        let parents = parents(id);
        let followed = if first_parent { parents.len().min(1) } else { parents.len() };
        visited.extend(parents[..followed].iter().copied());
    }
    match limited {
        true => processed.iter().copied().filter(|id| !visited.contains(id)).collect(),
        false => shown,
    }
}

/// `read_revisions_from_stdin()` (`revision.c:2937-2983`), up to the point where
/// each line is handed on: the revision lines in order — each with whether it came
/// after the block's own `--end-of-options`, past which nothing is an option — and
/// the pathspecs a `--` line turns the rest of the input into.
///
/// `rev-list` and `log` splice the lines into their argument scan at the `--stdin`
/// position, because git reads them from inside `setup_revisions()`'s loop.
pub(super) fn read_revisions_from_stdin() -> Result<(Vec<(String, bool)>, Vec<Vec<u8>>)> {
    // Bytes, not text: the lines are whatever `strbuf_getline()` hands back, and a
    // stray non-UTF-8 byte is a bad revision, not a read error.
    let mut text = Vec::new();
    std::io::stdin().read_to_end(&mut text)?;
    let mut lines: Vec<(String, bool)> = Vec::new();
    let mut pathspecs: Vec<Vec<u8>> = Vec::new();
    let mut seen_end_of_options = false;
    // `strbuf_getline()` strips the LF and then one CR of its own.
    let mut rest = text.lines_with_terminator().map(|l| {
        let l = l.strip_suffix(b"\n").unwrap_or(l);
        l.strip_suffix(b"\r").unwrap_or(l)
    });
    while let Some(raw) = rest.next() {
        // `if (!sb.len) break;` — an empty line ends the *whole* read, pathspecs
        // included, rather than being skipped.
        if raw.is_empty() {
            break;
        }
        // Past that length check the line is only ever read as the C string
        // `sb.buf`, so it ends at its first NUL: a line that starts with one is
        // `die("bad revision '%s'", "")`.
        let c_str = raw.split(|&b| b == 0).next().unwrap_or_default();
        let line = String::from_utf8_lossy(c_str).into_owned();
        if line == "--" {
            // `seen_dashdash = 1; break;` then `read_pathspec_from_stdin()`: every
            // remaining line is a pathspec, empty ones included.
            pathspecs.extend(rest.map(|p| p.split(|&b| b == 0).next().unwrap_or_default().to_vec()));
            break;
        }
        if !seen_end_of_options && line == "--end-of-options" {
            seen_end_of_options = true;
            continue;
        }
        lines.push((line, seen_end_of_options));
    }
    Ok((lines, pathspecs))
}

/// Whether `handle_revision_pseudo_opt()` (`revision.c:2778-2935`) claims `arg`.
///
/// The list is that function's own `strcmp`/`skip_prefix`/`parse_long_opt` chain.
/// It decides one thing here: a `--stdin` line starting with `-` is either one of
/// these or `fatal: invalid option '<line>' in --stdin mode`. The detached forms
/// (`--glob <pat>`) cannot occur, because the reader hands the option a one-element
/// `argv` with no following element to take a value from.
pub(super) fn is_revision_pseudo_opt(arg: &str) -> bool {
    const EXACT: &[&str] = &[
        "--all",
        "--branches",
        "--bisect",
        "--tags",
        "--remotes",
        "--reflog",
        "--indexed-objects",
        "--alternate-refs",
        "--not",
        "--no-walk",
        "--do-walk",
        "--single-worktree",
        "--no-filter",
    ];
    const PREFIX: &[&str] = &[
        "--glob=",
        "--exclude=",
        "--exclude-hidden=",
        "--branches=",
        "--tags=",
        "--remotes=",
        "--no-walk=",
        "--filter=",
    ];
    EXACT.contains(&arg) || PREFIX.iter().any(|p| arg.starts_with(p))
}

/// One command-line revision together with the flags `setup_revisions()` puts on
/// it. git keeps these as bits on the commit object; they are carried per seed
/// here and re-derived for the walked commits afterwards.
#[derive(Clone, Copy)]
struct Seed {
    id: ObjectId,
    /// `UNINTERESTING`: `^rev`, the left side of `a..b`, a merge base of `a...b`,
    /// or anything named while `--not` is in effect.
    uninteresting: bool,
    /// `SYMMETRIC_LEFT`: the left side of `a...b`, which `--left-right` marks `<`.
    symmetric_left: bool,
    /// `BOTTOM`: an explicitly excluded tip. `--ancestry-path` measures descent
    /// from these.
    bottom: bool,
    /// This seed has an entry in `revs->cmdline` whose `item` is a commit.
    ///
    /// `add_rev_cmdline()` records the object `get_reference()` answered with —
    /// *before* `handle_commit()` peels it — so an annotated tag leaves an
    /// `OBJ_TAG` entry behind, and `add_reflogs_to_pending()` records no entry at
    /// all (it calls `add_pending_object()` alone, revision.c:1836-1858). Only
    /// `mark_edges_uninteresting()`'s aggressive pass reads the list
    /// (list-objects.c:323-335), and it skips everything that is not a commit.
    cmdline_commit: bool,
}

/// One entry in git's `revs->pending` that never becomes a commit.
///
/// `prepare_revision_walk()` re-pends what `handle_commit()` declines to turn
/// into a commit — an annotated tag under its own name field, and a tree or blob
/// named on the command line or pulled out of the index — and
/// `traverse_non_commits()` (`list-objects.c:344-375`) walks that list *after*
/// every commit, in the order the arguments were read.
///
/// A tree or blob is pended only when `--objects` asked for object output
/// (`if (!revs->tree_objects) return NULL;`), which is why
/// `git rev-list main^{tree}` exits 0 having printed nothing at all.
#[derive(Clone)]
struct Pending {
    id: ObjectId,
    /// `pending->name` for a tag — the tag object's own name field — and
    /// `pending->path` for a tree or a blob, which is the path it was reached
    /// through and the base every entry under it is joined onto.
    name: Vec<u8>,
    kind: gix::object::Kind,
    /// `UNINTERESTING`. `handle_commit()` marks such a tree's contents and pends
    /// nothing; `traverse_non_commits()` then skips the object itself. Both
    /// happen before any traversal, so an excluded tree hides its contents
    /// whichever side of the interesting one it was written on.
    uninteresting: bool,
}

/// `--missing=<action>`: what an object the repository does not have costs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Missing {
    /// git's `MA_ERROR`, the default: a missing object is fatal.
    Error,
    /// `MA_ALLOW_ANY`: a missing object is skipped without a word.
    AllowAny,
    /// `MA_PRINT`: skipped, then listed as `?<oid>` in a section of its own.
    Print,
    /// `MA_PRINT_INFO`: the same section, with `path=` and `type=` appended to
    /// each line — "same as MA_PRINT but also prints missing object info"
    /// (builtin/rev-list.c:109).
    PrintInfo,
    /// `MA_ALLOW_PROMISOR`: skipped when the object is one a promisor pack
    /// promises, fatal otherwise — the shape a partial clone is expected to be
    /// in, where every absence is explained by the remote that still has it.
    AllowPromisor,
}

/// git's `struct traversal_context` (list-objects.c:21-28) together with the
/// object flags the `--objects` walk reads and writes: what it lists, what it
/// does about objects the repository does not have, and the `--filter` that
/// decides each object's fate.
struct Traversal<'r> {
    repo: &'r gix::Repository,
    /// `ctx->filter`: `None` when no `--filter` was given.
    filter: Option<list_objects_filter::Filter>,
    /// `FILTER_SHOWN_BUT_REVISIT` on the objects that carry it.
    revisit: list_objects_filter::ShownButRevisit,
    /// `SEEN | UNINTERESTING`: an object here is never offered again.
    seen: HashSet<ObjectId>,
    /// `NOT_USER_GIVEN` as a flag on the object: set on each tree entry before
    /// it is processed (list-objects.c:129, :143) and on a commit's root tree
    /// when the commit is walked (:402), and never cleared, so a pending object
    /// the user named is still filtered once the walk has reached it. Kept only
    /// while a filter is active, the one reader of the flag.
    not_user_given: HashSet<ObjectId>,
    missing: Missing,
    /// The `--` pathspecs, which restrict the listed trees and blobs the same
    /// way they restrict the commits. `None` means every object is listed.
    pathspecs: Option<&'r super::log::PathspecMatcher>,
    /// Each listed object and the path it was reached through, which
    /// `--no-object-names` drops at render time.
    lines: Vec<(ObjectId, Vec<u8>)>,
    /// The objects `--missing=print` reports once the walk is over.
    absent: Vec<MissingObject>,
}

/// `git rev-list` — list commit ids reachable from the given revisions.
///
/// Selecting what to walk:
/// ```text
///   * `rev-list <rev>...`            — commits reachable from each `<rev>`
///   * `rev-list ^<rev>`              — exclude commits reachable from `<rev>`
///   * `rev-list <a>..<b>`            — reachable from `<b>` but not `<a>` (empty
///                                       side defaults to `HEAD`)
///   * `rev-list <a>...<b>`           — the symmetric difference: reachable from
///                                       either side but not from their merge bases
///   * `--not`                        — flip the sense of the revisions that
///                                       follow, until the next `--not`
///   * `<rev>^@` / `<rev>^!`          — the parents alone, or the commit with its
///                                       parents excluded
///   * `<rev>^-[<n>]`                 — the commit with its `<n>`th parent
///                                       excluded (`<n>` defaults to 1), i.e.
///                                       `<rev> ^<rev>^<n>`
///   * `--all` / `--branches` / `--tags` / `--remotes`, each with an optional
///     `=<pattern>`, and `--glob=<pattern>` — seed from a ref set, at the position
///     the flag appears
///   * `--reflog`                     — `add_reflogs_to_pending()`: every id in
///                                       every log, which reaches commits no ref
///                                       points at any more
///   * `--exclude=<pattern>`          — drop refs from the next ref-set flag, and
///                                       only that one (`clear_ref_exclusions`)
///   * `--exclude-hidden=<section>`   — drop refs matching `transfer.hideRefs` and
///                                       `<section>.hideRefs` (`fetch`, `receive`
///                                       or `uploadpack`) from the ref-set flags
///                                       that see a full refname; the three
///                                       *narrowed* selectors are refused
///                                       alongside it because they do not
///   * `--indexed-objects`            — pend every index blob under its path and
///                                       every valid cache-tree, which contributes
///                                       objects but no commits
///   * `<tree-ish>` / `<blob>`        — `handle_commit()` pends these rather than
///                                       walking them, so they are not an error:
///                                       without `--objects` they list nothing at
///                                       exit 0, and with it they list themselves
///                                       and everything under them
///   * `--stdin`                      — read further revisions, and pathspecs
///                                       after a `--` line, from standard input,
///                                       *at the position the flag appears* and
///                                       with a `--not` state of its own; an
///                                       empty line ends the read, a line
///                                       starting with `-` must be a
///                                       pseudo-option, and a second `--stdin`
///                                       is `fatal: --stdin given twice?`
///   * `--no-walk[=(sorted|unsorted)]` — list the named commits only, in commit-date
///                                       order or in the order they were pended
/// ```
///
/// Shaping the walk:
/// ```text
///   * `--first-parent`               — follow only the first parent of merges
///   * `--topo-order` / `--date-order` — topological orderings
///   * `--ancestry-path`              — keep only descendants of the excluded tips
///   * `--merges` / `--no-merges` / `--{min,max}-parents=<n>` — parent-count filter
///   * `--since=` / `--until=` (`--after=` / `--before=`) — committer-date bounds
///                                       through `approxidate()`, and
///                                       `--max-age=` / `--min-age=` — the same
///                                       two bounds as a raw epoch
///   * `--sparse` / `--dense`         — whether a path-limited walk drops the
///                                       commits it found TREESAME (the in-place
///                                       parent prune happens either way)
///   * `--full-history`               — compare every parent instead of pruning a
///                                       merge onto the first parent it matches
///   * `--simplify-merges`            — `--full-history` plus the merge-collapsing
///                                       pass, which also forces topological order
///   * `--grep=` / `--author=` / `--committer=` with `-i`/`-E`/`-F`/`-P`,
///     `--all-match` and `--invert-grep` — header and message predicates
///   * `-- <path>...`                 — path-limited: keep only commits whose diff
///                                       against a parent touched a matching path
///   * `-n <n>` / `-n<n>` / `-<n>` / `--max-count=<n>` — limit the number listed
///   * `--reverse`                    — toggle reversed output (git XORs the flag,
///                                       so it applies with an odd count only;
///                                       limit applied first)
/// ```
///
/// Shaping the output:
/// ```text
///   * `--count`                      — print only counts, split by side under
///                                       `--left-right` / `--cherry-mark`
///   * `--quiet`                      — walk, print nothing
///   * `--parents` / `--children`     — append the commit's parents or children
///   * `--left-right` / `--cherry-mark` / `--boundary` — per-commit marks
///   * `--abbrev-commit` with `--abbrev[=<n>]` / `--no-abbrev` — shorten the object
///                                       name (git needs *both*: `--abbrev=<n>` on
///                                       its own leaves the id whole)
///   * `--header` / `--pretty[=<fmt>]` / `--format=<fmt>` — render each commit
///   * `--date=<mode>` / `--date <mode>` — the mode `%ad`/`%cd` and the header
///                                       lines render in (no `log.date` here:
///                                       that config belongs to `log`)
///   * `--[no-]commit-header`         — keep or drop the object-name line
///   * `--objects` / `--in-commit-order` / `--filter=<spec>` — also list the
///                                       trees and blobs reachable from the commits
///   * `--missing=(error|allow-any)`  — tolerate objects the repository lacks
///   * `--missing-only`               — (2.56) with `--missing=print[-info]`,
///                                       list only the missing objects, bare
///                                       ids without the `?` prefix
///   * `--disk-usage[=human]`         — print the total on-disk size instead
///   * `--graph`                      — the ASCII ancestry graph in front of each
///                                       record, over the same renderer `log` uses;
///                                       it forces topological order and parent
///                                       rewriting, and takes over the `<`/`>`/`=`/`o`
///                                       marks. Not rendered — and so still refused —
///                                       beside `--objects`, `--count`, `--quiet` or
///                                       `--disk-usage`, which put lines between the
///                                       records or leave the records out
/// ```
///
/// `--[no-]encode-email-headers` is accepted and does nothing:
/// `builtin/rev-list.c` builds its `pretty_print_context` from scratch and never
/// copies `revs->encode_email_headers` into it, so — unlike `log` — the mail
/// formats here never see the switch (see [`super::log::EmailStyle::REV_LIST`]).
///
/// Genuinely unsupported forms stay rejected rather than silently accepted: `-z`,
/// the diff options `setup_revisions()` accepts and this command ignores (`-s` /
/// `--no-patch`, …), the `--missing` actions that need promisor plumbing,
/// `--bisect` under a pathspec (git weighs a TREESAME commit as reaching nothing
/// and there is no TREESAME marking during the walk here to weigh with), and a
/// `--cherry-mark` whose two sides are both non-empty, which is the only case
/// where git computes patch ids.
pub fn rev_list(args: &[String]) -> Result<ExitCode> {
    // `show_usage_if_asked(argc, argv, rev_list_usage)` (builtin/rev-list.c:711)
    // fires before the repository is opened, prints to stdout and exits 0 —
    // and only for a lone `-h`. Every other refusal is `usage()`, on stderr.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }

    let mut repo = match crate::setup::discover() {
        Ok(repo) => repo,
        Err(_) => {
            return Ok(fatal(
                "not a git repository (or any of the parent directories): .git",
            ))
        }
    };

    // `--missing-only` (2.56) is read by the pre-`setup_revisions()` scan,
    // which looks at every argument with no notion of option values or `--`
    // (builtin/rev-list.c:767-780), and refused there unless that same scan
    // saw a collecting `--missing=` action (:782-783). `parse_missing_action_value()`
    // leaves the action alone for a value it does not know, so the last
    // *recognised* `--missing=` decides.
    let missing_only = args.iter().any(|a| a == "--missing-only");
    if missing_only {
        let mut collect = false;
        for value in args.iter().filter_map(|a| a.strip_prefix("--missing=")) {
            match value {
                "print" | "print-info" => collect = true,
                "error" | "allow-any" | "allow-promisor" => collect = false,
                _ => {}
            }
        }
        if !collect {
            return Ok(fatal("--missing-only requires --missing=print or --missing=print-info"));
        }
    }

    // The same scan refuses `--exclude-promisor-objects` next to any recognised
    // `--missing=` action but `error`, once `--missing-only`'s own check has passed.
    // The option name is spelled with underscores.
    let mut missing_action_is_error = true;
    for value in args.iter().filter_map(|a| a.strip_prefix("--missing=")) {
        match value {
            "error" => missing_action_is_error = true,
            "print" | "print-info" | "allow-any" | "allow-promisor" => missing_action_is_error = false,
            _ => {}
        }
    }
    if !missing_action_is_error && args.iter().any(|a| a == "--exclude-promisor-objects") {
        return Ok(fatal("options '--exclude_promisor_objects' and '--missing' cannot be used together"));
    }

    let mut count_only = false;
    let mut reverse = false;
    let mut first_parent = false;
    let mut objects = false;
    let mut in_commit_order = false;
    // `--[no-]object-names`: whether an object line carries the path it was
    // reached through. git prints the separator and the name only when it does.
    let mut object_names = true;
    // `line_term`/`info_term` both at NUL — `-z` (builtin/rev-list.c:120-121).
    let mut nul_term = false;
    // `revs->unpacked`: show only commits no pack holds.
    let mut unpacked = false;
    // `revs->no_kept_objects` with `KEPT_PACK_ON_DISK` in `keep_pack_cache_flags`
    // (revision.c:2541-2550): commits in a pack with a `.keep` file are ignored.
    // `KEPT_PACK_IN_CORE` names packs `pack-objects` marks in memory; from the
    // command line there are none.
    let mut no_kept_on_disk = false;
    let mut show_parents = false;
    let mut show_children = false;
    let mut boundary = false;
    // `revs->maximal_only` (revision.c:2400-2401): show only the commits no other
    // walked commit reaches.
    let mut maximal_only = false;
    let mut left_right = false;
    let mut cherry_mark = false;
    /// `revs->cherry_pick`: drop the commits whose change is already on the other side.
    let mut cherry_pick = false;
    /// `revs->left_only` / `revs->right_only`.
    let mut left_only = false;
    let mut right_only = false;
    let mut ancestry_path = false;
    // `revs->edge_hint`: print the uninteresting boundary as `-<id>` lines.
    let mut edge_hint = false;
    // `revs->edge_hint_aggressive`: `--objects-edge-aggressive` also reports
    // every excluded command-line commit as an edge.
    let mut edge_aggressive = false;
    // `revs->exclude_promisor_objects`.
    let mut exclude_promisor = false;
    // `arg_print_omitted`.
    let mut print_omitted = false;
    // `revs->ancestry_path_bottoms` as `--ancestry-path=<commit>` fills it.
    let mut ancestry_bottoms: Vec<ObjectId> = Vec::new();
    let mut simplify_by_decoration = false;
    // `-g` / `--walk-reflogs`: `init_reflog_walk()` replaces the ancestry traversal
    // with a walk of each named ref's reflog, so the "revisions" are the entries
    // rather than the commits they point at.
    let mut walk_reflogs = false;
    // The revision words as typed, which is what the reflog walk needs: `main@{2}`
    // names both the log to read and the entry to start at.
    let mut reflog_names: Vec<String> = Vec::new();
    // `revs->show_pulls`: keep a merge that is TREESAME to a later parent but not
    // to its first — the merge that brought a change in rather than making it.
    let mut show_pulls = false;
    // `revs->exclude_first_parent_only`: the UNINTERESTING marking stops at each
    // excluded commit's first parent.
    let mut exclude_first_parent_only = false;
    // `revs->skip_count`: how many commits `get_revision()` throws away before it
    // starts answering, applied after every filter and ahead of `--max-count`.
    let mut skip_count: usize = 0;
    let mut bisect = false;
    // `--bisect-all`: `bisect_find_all` plus `BISECT_SHOW_ALL` and
    // `revs.show_decorations = 1` (builtin/rev-list.c) — every candidate is
    // listed, each decorated with the distance the search weighed it at.
    let mut bisect_all = false;
    // `--bisect-vars`: `bisect_show_vars`, which replaces the listing with the
    // six `bisect_*` shell assignments `git bisect` sources.
    let mut bisect_vars = false;
    // `--test-bitmap`, read by `cmd_rev_list()`'s leftover loop like the two
    // above — but terminal rather than a mode: it runs `test_bitmap_walk()` and
    // jumps to the exit (`builtin/rev-list.c:805-808`), so nothing is listed.
    let mut test_bitmap = false;
    // `use_bitmap_index` (builtin/rev-list.c:801-804).
    let mut use_bitmap_index = false;
    let mut quiet = false;
    // What the diff options `handle_revision_opt()` hands to `diff_opt_parse()`
    // (revision.c:2758-2762) did; see [`super::diff_opt_parse`].
    let mut diffopt = super::diff_opt_parse::DiffOpts::default();
    let mut disk_usage = false;
    let mut disk_usage_human = false;
    // What `cmd_rev_list()`'s loop over the arguments `setup_revisions()` left
    // behind stops on first (builtin/rev-list.c:768-866): `Some(text)` for the
    // `--disk-usage=<bad>` `die()`, `None` for `usage(rev_list_usage)` — an
    // option nothing claimed, or `--disk-usage<junk>`. That loop runs only once
    // `setup_revisions()` has resolved every revision (reading the graft file on
    // the first commit it parses) and passed its own checks, so it is raised
    // there, not where the word was read.
    let mut leftover_failure: Option<Option<String>> = None;
    let mut include_header = true;
    let mut verbose_header = false;
    // `--timestamp`: prefix each object name with the commit date.
    let mut show_timestamp = false;
    // `--abbrev-commit`: shorten the object name rev-list prints, which is what
    // `--oneline` turns on together with the oneline format.
    let mut abbrev_commit = false;
    // `revs->abbrev`. `None` is git's `DEFAULT_ABBREV`, the auto-sized length
    // `builtin/rev-list.c` starts from; `Some(0)` is `--no-abbrev`, which turns
    // the abbreviation off however `--abbrev-commit` stands.
    let mut abbrev_len: Option<usize> = None;
    let mut pretty: Option<Pretty> = None;
    // `revs->date_mode`: the mode `%ad`/`%cd` and the header lines render in.
    // `rev-list` has no `log.date` equivalent — `git_log_config()` is `log`'s — so
    // the default stands until `--date=<mode>` moves it.
    let mut date_mode = super::log::DateMode::Default;
    let mut order = Order::Date;
    let mut filter: Option<list_objects_filter::FilterOptions> = None;
    // `--filter-provided-objects` (builtin/rev-list.c:609-612, 736-744): the
    // objects named on the command line lose their `USER_GIVEN` exemption and go
    // through the filter like everything the walk reaches.
    let mut filter_provided_objects = false;
    let mut missing = Missing::Error;
    // `--no-walk` and its `sorted`/`unsorted` argument (git's `unsorted_input`).
    let mut no_walk = false;
    let mut unsorted_input = false;
    let mut read_stdin = false;
    // git parses these as signed C ints. Negative min-parents lets every commit
    // through; negative max-count / max-parents mean "no limit" (git stores -1).
    let mut min_parents: i64 = 0;
    let mut max_parents: Option<usize> = None;
    let mut max_count: Option<usize> = None;
    // `handle_revision_opt()`'s count-and-age state; the locals around it are
    // refreshed from it as each option lands. See [`crate::revopt`].
    let mut counts = crate::revopt::Counts::default();
    // `revs->max_age`, `revs->min_age` and `revs->max_age_as_filter`, read off
    // `counts`; see [`crate::revopt::Ages`].
    let mut ages = crate::revopt::Ages::default();
    // `revs->dense` (revision.c:2462-2465), which `repo_init_revisions()` starts
    // at 1. `--sparse` clears it and `--dense` puts it back.
    let mut dense = true;
    // `revs->simplify_history`, inverted. `--full-history` clears the flag so
    // `try_to_simplify_commit()` compares *every* parent and keeps the per-parent
    // verdicts instead of pruning the list to the first TREESAME parent.
    let mut full_history = false;
    // `revs->simplify_merges`, which also clears `simplify_history` and sets
    // `topo_order` and `rewrite_parents` (revision.c).
    let mut simplify_merges_opt = false;
    // `revs->remove_empty_trees` (revision.c). Listed in `rev-list`'s own usage
    // block since the beginning, and parsed by `handle_revision_opt()` for every
    // revision-walking command, but this file never read it — so a command stock
    // git answers was a 129 usage error here.
    let mut remove_empty = false;
    // `revs->graph`: `--graph` is a `revision.c` option, so `rev-list` draws the
    // same ASCII graph in front of its object names that `log` does.
    let mut graph = false;
    // `revs->graph_max_lanes` (`--graph-lane-limit=<n>`, revision.c:2627-2628).
    let mut graph_max_lanes: i64 = 0;
    // `revs->no_graph_indent` and `revs->graph_indent_set`: `--[no-]graph-indent`
    // (revision.c:2661-2666), with `log.graphIndent` read when `--graph` is.
    let mut no_graph_indent = false;
    let mut graph_indent_set = false;
    // `revs->show_merge` (`--merge`, revision.c:2434-2435).
    let mut show_merge = false;
    // `revs->track_linear` (`--show-linear-break`, revision.c:2591-2598).
    let mut track_linear = false;
    // `revs->show_notes`, `revs->show_notes_given` and
    // `revs->show_notes_by_default` (revision.c:2584-2616).
    let mut show_notes = false;
    let mut show_notes_given = false;
    let mut show_notes_by_default = false;
    // `revs->def` from `--default <rev>` (revision.c:2429-2433); `rev-list`
    // passes none of its own.
    let mut default_rev: Option<String> = None;
    let mut pathspecs: Vec<Vec<u8>> = Vec::new();
    // `setup_revisions()`'s `seen_dashdash`, found in a scan of the whole
    // argument vector before anything is resolved.
    let seen_dashdash = args.iter().any(|a| a == "--");
    // `setup_revisions()`'s own `seen_end_of_options` (revision.c:3011), the argv
    // twin of the one `read_revisions_from_stdin()` keeps. Once it is set,
    // `if (!seen_end_of_options && *arg == '-')` (revision.c:3040) stops being
    // true and a token that looks like an option is an operand instead.
    let mut seen_end_of_options = false;
    // `revs->ignore_missing` (revision.c:2714): an operand `get_oid_with_context()`
    // cannot read is `ret = revs->ignore_missing ? 0 : -1` (revision.c:2223-2226) —
    // nothing pends and nothing fails, while `handle_revision_arg()` still counts
    // it as revision input.
    let mut ignore_missing = false;
    let mut seeds: Vec<Seed> = Vec::new();
    // `--exclude=<glob>`, held until the next ref-selecting option consumes it.
    let mut ref_excludes: Vec<String> = Vec::new();
    // `revs->ref_excludes.hidden_refs` and `.hidden_refs_configured`, installed by
    // `--exclude-hidden=<section>` and read by every later ref walk.
    let mut hidden_refs: Vec<String> = Vec::new();
    let mut hidden_configured = false;
    // Commits the command line already caused to be parsed. Only `--no-walk`
    // cares — see [`super::log::no_walk_uninteresting`].
    let mut parsed_commits: HashSet<ObjectId> = HashSet::new();
    // Annotated tag objects encountered while peeling seeds. `--objects` lists
    // them, named by the tag's own name field, ahead of any tree.
    let mut pending: Vec<Pending> = Vec::new();
    // The object table `setup_revisions()` reads the operands through.
    let mut operands = super::revarg::Operands::new(&repo);
    // git's `flags` in `setup_revisions`: `--not` XORs UNINTERESTING|BOTTOM onto
    // every revision named after it, and a leading `^` XORs it again.
    let mut negate = false;
    // git's `rev_input_given`: whether any revision argument or ref-set selector
    // was seen at all. A selector that matched no ref still counts, so
    // `--branches` in a repo with no branches lists nothing at exit 0.
    let mut rev_input_given = false;
    // The `--grep`/`--author`/`--committer` predicates and the dialect flags that
    // decide how their patterns compile.
    let mut grep_pats: Vec<String> = Vec::new();
    let mut author_pats: Vec<String> = Vec::new();
    let mut committer_pats: Vec<String> = Vec::new();
    // ```c
    // if (!strcmp(var, "grep.patterntype")) {
    //         opt->pattern_type_option = parse_pattern_type_arg(var, value);
    //         return 0;
    // }
    // ```
    //
    // (`grep_config()`, grep.c:73-76.) It seeds the same `pattern_type_option` the
    // dialect flags assign, so config is what the field starts as and `-E`/`-F`/`-P`
    // below overwrite it. `default` and an unset key fall back to the legacy
    // `grep.extendedRegexp` boolean (grep.c:497-500).
    let mut dialect = {
        let snap = repo.config_snapshot();
        match snap.string("grep.patternType").map(|v| v.to_string()).as_deref() {
            Some("basic") => Dialect::Basic,
            Some("extended") => Dialect::Extended,
            Some("fixed") => Dialect::Fixed,
            Some("perl") => Dialect::Perl,
            _ => match snap.boolean("grep.extendedRegexp") {
                Some(true) => Dialect::Extended,
                _ => Dialect::Basic,
            },
        }
    };
    let mut ignore_case = false;
    let mut all_match = false;
    let mut invert_grep = false;
    // `git_log_output_encoding`: `--encoding=<enc>`, with `none` stored as the
    // empty string (revision.c:2701-2707).
    let mut log_encoding: Option<String> = None;

    // git's argument vector, with each `--stdin` line spliced in *at the position
    // the option was written*: `setup_revisions()` calls
    // `read_revisions_from_stdin()` from inside its own argument loop
    // (`revision.c:3058`), so `printf dup | git rev-list --stdin --not tri` reads
    // `dup` while `flags` is still empty and only then meets `--not`. Reading
    // stdin after the loop instead inverts that — and produces a different commit
    // set at exit 0, not merely a different warning order.
    let mut argv: Vec<String> = args.to_vec();
    let mut origin: Vec<Origin> = vec![Origin::Argv; argv.len()];

    let mut i = 0;
    'args: while i < argv.len() {
        // Cloned rather than borrowed: a `--stdin` reached here splices its lines
        // into `argv` while the scan is still running.
        let a = argv[i].clone();
        let a = a.as_str();
        // A `--stdin` line that is not a revision is a *pseudo*-option or nothing:
        // `read_revisions_from_stdin()` never reaches `handle_revision_opt()`.
        //
        // ```c
        // if (!seen_end_of_options && sb.buf[0] == '-') {
        //         const char *argv[] = { sb.buf, NULL };
        //         if (!strcmp(sb.buf, "--end-of-options")) { seen_end_of_options = 1; continue; }
        //         if (handle_revision_pseudo_opt(revs, argv, &flags) > 0) continue;
        //         die(_("invalid option '%s' in --stdin mode"), sb.buf);
        // }
        // ```
        //
        // (`revision.c:2962-2973`.)
        if let Origin::StdinEnd(saved) = origin[i] {
            negate = saved;
            i += 1;
            continue 'args;
        }
        if origin[i] == Origin::Stdin && a.starts_with('-') && !is_revision_pseudo_opt(a) {
            return Ok(fatal(&format!("invalid option '{a}' in --stdin mode")));
        }
        // How many revisions were already pending when this argument was reached,
        // so the `--no-walk` rule at the end of the iteration can see what it added.
        let seeds_before = seeds.len();
        // `seen_end_of_options` inside the stdin reader: every line after it goes
        // straight to `handle_revision_arg()`, whatever it starts with.
        if origin[i] == Origin::StdinAfterEndOfOptions {
            super::log::warn_operand(&repo, a, false);
            operands.ignore_missing = ignore_missing;
            operands.tolerant = exclude_promisor || !missing_action_is_error;
            if let Err(e) = seed_operand(&repo, &mut operands, a, negate, true, &mut seeds, &mut pending) {
                return Ok(fatal_text(&e));
            }
            note_parsed(&repo, a, &seeds[seeds_before..], &mut parsed_commits)?;
            rev_input_given = true;
            if operands.take_excluded() || seeds[seeds_before..].iter().any(|s| s.uninteresting) {
                no_walk = false;
            }
            i += 1;
            continue 'args;
        }
        // ```c
        // if (!strcmp(arg, "--end-of-options")) {
        //         seen_end_of_options = 1;
        //         continue;
        // }
        // ```
        //
        // (revision.c:3062-3065.) Read after the pseudo-options and `--stdin`, and
        // ahead of `handle_revision_opt()` — so it is the *argv* rule here, while
        // the block above is the same rule inside the stdin reader.
        if origin[i] == Origin::Argv && !seen_end_of_options && a == "--end-of-options" {
            seen_end_of_options = true;
            i += 1;
            continue 'args;
        }
        // Everything `setup_revisions()` no longer treats as an option. Only a
        // token that looks like one is affected: a plain operand was never going
        // to reach an option arm anyway. `--` is not one of them — the separator is
        // found in a scan that runs before the option loop (revision.c:3015-3033),
        // so it still separates whatever `seen_end_of_options` says.
        let operand_only = seen_end_of_options && a.starts_with('-') && a != "--";
        // `handle_revision_opt()` is not reached at all in that state, so the
        // value-taking long options below stop claiming their argument.
        let long_opt_value = |argv: &[String], i: usize, name: &str| match operand_only {
            true => None,
            false => long_opt_value(argv, i, name),
        };
        // A sentinel no option arm can match, which is how the dispatch below is
        // sent straight to its operand arm. It cannot start with `-`, or the
        // "unknown flag" arm would claim it.
        const AFTER_END_OF_OPTIONS: &str = "\u{0}end-of-options";
        let dispatch: &str = match operand_only {
            true => AFTER_END_OF_OPTIONS,
            false => a,
        };
        // git's `parse_long_opt` takes a value attached (`--grep=x`) or detached
        // (`--grep x`); these are the rev-list options that carry one.
        for (name, sink) in [
            ("grep", &mut grep_pats as &mut Vec<String>),
            ("author", &mut author_pats),
            ("committer", &mut committer_pats),
        ] {
            if let Some(v) = long_opt_value(&argv, i, name) {
                sink.push(v.value);
                i += v.consumed;
                continue 'args;
            }
        }
        // `handle_revision_opt()`'s count-and-age arm (revision.c:2341-2399):
        // `--max-count`, `--max-count-oldest`, `--skip`, `-<digits>`, `-n`, and
        // the six date spellings. Each takes its value attached or in the next
        // argv slot (`parse_long_opt()`, diff.c:5380-5399), and the two
        // `die_for_incompatible_opt2()` conflicts live with the parse, so every
        // walking verb answers them identically. See [`crate::revopt`].
        match counts.parse(&argv, i) {
            Some(Ok(hit)) => {
                max_count = counts.max_count;
                skip_count = counts.skip;
                ages = counts.ages();
                if counts.no_walk_cleared {
                    no_walk = false;
                }
                i += hit.consumed;
                continue 'args;
            }
            // `-n` with nothing after it is `error()` inside
            // `handle_revision_opt()`, which `setup_revisions()` turns into the
            // usage block for the verbs that have one; every other refusal here
            // is a `die()`.
            Some(Err(message)) if message.starts_with('-') => {
                eprintln!("error: {message}");
                return Ok(ExitCode::from(128));
            }
            Some(Err(message)) => return Ok(fatal(&message)),
            None => {}
        }
        match dispatch {
            "--count" => count_only = true,
            // git toggles this with `revs->reverse ^= 1`, so an even number of
            // `--reverse` flags cancels out and leaves the default order.
            "--reverse" => reverse = !reverse,
            "--first-parent" => first_parent = true,
            "--objects" => objects = true,
            // ```c
            // } else if (!strcmp(arg, "--objects-edge")) {
            //         revs->tag_objects = 1;
            //         revs->tree_objects = 1;
            //         revs->blob_objects = 1;
            //         revs->edge_hint = 1;
            // ```
            //
            // (`revision.c`.) The object listing plus `mark_edges_uninteresting()`,
            // whose `show_edge` callback prints `-<id>` for every *uninteresting*
            // parent of a shown commit — which is how `pack-objects` learns the
            // boundary to delta against. The `-aggressive` spelling widens which
            // trees are marked, not which commits are printed.
            "--objects-edge" => {
                objects = true;
                edge_hint = true;
            }
            // `revs->edge_hint_aggressive = 1` on top of `edge_hint`
            // (revision.c:2526-2530): the aggressive spelling widens both which
            // trees are marked and which commits are printed — every excluded
            // command-line commit becomes an edge of its own.
            "--objects-edge-aggressive" => {
                objects = true;
                edge_hint = true;
                edge_aggressive = true;
            }
            // ```c
            // } else if (!strcmp(arg, "-z")) {
            //         line_term = '\0';
            //         info_term = '\0';
            // }
            // ```
            //
            // (builtin/rev-list.c:752-755, in the pre-scan that runs ahead of
            // `setup_revisions()`.) Both terminators go to NUL: records are
            // NUL-separated and every per-record extra is introduced by a NUL
            // rather than by a space.
            "-z" => nul_term = true,
            // `revs->unpacked = 1` (revision.c:2537-2538): `get_revision_1()`
            // then skips every commit a pack already holds
            // (`if (revs->unpacked && has_object_pack(...)) continue;`,
            // revision.c:4182).
            "--unpacked" => unpacked = true,
            // `die(_("--unpacked=<packfile> no longer supported"))`
            // (revision.c:2539-2540).
            s if s.starts_with("--unpacked=") => {
                return Ok(fatal("--unpacked=<packfile> no longer supported"));
            }
            "--no-kept-objects" => no_kept_on_disk = true,
            s if s.starts_with("--no-kept-objects=") => {
                if &s["--no-kept-objects=".len()..] == "on-disk" {
                    no_kept_on_disk = true;
                }
            }
            // Options `handle_revision_opt()` takes that change nothing `rev-list`
            // prints: they are read by `log_tree_commit()`/`show_log()` or by the
            // diff machinery, and `cmd_rev_list()` reaches neither — its own
            // `show_commit()` formats through `pretty_print_commit()` with a
            // context whose `expand_tabs_in_log` is left at 0 (builtin/rev-list.c:
            // 310-320). `--always`, `--root` and `--no-commit-id` shape diff output;
            // `--log-size`, `--show-linear-break` and `--show-signature` are
            // `show_log()`'s (revision.c:2575-2600, 2661-2700).
            "--always" | "--root" | "--no-commit-id" | "--log-size" | "--show-signature"
            | "--no-show-signature" | "--expand-tabs" | "--no-expand-tabs" => {}
            // `revs->track_linear` still meets `--graph` in `revision_opts_finish()`.
            "--show-linear-break" => track_linear = true,
            s if s.starts_with("--show-linear-break=") => track_linear = true,
            // `if (strtol_i(arg, 10, &val) < 0 || val < 0)
            //         die("'%s': not a non-negative integer", arg);`
            // (revision.c:2579-2583).
            s if s.starts_with("--expand-tabs=") => {
                let v = &s["--expand-tabs=".len()..];
                if crate::revopt::strtol_i(v).is_none_or(|n| n < 0) {
                    return Ok(fatal(&format!("'{v}': not a non-negative integer")));
                }
            }
            // `revs->date_mode.type = DATE_RELATIVE` (revision.c:2661-2663), which
            // is `--date=relative`.
            "--relative-date" => date_mode = super::log::DateMode::Relative,
            "--object-names" => object_names = true,
            "--no-object-names" => object_names = false,
            "--in-commit-order" => in_commit_order = true,
            "--parents" => show_parents = true,
            "--children" => show_children = true,
            "--boundary" => boundary = true,
            "--maximal-only" => maximal_only = true,
            "--left-right" => left_right = true,
            s @ ("--cherry-mark" | "--cherry-pick" | "--left-only" | "--right-only" | "--cherry")
                if side_option_conflict(s, left_only, right_only, cherry_mark, cherry_pick)
                    .is_some() =>
            {
                let message = side_option_conflict(s, left_only, right_only, cherry_mark, cherry_pick);
                return Ok(fatal(&message.expect("guarded")));
            }
            "--cherry-mark" => cherry_mark = true,
            "--cherry-pick" => cherry_pick = true,
            "--left-only" => left_only = true,
            "--right-only" => right_only = true,
            // `OPT_SET_INT('\0', "cherry", …)`: `--cherry` is the shorthand
            // `--right-only --cherry-mark --no-merges` (revision.c).
            "--cherry" => {
                right_only = true;
                cherry_mark = true;
                max_parents = Some(1);
            }
            // ```c
            // if (revs->exclude_promisor_objects)
            //         odb_for_each_object(revs->repo->objects, NULL, mark_uninteresting,
            //                             revs, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY);
            // ```
            //
            // (`prepare_revision_walk()`, revision.c:4001-4003.) Every object a
            // promisor pack holds is marked UNINTERESTING before the walk starts,
            // so the traversal never crosses from the objects this repository
            // realized into the ones the remote still owns. In a fresh partial
            // clone that is *everything*, and the listing is empty.
            // ```c
            // } else if (!strcmp(arg, "--exclude-promisor-objects")) {
            //         fetch_if_missing = 0;
            //         revs.exclude_promisor_objects = 1;
            // ```
            "--exclude-promisor-objects" => {
                gix::odb::store::set_fetch_if_missing(false);
                exclude_promisor = true;
            }
            // `--filter-print-omitted`: the objects the filter left out, as
            // `~<oid>` lines after the listing (builtin/rev-list.c:817-818,
            // 989-996).
            "--filter-print-omitted" => print_omitted = true,
            "--filter-provided-objects" => filter_provided_objects = true,
            "--ancestry-path" => ancestry_path = true,
            // ```c
            // if (skip_prefix(arg, "--progress=", &arg)) {
            //         show_progress = arg;
            //         continue;
            // }
            // ```
            //
            // (builtin/rev-list.c:809-811.) `start_delayed_progress()` only ever
            // writes to stderr, and `is_foreground_fd()` (progress.c:106-110)
            // keeps it silent off a terminal, so the option changes nothing that
            // is captured. The bare `--progress` spelling is not this option: it
            // falls through to `handle_revision_opt()` and is rejected.
            s if s.starts_with("--progress=") => {}
            // ```c
            // } else if (skip_prefix(arg, "--ancestry-path=", &optarg)) {
            //         revs->ancestry_path = 1;
            //         revs->simplify_history = 0;
            //         revs->limited = 1;
            //
            //         if (repo_get_oid_committish(revs->repo, optarg, &oid))
            //                 return error(msg, optarg);
            //         …
            //         commit_list_insert(c, &revs->ancestry_path_bottoms);
            // ```
            //
            // (`revision.c:2411-2426`.) The named commits *replace* the bottoms
            // the range would have supplied — `ancestry_path_implicit_bottoms`
            // stays 0 — and they accumulate, so several may be given.
            s if s.starts_with("--ancestry-path=") => {
                let spec = &s["--ancestry-path=".len()..];
                ancestry_path = true;
                match repo.rev_parse_single(spec.as_bytes()) {
                    Ok(id) => ancestry_bottoms.push(id.detach()),
                    Err(_) => {
                        // `handle_revision_opt()` returns `error()`, and
                        // `setup_revisions()` turns a negative return into
                        // `exit(128)` rather than the 129 a parse-options failure
                        // would give.
                        eprintln!(
                            "error: could not get commit for --ancestry-path argument {spec}"
                        );
                        return Ok(ExitCode::from(128));
                    }
                }
            }
            // ```c
            // } else if (!strcmp(arg, "--simplify-by-decoration")) {
            //         revs->simplify_merges = 1;
            //         revs->topo_order = 1;
            //         revs->rewrite_parents = 1;
            //         revs->simplify_history = 0;
            //         revs->simplify_by_decoration = 1;
            //         revs->limited = 1;
            //         revs->prune = 1;
            // ```
            //
            // (revision.c:2445-2452.) It is `--simplify-merges` with a different
            // `rev_compare_tree()` question, so it takes that pass whole.
            "--simplify-by-decoration" => {
                simplify_by_decoration = true;
                simplify_merges_opt = true;
                full_history = true;
                if order == Order::Date {
                    order = Order::Topo;
                }
            }
            "--show-pulls" => show_pulls = true,
            "-g" | "--walk-reflogs" => walk_reflogs = true,
            "--exclude-first-parent-only" => exclude_first_parent_only = true,
            "--bisect" => {
                if let Err(e) = seed_bisect_refs(&repo, negate, &mut seeds, &mut pending) {
                    return Ok(fatal_text(&e));
                }
                rev_input_given = true;
                bisect = true;
            }
            // `--bisect-all` and `--bisect-vars` are read by `cmd_rev_list()`'s own
            // leftover loop, *after* `setup_revisions()` — so unlike `--bisect`,
            // neither is a revision pseudo-option and neither seeds anything from
            // `refs/bisect/*`. They only ask for the search over whatever range the
            // rest of the command line named.
            "--bisect-all" => {
                bisect = true;
                bisect_all = true;
            }
            "--bisect-vars" => {
                bisect = true;
                bisect_vars = true;
            }
            "--test-bitmap" => test_bitmap = true,
            "--use-bitmap-index" => use_bitmap_index = true,
            // `revs->dense` (revision.c:2462-2465). `--dense` restores the
            // `repo_init_revisions()` default, so it is only ever an undo of an
            // earlier `--sparse`. Neither says anything without a pathspec: the
            // flag is read where `try_to_simplify_commit()` runs.
            // `OPT_CALLBACK_F(0, "date", …, parse_opt_date_mode)` in
            // `handle_revision_opt()`: the mode is a `parse_options` argument, so
            // both `--date=<mode>` and `--date <mode>` reach it, and an unknown one
            // is `die("unknown date format %s")` — 128, not the 129 a usage error
            // would give.
            "--date" => {
                let v = args.get(i + 1).cloned().unwrap_or_default();
                i += 1;
                match super::log::parse_date_mode(&v) {
                    Some(m) => date_mode = m,
                    None => return Ok(fatal(&format!("unknown date format {v}"))),
                }
            }
            s if s.starts_with("--date=") => {
                let v = &s["--date=".len()..];
                match super::log::parse_date_mode(v) {
                    Some(m) => date_mode = m,
                    None => return Ok(fatal(&format!("unknown date format {v}"))),
                }
            }
            "--sparse" => dense = false,
            "--dense" => dense = true,
            // ```c
            // } else if (!strcmp(arg, "--remove-empty")) {
            //         revs->remove_empty_trees = 1;
            // }
            // ```
            //
            // (revision.c.) Read where `try_to_simplify_commit()` compares a
            // parent, so like `--sparse`/`--dense` it says nothing without a
            // pathspec.
            "--remove-empty" => remove_empty = true,
            // ```c
            // } else if (!strcmp(arg, "--full-history")) {
            //         revs->simplify_history = 0;
            // }
            // ```
            //
            // (revision.c.) Nothing else: the walk is unchanged, and what changes
            // is that `try_to_simplify_commit()` stops pruning a merge's parent
            // list onto the first parent it is TREESAME to.
            "--full-history" => full_history = true,
            // ```c
            // } else if (!strcmp(arg, "--simplify-merges")) {
            //         revs->simplify_merges = 1;
            //         revs->topo_order = 1;
            //         revs->rewrite_parents = 1;
            //         revs->simplify_history = 0;
            //         revs->limited = 1;
            // }
            // ```
            //
            // (revision.c.) `topo_order` alone, so a `--date-order` already given
            // keeps its `sort_order` and stays date-topo; only the default date
            // order is upgraded.
            "--simplify-merges" => {
                simplify_merges_opt = true;
                full_history = true;
                if order == Order::Date {
                    order = Order::Topo;
                }
            }
            // ```c
            // } else if (!strcmp(arg, "--graph")) {
            //         graph_clear(revs->graph);
            //         revs->graph = graph_init(revs);
            // }
            // ```
            //
            // (revision.c.) Setting up the graph also turns on `revs->topo_order`
            // and `revs->rewrite_parents`. Both are observable in stock: on a
            // history where the two orders differ, `rev-list --graph --all` answers
            // in the `--topo-order` sequence and not the date one; and `rev-list
            // --graph --children` dies with `options '--parents' and '--children'
            // cannot be used together`, which is the `rewrite_parents && children`
            // check.
            "--graph" => {
                graph = true;
                // `graph_init()` → `graph_read_config()` (graph.c:420-443) runs
                // as the option is parsed, so `log.graphIndent` overrides an
                // earlier `--[no-]graph-indent` and a later one overrides it.
                match crate::repo_settings::config_bool_strict(&repo, "log.graphIndent") {
                    Ok(Some(v)) => no_graph_indent = !v,
                    Ok(None) => {}
                    Err(message) => return Ok(fatal(&message)),
                }
            }
            // revision.c:2661-2666.
            "--graph-indent" | "--no-graph-indent" => {
                no_graph_indent = dispatch == "--no-graph-indent";
                graph_indent_set = true;
            }
            // ```c
            // } else if (!strcmp(arg, "--no-graph")) {
            //         graph_clear(revs->graph);
            //         revs->graph = NULL;
            // }
            // ```
            //
            // (revision.c.) The implied `--topo-order` and parent rewrite are set by
            // `revision_opts_finish()` once the whole command line has been read
            // (revision.c:2749-2752), so clearing the graph here takes both with it.
            // That deferral is why the order is applied after this loop rather than
            // in the `--graph` arm.
            "--no-graph" => graph = false,
            "--merge" => show_merge = true,
            // `if (argc <= 1) return error("bad --default argument");`, which
            // `setup_revisions()` turns into exit 128.
            "--default" => {
                i += 1;
                match argv.get(i) {
                    Some(v) => default_rev = Some(v.clone()),
                    None => {
                        eprintln!("error: bad --default argument");
                        return Ok(ExitCode::from(128));
                    }
                }
            }
            // Only the stuck form exists (`skip_prefix()`), so a bare
            // `--graph-lane-limit` stays unknown.
            s if s.starts_with("--graph-lane-limit=") => {
                match crate::revopt::parse_count(&s["--graph-lane-limit=".len()..]) {
                    Ok(n) => graph_max_lanes = i64::from(n),
                    Err(message) => return Ok(fatal(&message)),
                }
            }
            "--ignore-missing" => ignore_missing = true,
            // ```c
            // } else if (!strcmp(arg, "--reflog")) {
            //         add_reflogs_to_pending(revs, *flags);
            // ```
            //
            // (revision.c:2766-2767.) A pseudo-option like the ref selectors, and
            // it lands in the same pending list at the same argv position — but it
            // reads no pattern, so the `--exclude` patterns standing beside it are
            // neither applied nor cleared. `*flags` is what `--not` holds, which is
            // also what cancels a `--no-walk` seen earlier (the shared check at the
            // end of this loop does that).
            "--reflog" => {
                // `add_reflogs_to_pending()` fills its `all_refs_cb` by hand rather
                // than through `init_all_refs_cb()`, so it never sets
                // `rev_input_given`: in a repository with no reflogs at all it pends
                // nothing, and `cmd_rev_list()`'s empty-pending check is then the
                // usage block rather than an empty listing.
                for id in super::shortlog::reflog_pending(&repo)? {
                    seeds.push(Seed {
                        id,
                        uninteresting: negate,
                        symmetric_left: false,
                        bottom: negate,
                        cmdline_commit: false,
                    });
                    rev_input_given = true;
                }
            }
            // `revs->encode_email_headers` (revision.c:2526-2529).
            // `builtin/rev-list.c`'s `struct pretty_print_context ctx = {0}` never
            // copies it, so — unlike `log` — the flag changes nothing this command
            // prints. It is still `setup_revisions()`'s option and must be
            // accepted; see [`super::log::EmailStyle::REV_LIST`].
            "--encode-email-headers" | "--no-encode-email-headers" => {}
            // ```c
            // } else if (!strcmp(arg, "--single-worktree")) {
            //         revs->single_worktree = 1;
            // ```
            //
            // (`revision.c:2903-2904`.) The flag only decides whether `--all` and
            // `--reflog` reach into *other* worktrees' HEADs; this port reads the
            // main ref store either way, so setting it changes nothing here. It is
            // still `setup_revisions()`'s option and rejecting it is a refusal git
            // never prints.
            "--single-worktree" => {}
            "--topo-order" => order = Order::Topo,
            "--date-order" => order = Order::DateTopo,
            "--author-date-order" => order = Order::AuthorDateTopo,
            "--merges" => min_parents = 2,
            "--no-merges" => max_parents = Some(1),
            "--no-min-parents" => min_parents = 0,
            "--no-max-parents" => max_parents = None,
            "--commit-header" => include_header = true,
            "--no-commit-header" => include_header = false,
            "--header" => verbose_header = true,
            "--timestamp" => show_timestamp = true,
            "--not" => negate = !negate,
            // `--encoding[=]<enc>`, which the pretty formats take just as `log` does:
            // `parse_long_opt()` accepts the stuck and the separate spelling and dies
            // with `Option '--encoding' requires a value` when the value is missing
            // (revision.c:2701-2707). Any name is taken; one iconv cannot use leaves
            // the message as stored ([`super::log::logmsg_reencode`]).
            s if s == "--encoding" || s.starts_with("--encoding=") => {
                let v = match s.strip_prefix("--encoding=") {
                    Some(v) => v.to_string(),
                    None => {
                        i += 1;
                        match argv.get(i) {
                            Some(v) => v.clone(),
                            None => return Ok(fatal("Option '--encoding' requires a value")),
                        }
                    }
                };
                log_encoding = Some(if v == "none" { String::new() } else { v });
            }
            "--no-walk" => no_walk = true,
            "--do-walk" => no_walk = false,
            // ```c
            // if (!strcmp(arg, "--stdin")) {
            //         if (revs->disable_stdin) { … continue; }
            //         if (revs->read_from_stdin++)
            //                 die("--stdin given twice?");
            //         read_revisions_from_stdin(revs, &prune_data);
            //         continue;
            // }
            // ```
            //
            // (`revision.c:3047-3057`.) The read happens *here*, in the middle of
            // the argument scan, so the lines are spliced in at this position and
            // the scan carries on over them with whatever `--not` currently holds.
            "--stdin" => {
                if read_stdin {
                    return Ok(fatal("--stdin given twice?"));
                }
                read_stdin = true;
                let (read, paths) = read_revisions_from_stdin()?;
                pathspecs.extend(paths);
                let mut lines: Vec<String> = Vec::with_capacity(read.len() + 1);
                let mut kinds: Vec<Origin> = Vec::with_capacity(read.len() + 1);
                for (line, after_end_of_options) in read {
                    lines.push(line);
                    kinds.push(match after_end_of_options {
                        true => Origin::StdinAfterEndOfOptions,
                        false => Origin::Stdin,
                    });
                }
                // `read_revisions_from_stdin()`'s `int flags = 0;` is its own, so
                // the block starts with `--not` cleared and the argv scan gets its
                // state back at the sentinel.
                lines.push(String::new());
                kinds.push(Origin::StdinEnd(negate));
                negate = false;
                argv.splice(i + 1..i + 1, lines);
                origin.splice(i + 1..i + 1, kinds);
            }
            "-i" | "--regexp-ignore-case" => ignore_case = true,
            "-E" | "--extended-regexp" => dialect = Dialect::Extended,
            "-F" | "--fixed-strings" => dialect = Dialect::Fixed,
            "-P" | "--perl-regexp" => dialect = Dialect::Perl,
            "--basic-regexp" => dialect = Dialect::Basic,
            "--all-match" => all_match = true,
            "--invert-grep" => invert_grep = true,
            "--no-filter" => filter = None,
            "--pretty" => {
                verbose_header = true;
                pretty = Some(Pretty::Medium);
            }
            // `--oneline` is git`s `--pretty=oneline --abbrev-commit`, and
            // `--abbrev-commit`/`--no-abbrev-commit` shorten the object name on
            // their own (`rev_list.c` shares `cmd_log_init`s parser here).
            "--oneline" => {
                verbose_header = true;
                pretty = Some(Pretty::Oneline);
                abbrev_commit = true;
            }
            "--abbrev-commit" => abbrev_commit = true,
            "--no-abbrev-commit" => abbrev_commit = false,
            // `revs->abbrev` (revision.c:2639-2653). It is the *minimum* width
            // `repo_find_unique_abbrev()` is asked for, clamped to
            // `[MINIMUM_ABBREV, hexsz]`; `--no-abbrev` is git's zero, and
            // `builtin/rev-list.c:277-282` prints the whole id unless
            // `--abbrev-commit` and a non-zero `revs->abbrev` are both set — so
            // `--abbrev=8` on its own changes nothing here.
            "--no-abbrev" => abbrev_len = Some(0),
            "--abbrev" => abbrev_len = None,
            s if s.starts_with("--abbrev=") => {
                abbrev_len = Some(crate::abbrev::parse_abbrev_arg(
                    &s["--abbrev=".len()..],
                    repo.object_hash().len_in_hex(),
                ));
            }
            "--" => {
                // Everything after `--` is a pathspec, never a rev or flag.
                pathspecs.extend(argv[i + 1..].iter().map(|s| s.as_bytes().to_vec()));
                break;
            }
            // `--exclude=<glob>` accumulates until the next ref-selecting option
            // consumes and clears it (`clear_ref_exclusions`); anything else in
            // between leaves the accumulation alone.
            "--exclude" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("error: option 'exclude' requires a value");
                    return Ok(usage_error());
                };
                ref_excludes.push(v.clone());
            }
            s if s.starts_with("--exclude=") => {
                ref_excludes.push(s["--exclude=".len()..].to_string());
            }
            "--indexed-objects" => {
                if let Err(e) = seed_index_objects(&repo, negate, &mut pending) {
                    return Ok(fatal(&e));
                }
            }
            // ```c
            // } else if (!strcmp(arg, "--alternate-refs")) {
            //         add_alternate_refs_to_pending(revs, *flags);
            // ```
            //
            // (`revision.c:2904-2905`.) `add_one_alternate_ref()`
            // (`revision.c:1866-1876`) queues each id `odb_for_each_alternate_ref()`
            // yields with `get_reference()` + `add_pending_object()`, under the
            // hex text as its name — so an annotated tag tip is peeled by the
            // walk, exactly as a `<rev>` operand would be, and carries the flags
            // `--not` holds at this argv position.
            "--alternate-refs" => {
                for id in crate::alternate_refs::tips(&repo) {
                    // `get_reference()`'s `die("bad object %s", name)` under the name
                    // `add_one_alternate_ref()` gives every tip (revision.c:1873-1878,
                    // :359-369): an alternate's ref whose object this repository
                    // cannot read — a receive-pack quarantine's view of a broken ref
                    // in the store it is about to migrate into, say.
                    if repo.find_object(id).is_err() {
                        return Ok(fatal("bad object .alternate"));
                    }
                    let cmdline_commit = names_a_commit(&repo, id);
                    if let Some(id) = peel_recording_tags(&repo, id, negate, &mut pending) {
                        seeds.push(Seed {
                            id,
                            uninteresting: negate,
                            symmetric_left: false,
                            bottom: negate,
                            cmdline_commit,
                        });
                    }
                }
            }
            s if s.starts_with("--exclude-hidden=") => {
                // `if (exclusions->hidden_refs_configured) die(…)` — the flag is
                // set by the *config walk*, so a second `--exclude-hidden=` is
                // refused only when the first one actually found a pattern.
                if hidden_configured {
                    return Ok(fatal("--exclude-hidden= passed more than once"));
                }
                match hidden_ref_patterns(&repo, &s["--exclude-hidden=".len()..]) {
                    Ok(patterns) => {
                        hidden_configured = true;
                        hidden_refs = patterns;
                    }
                    Err(e) => return Ok(fatal(&e)),
                }
            }
            "--glob" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("error: option 'glob' requires a value");
                    return Ok(usage_error());
                };
                let sel = super::log::RefSelection::new(
                    0,
                    super::log::RefSelector::Glob,
                    Some(v),
                    std::mem::take(&mut ref_excludes),
                    negate,
                );
                operands.ignore_missing = ignore_missing;
                operands.tolerant = exclude_promisor || !missing_action_is_error;
                if let Err(e) = seed_ref_set(
                    &repo,
                    &mut operands,
                    &sel,
                    negate,
                    &hidden_refs,
                    &mut seeds,
                    &mut pending,
                    walk_reflogs.then_some(&mut reflog_names),
                ) {
                    return Ok(fatal_text(&e));
                }
                rev_input_given = true;
            }
            s if super::log::ref_selector(s).is_some() => {
                // Seeded in place: git processes a ref-set selector where it
                // appears, and with every commit sharing a timestamp the seed
                // order is what decides the output order.
                let (kind, pattern) = super::log::ref_selector(s).expect("checked above");
                // `handle_revision_pseudo_opt()` refuses the three *narrowed*
                // selectors once `--exclude-hidden=` has been seen, because their
                // callback is handed a trimmed name that a `refs/…` hideRefs
                // pattern could never match. `--all` and `--glob=` are not
                // refused; they see the full name.
                if hidden_configured {
                    if let Some(name) = match kind {
                        super::log::RefSelector::Branches => Some("--branches"),
                        super::log::RefSelector::Tags => Some("--tags"),
                        super::log::RefSelector::Remotes => Some("--remotes"),
                        _ => None,
                    } {
                        eprintln!(
                            "error: options '--exclude-hidden' and '{name}' cannot be used together"
                        );
                        return Ok(usage_error());
                    }
                }
                let sel = super::log::RefSelection::new(
                    0,
                    kind,
                    pattern,
                    std::mem::take(&mut ref_excludes),
                    negate,
                );
                operands.ignore_missing = ignore_missing;
                operands.tolerant = exclude_promisor || !missing_action_is_error;
                if let Err(e) = seed_ref_set(
                    &repo,
                    &mut operands,
                    &sel,
                    negate,
                    &hidden_refs,
                    &mut seeds,
                    &mut pending,
                    walk_reflogs.then_some(&mut reflog_names),
                ) {
                    return Ok(fatal_text(&e));
                }
                rev_input_given = true;
            }
            s if s.starts_with("--pretty=") || s.starts_with("--format=") => {
                let spec = s.split_once('=').expect("checked above").1;
                verbose_header = true;
                match get_commit_format(Some(&repo), spec) {
                    Ok(Some((p, _))) => pretty = Some(p),
                    // A value that names no known format and carries no `%` is
                    // what git reports as an invalid `--pretty` argument.
                    Ok(None) => return Ok(fatal(&format!("invalid --pretty format: {spec}"))),
                    Err(e) => return Ok(fatal(&e.to_string())),
                }
            }
            s if s.starts_with("--disk-usage") => {
                match &s["--disk-usage".len()..] {
                    "" => {}
                    "=human" => disk_usage_human = true,
                    v if v.starts_with('=') => {
                        leftover_failure.get_or_insert(Some(format!(
                            "invalid value for '--disk-usage=<format>': '{}', the only allowed format is 'human'",
                            &v[1..]
                        )));
                    }
                    _ => {
                        leftover_failure.get_or_insert(None);
                    }
                }
                disk_usage = true;
                quiet = true;
            }
            s if s.starts_with("--no-walk=") => {
                match &s["--no-walk=".len()..] {
                    "sorted" => unsorted_input = false,
                    "unsorted" => unsorted_input = true,
                    // `handle_revision_pseudo_opt` returns the error to
                    // `setup_revisions`, which then prints the usage block too.
                    _ => {
                        eprintln!("error: invalid argument to --no-walk");
                        return Ok(usage_error());
                    }
                }
                no_walk = true;
            }
            // `parse_missing_action_value()` (builtin/rev-list.c) clears
            // `fetch_if_missing` for every action but `error`: an action that
            // *reports* an absence must not repair it on the way past, or the
            // walk changes what it is measuring. `MA_ERROR` deliberately keeps
            // the lazy fetch on, which is why `--missing=error` succeeds in a
            // partial clone rather than dying on the objects the clone skipped.
            // `if (!strcmp(arg, "--missing-only")) continue;` (builtin/rev-list.c:894-895):
            // the pre-scan above already took it.
            "--missing-only" => {}
            s if s.starts_with("--missing=") => match &s["--missing=".len()..] {
                "allow-any" => {
                    gix::odb::store::set_fetch_if_missing(false);
                    missing = Missing::AllowAny;
                }
                "print" => {
                    gix::odb::store::set_fetch_if_missing(false);
                    missing = Missing::Print;
                }
                // ```c
                // if (!strcmp(value, "print-info")) {
                //         arg_missing_action = MA_PRINT_INFO;
                //         fetch_if_missing = 0;
                //         return 1;
                // }
                // ```
                //
                // (`parse_missing_action_value()`, builtin/rev-list.c:523-527.)
                // It records the same objects `print` does; the difference is
                // only in how [`print_missing_object`] renders them.
                "print-info" => {
                    gix::odb::store::set_fetch_if_missing(false);
                    missing = Missing::PrintInfo;
                }
                "allow-promisor" => {
                    gix::odb::store::set_fetch_if_missing(false);
                    missing = Missing::AllowPromisor;
                }
                // git leaves an unrecognised value on the default action.
                _ => missing = Missing::Error,
            },
            // `parse_list_objects_filter(&revs->filter, arg)` (revision.c:2926-2927):
            // a repeated `--filter` extends the first into a `combine:`, and a bad
            // spec dies where it is read.
            s if s.starts_with("--filter=") => {
                let spec = &s.as_bytes()["--filter=".len()..];
                if let Err(message) = list_objects_filter::parse_list_objects_filter(&mut filter, spec, false) {
                    return Ok(fatal(&message));
                }
            }
            // The notes switches as `handle_revision_opt()` keeps them
            // (revision.c:2584-2616): `revs->show_notes` is what
            // `cmd_rev_list()` refuses, once the whole command line is read, so a
            // later `--no-notes` takes an earlier `--notes` back.
            "--notes" | "--show-notes" => {
                show_notes = true;
                show_notes_given = true;
            }
            s if s.starts_with("--notes=") || s.starts_with("--show-notes=") => {
                show_notes = true;
                show_notes_given = true;
            }
            "--no-notes" => {
                show_notes = false;
                show_notes_given = true;
            }
            // `use_default_notes` only chooses *which* notes; it turns none on.
            "--standard-notes" => show_notes_given = true,
            "--no-standard-notes" => {}
            "--show-notes-by-default" => show_notes_by_default = true,
            s if s.starts_with("--min-parents=") => {
                let v = &s["--min-parents=".len()..];
                match parse_git_int(v) {
                    Some(n) => min_parents = n,
                    None => return Ok(not_an_integer(v)),
                }
            }
            s if s.starts_with("--max-parents=") => {
                let v = &s["--max-parents=".len()..];
                match parse_git_int(v) {
                    // git stores a negative max-parents as -1: "no upper limit".
                    Some(n) => max_parents = if n < 0 { None } else { Some(n as usize) },
                    None => return Ok(not_an_integer(v)),
                }
            }
            // What `handle_revision_opt()` does not own goes to `diff_opt_parse()`
            // (revision.c:2758-2762): a diff option is taken here, with its
            // detached value, and its effect is judged once the scan is over.
            // Anything it does not claim either is left over — a revision never
            // starts with `-` — and `cmd_rev_list()`'s own loop refuses it with the
            // usage block once `setup_revisions()` has finished. See
            // `leftover_failure`.
            //
            // parse-options sees argv only up to the `--` `setup_revisions()` cut
            // off before its loop, and never the `--stdin` lines.
            s if s.starts_with('-') => {
                let end = (i + 1..argv.len())
                    .find(|&j| origin[j] != Origin::Argv || argv[j] == "--")
                    .unwrap_or(argv.len());
                match super::diff_opt_parse::diff_opt_parse(&repo, &argv[i..end], &mut diffopt) {
                    super::diff_opt_parse::Step::Took(n) => i += n - 1,
                    super::diff_opt_parse::Step::Exit(code) => return Ok(code),
                    super::diff_opt_parse::Step::Unknown => {
                        leftover_failure.get_or_insert(None);
                    }
                }
            }
            // `handle_revision_arg_1()`'s guard ahead of `handle_dotdot()`: a
            // bare `..` is the pathspec for the parent directory, never
            // `HEAD..HEAD`. `setup_revisions()` then sends it to
            // `append_prune_data()`, and the pathspec layer rejects it for
            // leaving the repository. See
            // [`crate::objname::is_parent_directory_pathspec`].
            s if origin[i] == Origin::Argv
                && crate::objname::is_parent_directory_pathspec(s, seen_dashdash) =>
            {
                pathspecs.push(s.as_bytes().to_vec());
            }
            _ => {
                // `dispatch` may be the end-of-options sentinel; the operand itself
                // is always the argument as written.
                let s = a;
                // Everything `get_oid_basic()` writes for an operand read off
                // argv, in git's order and with `handle_dotdot_1()`'s `||`
                // short-circuit across a range's endpoints. `rev-list` runs the
                // same `setup_revisions()` as `log`, so the rule is shared rather
                // than restated.
                //
                // `read_revisions_from_stdin()` brackets its loop with
                // `cfg->warn_on_object_refname_ambiguity = 0`, which gates
                // `get_oid_basic()`'s *full-hex* branch alone — a plain refname on
                // stdin still warns, and does so at this position.
                let from_stdin = origin[i] != Origin::Argv;
                super::log::warn_operand(&repo, s, !from_stdin);
                operands.ignore_missing = ignore_missing;
                operands.tolerant = exclude_promisor || !missing_action_is_error;
                if let Err(e) = seed_operand(
                    &repo,
                    &mut operands,
                    s,
                    negate,
                    seen_dashdash || from_stdin,
                    &mut seeds,
                    &mut pending,
                ) {
                    // `handle_revision_arg_1()`'s `get_short_oid()` reports come out while the
                    // operand is resolved, ahead of whatever `setup_revisions()` then makes
                    // of its failure; `cmd_rev_list()` sets no `REVARG_COMMITTISH`.
                    if e == unresolvable_in(&repo, s, seen_dashdash || from_stdin) {
                        let report = crate::objname::revision_arg_report(&repo, s, false, seen_dashdash || from_stdin, false);
                        eprint!("{report}");
                    }
                    // `setup_revisions()`'s filename fallback, which `rev-list`
                    // shares with `log` because both run the same function:
                    //
                    // ```c
                    // if (handle_revision_arg(arg, revs, flags, revarg_opt)) {
                    //         int j;
                    //         if (seen_dashdash || *arg == '^')
                    //                 die(_("bad revision '%s'"), arg);
                    //
                    //         /* If we didn't have a "--":
                    //          * (1) all filenames must exist;
                    //          * (2) all rev-args must not be interpretable
                    //          *     as a valid filename.
                    //          * but the latter we have checked in the main loop.
                    //          */
                    //         for (j = i; j < argc; j++)
                    //                 verify_filename(revs->prefix, argv[j], j == i);
                    //
                    //         append_prune_data(&prune_data, argv + i);
                    //         break;
                    // }
                    // ```
                    //
                    // (revision.c:3080-3097, v2.55.0.) The operand that failed and
                    // every operand after it become prune data, and the scan stops.
                    // This file only ever raised the `die()`, so `git rev-list HEAD
                    // <path>` — the spelling t6001 and t6000 use throughout — was an
                    // `ambiguous argument` fatal while `git log <path>` worked.
                    //
                    // A `^`-prefixed operand and a vector carrying `--` anywhere take
                    // the short `bad revision` instead; a `--stdin` line is never
                    // prune data at all, which is the same `cant_be_filename` gate
                    // `seed_revision()` was handed above.
                    //
                    // The fallback belongs to `handle_revision_arg()` *returning*
                    // non-zero, not to every way the operand can fail: the name that
                    // resolved and is also a file (`verify_non_filename()`), the
                    // well-formed hex the database does not have (`get_reference()`'s
                    // `bad object`) and the merge-base failures all `die()` from
                    // inside, below this branch. Those carry their own finished
                    // stderr text, so the one error that means "did not resolve" is
                    // the one `unresolvable_in()` would have produced for this
                    // operand.
                    // `ret = revs->ignore_missing ? 0 : -1` (revision.c:2224) is
                    // `handle_revision_arg()` *succeeding* with nothing pended, so
                    // it stands ahead of the filename fallback and still counts as
                    // revision input.
                    if ignore_missing && e == unresolvable_in(&repo, s, false) {
                        note_parsed(&repo, s, &seeds[seeds_before..], &mut parsed_commits)?;
                        rev_input_given = true;
                        i += 1;
                        continue 'args;
                    }
                    // `verify_filename()` is run on the failed operand too, and
                    // its first branch has its own words:
                    //
                    // ```c
                    // if (looks_like_pathspec(arg) || check_filename(prefix, arg))
                    //         return;
                    // die_verify_filename(repo, prefix, arg, diagnose_misspelt_rev);
                    // ```
                    //
                    // …where `die_verify_filename()` answers `option '%s' must come
                    // before non-option arguments` for a token starting with `-`
                    // (setup.c:264-291). Only an operand that got here *looking*
                    // like an option can see it, which after `--end-of-options` is
                    // exactly what `--grep merge` is.
                    if e == unresolvable_in(&repo, s, false)
                        && origin[i] == Origin::Argv
                        && !seen_dashdash
                        && !s.starts_with('^')
                        && s.starts_with('-')
                    {
                        if let Some(msg) = crate::setup::verify_filename(s, true) {
                            eprintln!("fatal: {msg}");
                            return Ok(ExitCode::from(128));
                        }
                    }
                    if e == unresolvable_in(&repo, s, false)
                        && origin[i] == Origin::Argv
                        && !seen_dashdash
                        && !s.starts_with('^')
                        && super::log::spec_is_path(&repo, s)
                    {
                        // `j == i` picks the wording, and it is false for every
                        // operand after the first: those fail with `no such path in
                        // the working tree` rather than `ambiguous argument`.
                        for tail in &argv[i + 1..] {
                            if let Some(msg) = crate::setup::verify_filename(tail, false) {
                                eprintln!("fatal: {msg}");
                                return Ok(ExitCode::from(128));
                            }
                        }
                        pathspecs.extend(argv[i..].iter().map(|p| p.as_bytes().to_vec()));
                        break 'args;
                    }
                    return Ok(fatal_text(&e));
                }
                note_parsed(&repo, s, &seeds[seeds_before..], &mut parsed_commits)?;
                rev_input_given = true;
                // `add_pending_object_with_path()` (revision.c:305-318): once `-g`
                // has been read, a commit operand is handed to
                // `add_reflog_for_walk()` instead of the pending list, and that
                // `die("cannot walk reflogs for %s", name)`s on an UNINTERESTING
                // one (reflog-walk.c:165-166). An operand read *before* `-g` was
                // pended as an ordinary commit and has no reflog walked for it.
                if walk_reflogs {
                    if let Some(name) = super::log::reflog_excluded_tip(
                        &repo,
                        &[s.to_string()],
                        &[negate],
                        seen_dashdash,
                    ) {
                        return Ok(fatal(&format!("cannot walk reflogs for {name}")));
                    }
                    reflog_names.push(s.to_string());
                }
            }
        }
        // `add_pending_object_with_path()` clears `revs->no_walk` the moment an
        // object carrying UNINTERESTING joins the pending list, which is
        // `git-rev-list(1)`'s "This has no effect if a range is specified": every
        // spelling that excludes — `^<rev>`, the left side of `<a>..<b>`, the merge
        // bases of `<a>...<b>`, anything after `--not`, `--branches`/`--tags`/`--all`
        // while `--not` is in force — cancels a `--no-walk` seen before it. Both are
        // positional, so a `--no-walk` written afterwards turns walking off again.
        // The object need not be a commit, or even be read later on.
        if operands.take_excluded() || seeds[seeds_before..].iter().any(|s| s.uninteresting) {
            no_walk = false;
        }
        i += 1;
    }

    // `if (revs->show_merge) prepare_show_merge(revs);` (revision.c:3123-3124),
    // once every argument is in: `HEAD` with `SYMMETRIC_LEFT`, the other head,
    // their merge bases as `UNINTERESTING | BOTTOM`, and the conflicted paths in
    // place of the pathspec that selected them. See
    // [`super::log::prepare_show_merge`].
    if show_merge {
        let merge = match super::log::prepare_show_merge(&repo, &pathspecs)? {
            Ok(merge) => merge,
            Err(message) => return Ok(fatal(&message)),
        };
        if walk_reflogs {
            if let Some(base) = merge.bases.first() {
                return Ok(fatal(&format!("cannot walk reflogs for {base}")));
            }
        }
        for (id, left) in [(merge.head, true), (merge.other, false)] {
            seeds.push(Seed {
                id,
                uninteresting: false,
                symmetric_left: left,
                bottom: false,
                // `add_pending_object()` alone: no `revs->cmdline` entry.
                cmdline_commit: false,
            });
        }
        for base in merge.bases {
            seeds.push(Seed {
                id: base,
                uninteresting: true,
                symmetric_left: false,
                bottom: true,
                // `add_rev_cmdline_list(revs, bases, REV_CMD_MERGE_BASE, …)`.
                cmdline_commit: true,
            });
        }
        pathspecs = merge
            .paths
            .iter()
            .map(|p| [b":(top,literal)".as_slice(), p.as_slice()].concat())
            .collect();
        rev_input_given = true;
    }

    // `if (revs->def && !revs->pending.nr && !revs->rev_input_given)` right after
    // `prepare_show_merge()` (revision.c:3125-3133): the default is pended like an
    // operand, under its own name. See [`super::log::resolve_default`].
    if let Some(def) = default_rev.as_deref() {
        if seeds.is_empty() && pending.is_empty() && !rev_input_given {
            if let Err(message) = super::log::resolve_default(&repo, def) {
                return Ok(fatal(&message));
            }
            let pending_before = pending.len();
            if let Err(e) = seed_revision(&repo, def, false, true, &mut seeds, &mut pending) {
                return Ok(fatal_text(&e));
            }
            // `add_pending_object_with_mode()` passes no path, unlike an operand's
            // `oc.path`, so a tree or blob default is listed with an empty name.
            for entry in &mut pending[pending_before..] {
                if entry.kind != gix::object::Kind::Tag {
                    entry.name.clear();
                }
            }
        }
    }

    // ```c
    // if (revs->graph) {
    //         revs->topo_order = 1;
    //         revs->rewrite_parents = 1;
    // }
    // ```
    //
    // (`revision_opts_finish()`, revision.c:2749-2752.) It runs once the whole
    // command line has been read, so a `--no-graph` written after a `--graph`
    // cancels both. `topo_order` alone, so a `--date-order` already given keeps its
    // `sort_order` and stays date-topo; only the default date order is upgraded.
    // `revision_opts_finish()` (revision.c:2744-2747).
    if graph && track_linear {
        return Ok(fatal("options '--show-linear-break' and '--graph' cannot be used together"));
    }
    if graph && order == Order::Date {
        order = Order::Topo;
    }
    // `diff_setup_done(&revs->diffopt)` (revision.c:3212), ahead of the walk and
    // graph conflicts below; `revs->diffopt.pathspec` is the prune data.
    if let Err(message) = diffopt.setup_done(&pathspecs) {
        return Ok(fatal(&message));
    }
    // `if (revs.diffopt.flags.quick) info.flags |= REV_LIST_QUIET;`
    // (builtin/rev-list.c:799-800).
    if diffopt.quick {
        quiet = true;
    }
    // A diff option whose effect on this walk's own output is not drawn here
    // (see [`super::diff_opt_parse::DiffOpts::unported`]) keeps the refusal every
    // unclaimed option gets.
    if diffopt.unported(graph, verbose_header) {
        leftover_failure.get_or_insert(None);
    }
    // `if (revs->reflog_info && revs->limited) die(...)` (revision.c:3180-3181),
    // ahead of the `--parents`/`--children` check. A reflog walk hands its entries
    // out in reflog order, and every option that makes `setup_revisions()` set
    // `revs->limited` asks for a limited, re-sorted list first — `--graph` among
    // them, through the `topo_order` it has just implied.
    if walk_reflogs
        && (order != Order::Date
            || show_merge
            || show_children
            || simplify_merges_opt
            || simplify_by_decoration
            || ancestry_path
            || left_only
            || right_only
            || cherry_mark
            || cherry_pick)
    {
        return Ok(fatal("cannot combine --walk-reflogs with history-limiting options"));
    }
    // `want_ancestry()` is `revs->rewrite_parents || revs->children.name`, and the
    // die reads the first as `--parents` however it was turned on — which `--graph`,
    // `--simplify-merges` and `--simplify-by-decoration` do (revision.c:2439-2452).
    if (show_parents || graph || simplify_merges_opt) && show_children {
        return Ok(fatal(
            "options '--parents' and '--children' cannot be used together",
        ));
    }
    if graph && reverse {
        return Ok(fatal(
            "options '--graph' and '--reverse' cannot be used together",
        ));
    }
    // The third leg of `die_for_incompatible_opt3(graph, reverse, reflog_info)`
    // (revision.c:3190-3192); `--graph` with `-g` has already died above.
    if reverse && walk_reflogs {
        return Ok(fatal("options '--reverse' and '--walk-reflogs' cannot be used together"));
    }
    // `die_for_incompatible_opt2(!!revs->boundary, "--boundary",
    // !!revs->maximal_only, "--maximal-only")` (revision.c:3194-3195).
    if boundary && maximal_only {
        return Ok(fatal("options '--boundary' and '--maximal-only' cannot be used together"));
    }
    if graph && no_walk {
        return Ok(fatal(
            "options '--no-walk' and '--graph' cannot be used together",
        ));
    }
    // `if (revs->graph_max_lanes > 0 && !revs->graph) die(…)` (revision.c:3200-3201).
    if graph_max_lanes > 0 && !graph {
        return Ok(fatal("the option '--graph-lane-limit' requires '--graph'"));
    }
    // revision.c:3241-3242.
    if graph_indent_set && !graph {
        return Ok(fatal("the option '--[no-]graph-indent' requires '--graph'"));
    }
    // The graph draws one block per commit record. `--objects` interleaves object
    // names between those blocks unprefixed, and `--count`/`--quiet`/`--disk-usage`
    // draw the rows with no record at all; neither shape is rendered here, so those
    // combinations keep the refusal they already had rather than printing something
    // that is not what stock prints.
    if graph && (objects || count_only || quiet || missing_only || disk_usage) {
        return Ok(usage_error());
    }

    // ```c
    // if (!line_term) {
    //         if (revs.graph || revs.verbose_header || show_disk_usage ||
    //             info.show_timestamp || info.header_prefix || bisect_list ||
    //             use_bitmap_index || revs.edge_hint || revs.left_right ||
    //             revs.cherry_mark)
    //                 die(_("-z option used with unsupported option"));
    // }
    // ```
    //
    // (builtin/rev-list.c:876-882.) `info.header_prefix` is still NULL here —
    // it is assigned further down, at line 890 — so the `--pretty` half of that
    // test is carried by `verbose_header` alone.
    if let Some(failure) = leftover_failure {
        // `parse_pathspec()` is `setup_revisions()`'s too.
        if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &pathspecs) {
            eprintln!("fatal: {msg}");
            return Ok(ExitCode::from(128));
        }
        // `get_reference()` parses every commit it pends (revision.c:389-400),
        // and parsing the first one reads `info/grafts` (commit.c:287-314) —
        // so the deprecation advice is already out when the usage follows.
        if !seeds.is_empty() || !pending.is_empty() {
            repo.commit_grafts();
        }
        return Ok(match failure {
            Some(text) => fatal(&text),
            None => usage_error(),
        });
    }
    if nul_term
        && (graph
            || verbose_header
            || disk_usage
            || show_timestamp
            || bisect
            || test_bitmap
            || use_bitmap_index
            || edge_hint
            || left_right
            || cherry_mark)
    {
        return Ok(fatal("-z option used with unsupported option"));
    }
    // `--timestamp` reads each shown commit's date through the commit-graph,
    // opened on first use.
    let timestamp_graph: std::cell::OnceCell<Option<gix::commitgraph::Graph>> = std::cell::OnceCell::new();

    // `parse_pathspec()` runs inside `setup_revisions()`, so a rejected element
    // is fatal here — before the walk, and on the paths that never build a
    // matcher at all.
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &pathspecs) {
        eprintln!("fatal: {msg}");
        return Ok(ExitCode::from(128));
    }

    // `--test-bitmap` runs in `cmd_rev_list()`'s leftover loop, which is after
    // `setup_revisions()` — so every revision and the pathspec have already been
    // parsed and their diagnostics already given — and it ends the command:
    //
    // ```c
    // if (!strcmp(arg, "--test-bitmap")) {
    //         test_bitmap_walk(&revs);
    //         goto cleanup;
    // }
    // ```
    //
    // (`builtin/rev-list.c:805-808`, git 2.55.0.)
    if test_bitmap {
        return test_bitmap_walk(&repo, &seeds, &pending);
    }

    // ```c
    // if (use_bitmap_index) {
    //         if (!try_bitmap_count(&revs, filter_provided_objects))
    //                 goto cleanup;
    //         if (!try_bitmap_disk_usage(&revs, filter_provided_objects))
    //                 goto cleanup;
    //         if (!try_bitmap_traversal(&revs, filter_provided_objects))
    //                 goto cleanup;
    // }
    // ```
    //
    // (builtin/rev-list.c:923-930.) Each `try_` declines (-1) on its own terms —
    // count needs `--count` without a marked count and without `--max-count`
    // over objects, disk usage needs `--disk-usage`, the traversal needs no
    // `--max-count` and no `--left-right` (builtin/rev-list.c:537-635) — and
    // otherwise asks `prepare_bitmap_walk()`, which answers NULL under a
    // pathspec (`revs->prune`) or when no reachability bitmap loads
    // (pack-bitmap.c:2123-2133). A NULL answer is the ordinary walk below, so the
    // option changes nothing in a repository without a bitmap. What a bitmap
    // walk prints instead — `traverse_bitmap_commit_list()`'s order and
    // `count_bitmap_commit_list()`'s totals — is not ported, so that case is
    // refused rather than answered with the ordinary walk's output.
    if use_bitmap_index && pathspecs.is_empty() {
        let count_path =
            count_only && !left_right && !cherry_mark && !(max_count.is_some() && objects);
        let traversal_path = max_count.is_none() && !left_right;
        if (count_path || disk_usage || traversal_path) && has_reachability_bitmap(&repo) {
            anyhow::bail!(
                "--use-bitmap-index over a repository with a reachability bitmap is not ported: \
                 the bitmap walk's output order and counts are not reproduced"
            );
        }
    }

    // `revs->abbrev` is the minimum width every abbreviation in the run is asked
    // for, so it goes in front of the same `core.abbrev` lookup gitoxide already
    // makes. Zero (`--no-abbrev`) turns abbreviation off at the name's print site;
    // the `%h`/`%p`/`%t` it reaches as `ctx.abbrev` (builtin/rev-list.c:333) get
    // the whole id from `odb_find_abbrev_len()`'s `!len` arm (odb.c:952-955).
    if let Some(n) = abbrev_len.map(|n| if n == 0 { repo.object_hash().len_in_hex() } else { n }) {
        let mut config = repo.config_snapshot_mut();
        config.append_config(Some(format!("core.abbrev={n}")), gix::config::Source::Cli)?;
        config.commit()?;
    }

    if filter.is_some() && !objects {
        return Ok(fatal("object filtering requires --objects"));
    }

    let mut tips: Vec<ObjectId> = seeds
        .iter()
        .filter(|s| !s.uninteresting)
        .map(|s| s.id)
        .collect();
    let hidden: Vec<ObjectId> = seeds
        .iter()
        .filter(|s| s.uninteresting)
        .map(|s| s.id)
        .collect();

    // git treats "nothing to walk from" as a usage error, not a fatal one —
    // except under `--objects`, which asks for an object listing and is content
    // to produce an empty one, under `--stdin`, which was given its input, and
    // when a revision *was* named but selected nothing (`--not main --all`).
    // `(!(revs.tag_objects || revs.tree_objects || revs.blob_objects) &&
    //   !revs.pending.nr)` — the pending list is consulted before
    // `prepare_revision_walk()` drops the non-commits, so
    // `git rev-list --indexed-objects` (which names no revision at all) is not a
    // usage error.
    // `|| revs.diff`: a diff option that asked for a diff — any output format, a
    // pickaxe, `--diff-filter`, `--follow` — is refused the same way
    // (builtin/rev-list.c:926-933), since rev-list never produces one.
    if (tips.is_empty() && !objects && !read_stdin && !rev_input_given && pending.is_empty())
        || diffopt.wants_diff()
    {
        return Ok(usage_error());
    }
    // `if (!revs->show_notes_given && revs->show_notes_by_default)` turns them on
    // at the end of `setup_revisions()` (revision.c:3217-3220); then
    // `if (revs.show_notes) die(...)` (builtin/rev-list.c:905-906).
    if show_notes || (!show_notes_given && show_notes_by_default) {
        return Ok(fatal("rev-list does not support display of notes"));
    }
    // ```c
    // if (revs.count &&
    //     (revs.tag_objects || revs.tree_objects || revs.blob_objects) &&
    //     (revs.left_right || revs.cherry_mark))
    //         die(_("marked counting and '%s' cannot be used together"), "--objects");
    // ```
    //
    // (builtin/rev-list.c:907-910.) A marked count splits commits into `<`/`>`/`=`
    // columns, and objects belong to none of them.
    if count_only && objects && (left_right || cherry_mark) {
        return Ok(fatal("marked counting and '--objects' cannot be used together"));
    }
    // builtin/rev-list.c:943-946 (2.56).
    if missing_only && count_only {
        return Ok(fatal("options '--missing-only' and '--count' cannot be used together"));
    }
    if missing_only && disk_usage {
        return Ok(fatal("options '--missing-only' and '--disk-usage' cannot be used together"));
    }
    // `prepare_revision_walk()` starts with `handle_commit()` over the pending list.
    if let Err(died) = operands.prepare() {
        return Ok(died.exit());
    }
    // `show_commit()` and `show_object()` return on `arg_missing_only` before
    // any output (builtin/rev-list.c:263-266, 406-407) — the same early return
    // `REV_LIST_QUIET` takes a few lines later, with `--count` and
    // `--disk-usage` (the only work between the two) refused just above. Only
    // the omitted-object and missing-object listings after the walk remain.
    if missing_only {
        quiet = true;
    }
    dedup_in_place(&mut tips);

    // `revs->limited` (revision.c:431-436, 2438-2547, 2750, 3195-3196): an
    // UNINTERESTING pending commit, `topo_order` without generation numbers, or
    // one of the options that set it where they are parsed. `--bisect` sets it
    // in `cmd_rev_list()` (builtin/rev-list.c:916-917).
    let limited = seeds.iter().any(|s| s.uninteresting)
        || order != Order::Date
        || ancestry_path
        || cherry_mark
        || cherry_pick
        || left_only
        || right_only
        || show_children
        || simplify_merges_opt
        || simplify_by_decoration
        || bisect;

    // `--in-commit-order` lists each commit's objects as `get_revision()` hands the commit
    // out, so the walk's reads and the listing's interleave (list-objects.c:432-447); a
    // limited walk, `--reverse` and the reflog and `--no-walk` lists are drained first.
    let streams_objects =
        objects && in_commit_order && !reverse && !limited && !no_walk && !walk_reflogs && !graph;
    // What the walk's reads printed, by the commit they were read for, and in walk order;
    // and what the reads for the commits after an abort printed. See the walk below.
    let mut walk_lines: HashMap<ObjectId, Vec<String>> = HashMap::new();
    let mut abort_lines: Vec<String> = Vec::new();

    // 1. Full commit list in date order — the input every later stage refines.
    let mut commits: Vec<ObjectId> = Vec::new();
    let mut parents_of: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    // The read failure that ended the walk, if one did — raised where git's own
    // `die()` fires, which is after the commits it had already streamed. See
    // [`super::log::WalkAbort`].
    let mut abort: Option<super::log::WalkAbort> = None;
    if no_walk {
        // `prepare_revision_walk` returns before `limit_list` under `--no-walk`,
        // so the list is exactly the pending commits, deduplicated by the SEEN
        // flag `handle_commit()` sets as it reads them — first occurrence wins,
        // and an id first pended UNINTERESTING keeps that flag however it is
        // named again. `<a>...<b>` pends the merge bases ahead of both endpoints,
        // which is why `git rev-list --no-walk a...b` drops an endpoint that *is*
        // a merge base.
        let excluded = super::log::no_walk_uninteresting(&repo, &hidden, &parsed_commits);
        let mut pending: Vec<ObjectId> = Vec::new();
        for seed in &seeds {
            if !pending.contains(&seed.id) {
                pending.push(seed.id);
            }
        }
        commits = pending.into_iter().filter(|id| !excluded.contains(id)).collect();
        // `commit_list_sort_by_date()` is a *stable* mergesort (`mergesort.h`:
        // "Take from `list` on equality"), so a date tie keeps the pending order.
        if !unsorted_input {
            let dates: HashMap<ObjectId, i64> = commits
                .iter()
                .map(|id| (*id, commit_date(&repo, *id)))
                .collect();
            commits.sort_by_key(|id| std::cmp::Reverse(dates[id]));
        }
        for id in &commits {
            parents_of.insert(*id, commit_parents(&repo, *id));
        }
    } else if !tips.is_empty() {
        let mut platform = repo
            .rev_walk(tips.clone())
            .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst));
        if first_parent {
            platform = platform.first_parent_only();
        }
        // `--exclude-first-parent-only` stops `mark_parents_uninteresting()` at
        // each excluded commit's first parent, which `with_hidden` cannot express
        // — it paints every parent. So the closure is computed here and the walk
        // is left unhidden, with the marked commits dropped from its result below.
        if !hidden.is_empty() && !exclude_first_parent_only {
            platform = platform.with_hidden(hidden.clone());
        }
        // `try_to_simplify_commit()` (revision.c:1014-1054) runs on every interesting
        // commit `process_parents()` takes, in `limit_list()` and the streaming walk
        // alike: with a pathspec and `simplify_history` (no `--full-history` or
        // `--simplify-merges`), a merge TREESAME to a relevant parent keeps that parent
        // alone, so the parents after it are never read. `--show-pulls` keeps the whole
        // list for the passes below, which read `PULL_MERGE` off the first parent
        // (revision.c:1062-1067, 1094-1095).
        let prunes =
            !pathspecs.is_empty() && !full_history && !show_pulls && !simplify_merges_opt && !remove_empty && !walk_reflogs;
        if prunes {
            let repo = repo.clone();
            let mut specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
            let treesame: gix::traverse::commit::simple::TreeSame = Box::new(move |commit, parent| {
                use super::simplify::TreeDiff;
                let mut diff = PathDiff { repo: &repo, specs: &mut specs, decorations: None, pathspec: true };
                !diff.differs(commit.to_owned(), Some(parent.to_owned())).unwrap_or(true)
            });
            platform = platform.with_treesame(Some(treesame));
        }
        let mut walk = platform.all()?;
        loop {
            // `get_revision()` reads a commit's parents as it hands the commit out
            // (revision.c:1189-1194), and under `--in-commit-order` the commit's objects
            // are listed before the next one is asked for (list-objects.c:432-447). The
            // walk here runs ahead of that listing, so what its reads print is held
            // with the commit they were read for, and printed when the listing gets
            // there; a listing that dies first never prints it, as git never read it.
            //
            // A read that dies (a replacement cycle, replace-object.c:82) is held the
            // same way: the streaming walk dies after the commits ahead of it were
            // shown (revision.c:4466-4471), while a limited one dies inside
            // `prepare_revision_walk()`'s `limit_list()` before anything is shown.
            let mut next = || gix::odb::store::defer_die(|| walk.next());
            let ((info, lines), gentle) = gix::traverse::commit::simple::collect_gentle_parse_failures(|| {
                match streams_objects {
                    true => gix::odb::store::capture_errors(next),
                    false => (next(), Vec::new()),
                }
            });
            // `limit_list()` parses an uninteresting commit's parents gently and goes on
            // (revision.c:1155-1159); what those parses printed comes out here, before
            // the walk hands out anything.
            super::log::report_gentle_parse_failures(&repo, &gentle);
            let info = match info {
                Ok(info) => info,
                Err(fatal) if limited => {
                    print_lines(lines);
                    gix::odb::store::die(&fatal)
                }
                Err(fatal) => {
                    let child = commits.last().copied().unwrap_or_else(|| ObjectId::null(repo.object_hash()));
                    abort_lines.extend(lines);
                    abort = Some(super::log::WalkAbort::died(child, fatal));
                    break;
                }
            };
            let Some(info) = info else { break };
            let info = match info {
                Ok(info) => {
                    if !lines.is_empty() {
                        walk_lines.insert(info.id, lines);
                    }
                    info
                }
                // `process_parents()` (revision.c:1189-1194) parses every parent of
                // the commit it just popped, so a parent the odb cannot produce ends
                // the walk one commit *earlier* than this iterator notices it — the
                // iterator queues parent ids unread and only trips when one is
                // popped. `locate` puts the abort back where git has it.
                Err(err) => match super::log::WalkAbort::locate(
                    &repo,
                    &commits,
                    &parents_of,
                    super::log::WalkAbort::failed_on(&err),
                ) {
                    Some((at, found)) => {
                        // The commits from `at` on are never handed out, so what was read
                        // for them is printed where the walk dies.
                        for id in commits.drain(at..) {
                            abort_lines.extend(walk_lines.remove(&id).unwrap_or_default());
                            parents_of.remove(&id);
                        }
                        abort_lines.extend(lines);
                        abort = Some(found);
                        break;
                    }
                    None => {
                        print_lines(lines);
                        return Err(err.into());
                    }
                },
            };
            parents_of.insert(info.id, info.parent_ids.to_vec());
            commits.push(info.id);
        }
    }

    // A limited walk reads every commit inside `prepare_revision_walk()`'s
    // `limit_list()` (revision.c:4033-4036), so a parent it cannot read fails the
    // setup before anything is listed: `process_parents()` returns -1 and
    // `cmd_rev_list()` dies with `revision walk setup failed`, unless a pathspec
    // put `try_to_simplify_commit()`'s `cannot simplify commit` die ahead of it
    // (revision.c:1034-1037, 1182).
    if limited && !no_walk && !walk_reflogs {
        if let Some(abort) = abort.take() {
            print_lines(std::mem::take(&mut abort_lines));
            return Ok(match pathspecs.is_empty() {
                true => abort.die_setup(),
                false => abort.die_simplify(),
            });
        }
    }

    // The order the walk handed the commits out in, for printing what it read for each.
    let walk_order: Vec<ObjectId> = match streams_objects {
        true => commits.clone(),
        false => Vec::new(),
    };
    let mut walk_pos = 0;

    if exclude_first_parent_only && !hidden.is_empty() {
        let excluded = super::log::ancestor_closure_opt(&repo, &hidden, true)?;
        commits.retain(|id| !excluded.contains(id));
    }

    // What `limit_list()` painted UNINTERESTING under `-g`: the ancestry of a
    // commit pended before `-g` was read.
    let mut reflog_uninteresting: HashSet<ObjectId> = HashSet::new();
    // Under `-g`, `comparison_date()` of each entry in `commits` (revision.c:4211-4217).
    let mut reflog_dates: Option<Vec<i64>> = None;
    // The reflog walk replaces the list wholesale: each entry is one "commit" in
    // the order `git log -g` reports them, and every filter below then applies to
    // that list exactly as it would to an ancestry walk.
    if walk_reflogs {
        // `rev-list` passes no `revs->def` (builtin/rev-list.c), so nothing
        // stands in for an empty reflog list: `--tags` over tags that keep no
        // reflog, `--stdin` with no input, or `main -g` (pended before `-g`, so
        // no reflog of it is walked) all walk nothing. A command line naming
        // nothing at all is the usage error raised above.
        let nodes = if reflog_names.is_empty() {
            Vec::new()
        } else {
            super::log::reflog_walk(&repo, &reflog_names)?
        };
        commits = nodes.iter().map(|n| n.id).collect();
        let mut dates: Vec<i64> =
            nodes.iter().map(|n| n.reflog.as_ref().map_or(0, |r| r.seconds())).collect();
        // `get_revision_1()` takes each commit from `next_reflog_entry()` and only
        // runs `try_to_simplify_commit()` on it (revision.c:4385-4420), never
        // following a parent: every entry is walked. The reachability passes below
        // that re-derive "what the simplified parents still reach" start from
        // `tips`, so every entry is one — a merge's side parent outside the reflog
        // must not cut the walk short.
        tips = commits.clone();
        dedup_in_place(&mut tips);
        // A commit pended UNINTERESTING *before* `-g` was read is not refused;
        // it makes the walk limited (revision.c:431-435), `limit_list()` paints
        // everything it reaches, and `get_commit_action()` ignores those as the
        // reflog entries come out.
        if !hidden.is_empty() {
            reflog_uninteresting = super::log::ancestor_closure(&repo, &hidden)?;
            (commits, dates) = commits
                .iter()
                .copied()
                .zip(dates)
                .filter(|(id, _)| !reflog_uninteresting.contains(id))
                .unzip();
        }
        reflog_dates = Some(dates);
        parents_of = nodes.iter().map(|n| (n.id, n.parents.clone())).collect();
        abort = None;
    }
    // `revs->max_age`: under `-g` the reflog arm of `get_revision_1()` drops each
    // entry whose own date fails the test (revision.c:4472-4476); `--no-walk`
    // pops the pending list the same way; any other walk is cut as
    // [`crate::revopt::Ages::cut_max_age`] describes.
    if ages.max_age.is_some() {
        if let Some(dates) = reflog_dates.as_mut() {
            (commits, *dates) = commits
                .iter()
                .copied()
                .zip(dates.iter().copied())
                .filter(|(_, date)| !ages.below_max_age(*date))
                .unzip();
        } else if no_walk && !limited {
            commits.retain(|id| !ages.below_max_age(commit_date(&repo, *id)));
        } else {
            let dates: HashMap<ObjectId, i64> =
                parents_of.keys().chain(commits.iter()).map(|id| (*id, commit_date(&repo, *id))).collect();
            commits = ages.cut_max_age(
                &commits,
                &tips,
                limited,
                |id| {
                    let parents = parents_of.get(id).map_or(&[][..], Vec::as_slice);
                    match first_parent {
                        true => parents[..parents.len().min(1)].to_vec(),
                        false => parents.to_vec(),
                    }
                },
                |id| dates.get(id).copied().unwrap_or(0),
            );
        }
    }
    // Every commit `process_parents()` handles from here on sets `CHILD_VISITED` on
    // the parents it goes on to (revision.c:1150-1153, 1205) — whatever
    // `get_commit_action()` later decides about the commit itself. `--until`,
    // `--left-only`, `--ancestry-path` and the rest drop commits at that later
    // point, so the list as it stands here is what was processed.
    let mut maximal_processed: Vec<ObjectId> = match maximal_only {
        true => commits.clone(),
        false => Vec::new(),
    };
    // `--until` and `--since-as-filter`: `get_commit_action()`'s two tests
    // (revision.c:4252-4257), against the same `comparison_date()`.
    if ages.min_age.is_some() || ages.max_age_as_filter.is_some() {
        match reflog_dates.as_ref() {
            Some(dates) => {
                commits = commits
                    .iter()
                    .zip(dates)
                    .filter(|(_, date)| !ages.ignores(**date))
                    .map(|(id, _)| *id)
                    .collect();
            }
            None => commits.retain(|id| !ages.ignores(commit_date(&repo, *id))),
        }
    }

    // `SYMMETRIC_LEFT` reaches every ancestor of the left tip: `process_parents`
    // ORs it onto each parent it walks through, so membership is reachability.
    let left_tips: Vec<ObjectId> = seeds
        .iter()
        .filter(|s| s.symmetric_left && !s.uninteresting)
        .map(|s| s.id)
        .collect();
    let left = reachable_from(&left_tips, &parents_of);

    // `mark_uninteresting` over the promisor packs (revision.c:4001-4003) runs
    // before the walk, so a commit a promisor pack holds never enters the list at
    // all — and neither does anything reachable only through it.
    if exclude_promisor {
        let promisor = promisor_pack_objects(&repo);
        commits.retain(|id| !promisor.contains(id));
    }

    // `cherry_pick_list()` (revision.c): with commits on both sides of a symmetric difference,
    // the two sides are compared by *patch id* and every commit whose change appears on the other
    // side is marked `PATCHSAME`. git computes the ids for the smaller side and looks the larger
    // side up in that table — the same work `git cherry` does, through the same
    // `commit_patch_id()`.
    let patch_same: HashSet<ObjectId> = if (cherry_mark || cherry_pick) && !no_walk {
        // `ids.diffopts.pathspec = revs->diffopt.pathspec;` (revision.c:1242): the
        // ids are of the change *within the limited view*, so this runs ahead of
        // the pathspec filter below with the same specs in hand.
        let specs = match pathspecs.is_empty() {
            true => None,
            false => Some(super::log::PathspecMatcher::new(&repo, &pathspecs)?),
        };
        cherry_pick_list(&repo, &commits, &left, specs.as_ref())?
    } else {
        HashSet::new()
    };
    // `if (revs->cherry_pick && (commit->object.flags & PATCHSAME)) continue;`: `--cherry-pick`
    // without `--cherry-mark` drops the equivalent commits instead of marking them.
    // These three filters are `limit_list()`'s (revision.c:1497-1503), which
    // `prepare_revision_walk()` never reaches while `revs->no_walk` survived.
    if cherry_pick && !cherry_mark && !no_walk {
        commits.retain(|id| !patch_same.contains(id));
    }
    // `--left-only` / `--right-only` keep one side of the difference.
    if left_only && !no_walk {
        commits.retain(|id| left.contains(id));
    }
    if right_only && !no_walk {
        commits.retain(|id| !left.contains(id));
    }

    // `--ancestry-path`: keep only the commits that descend from an excluded tip.
    if ancestry_path && !no_walk {
        // `collect_bottom_commits()` runs only for the argument-less spelling
        // (`ancestry_path_implicit_bottoms`, revision.c:1448-1453), so a
        // `--ancestry-path=<commit>` needs no range to have excluded anything.
        let bottoms: Vec<ObjectId> = match ancestry_bottoms.is_empty() {
            false => ancestry_bottoms.clone(),
            true => seeds.iter().filter(|s| s.bottom).map(|s| s.id).collect(),
        };
        if bottoms.is_empty() {
            return Ok(fatal(
                "--ancestry-path given but there are no bottom commits",
            ));
        }
        let kept: HashSet<ObjectId> =
            limit_to_ancestry(&bottoms, &commits, &parents_of).into_iter().collect();
        // `get_reference(revs, optarg, &oid, ANCESTRY_PATH)` (revision.c:2422)
        // flags the named commit, and `process_parents()` passes that flag down
        // (`pass_flags = commit->object.flags & (SYMMETRIC_LEFT | ANCESTRY_PATH)`,
        // revision.c:1179), so the bottom's own ancestry is flagged too — and
        // `limit_to_ancestry()` exempts anything carrying it (revision.c:1391).
        // The argument-less spelling never sets the flag, so its bottoms have no
        // such exemption.
        let flagged = match ancestry_bottoms.is_empty() {
            true => HashSet::new(),
            false => super::log::ancestor_closure_opt(&repo, &ancestry_bottoms, false)?,
        };
        commits.retain(|id| kept.contains(id) || flagged.contains(id));
    }

    // The path limit is applied where `try_to_simplify_commit` runs — inside the
    // walk, before the ordering and the output-time filters — because collapsing
    // a TREESAME merge onto one parent changes both the topological sort and the
    // `--children` map that follow.
    let mut treesame: HashSet<ObjectId> = HashSet::new();
    // `rewrite_parents()`'s answer for every shown commit, when `--simplify-merges`
    // produced it. The pass belongs to the *display*, so it is applied where git
    // applies it — in `simplify_commit()`, after `get_commit_action()` has read the
    // parent list `simplify_one()` left behind.
    let mut simplified_display: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    // `revs->prune`: a pathspec, or `--simplify-by-decoration`, which sets it with
    // no pathspec at all (revision.c:2452).
    //
    // Under `--no-walk` nothing is pruned here: `prepare_revision_walk()` returns
    // before `limit_list()` (`if (revs->no_walk) return 0;`). The named commits
    // are simplified one at a time instead, by the `no_walk_mode` pass below.
    let prune = (!pathspecs.is_empty() || simplify_by_decoration) && !no_walk;
    // `get_name_decoration()`, which `rev_compare_tree()` consults under
    // `--simplify-by-decoration` (revision.c:789-805). It loads every ref with no
    // filter (log-tree.c:94-98), so a commit named only by `refs/bisect/*`,
    // `refs/notes/*` or a ref outside `git log`'s namespaces counts too.
    let simplify_decorations = match simplify_by_decoration {
        true => Some(super::log::build_decorations(
            &repo,
            &super::log::DecorationFilter::unfiltered(),
        )?),
        false => None,
    };
    // Under `-g` the entries are simplified one at a time as they stream out —
    // see the reflog pass below.
    if prune && !walk_reflogs {
        let mut specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
        // `--remove-empty` runs ahead of the TREESAME classification below because
        // what it does is cut a parent's ancestry off the walk: the commits it
        // removes are ones `limit_list()` never reached, so they are never
        // classified and never counted anywhere downstream.
        if remove_empty {
            let roots = empty_tree_roots(
                &repo,
                &commits,
                &parents_of,
                first_parent,
                dense,
                !full_history,
                &mut specs,
            )?;
            if !roots.is_empty() {
                for root in &roots {
                    parents_of.insert(*root, Vec::new());
                }
                let reachable = reachable_from(&tips, &parents_of);
                commits.retain(|id| reachable.contains(id));
            }
        }
        if full_history {
            // `--full-history` clears `revs->simplify_history`, so
            // `try_to_simplify_commit()` compares every parent, records a
            // per-parent TREESAME decoration and leaves `commit->parents` alone.
            // No side of a merge is walked past, which is why nothing is dropped
            // for unreachability here. The shared port of the three revision.c
            // passes is [`super::simplify`]; `log`, `shortlog` and `whatchanged`
            // read the same one, which is the point of it being shared.
            //
            // Relevance is `relevant_commit()` — `!(flags & UNINTERESTING)` — and
            // an excluded commit never reaches this list, so the walked set is
            // exactly the relevant one.
            let walked: HashSet<ObjectId> = commits.iter().copied().collect();
            let mode = super::simplify::Mode {
                dense,
                simplify_history: false,
                first_parent,
            };
            let mut diff = PathDiff {
                repo: &repo,
                specs: &mut specs,
                decorations: simplify_decorations.as_ref(),
                pathspec: !pathspecs.is_empty(),
            };
            let mut info: HashMap<ObjectId, super::simplify::Classified> =
                HashMap::with_capacity(commits.len());
            for id in &commits {
                let parents = parents_of.get(id).map(Vec::as_slice).unwrap_or(&[]);
                info.insert(
                    *id,
                    super::simplify::classify(*id, parents, &walked, mode, &mut diff)?,
                );
            }
            if simplify_merges_opt {
                // `simplify_merges()` prunes `revs->commits` to the commits that
                // simplify to themselves, and it runs inside `limit_list()` — so
                // the survivors are what `set_children()` and every later stage
                // see. `get_commit_action()` then applies its own TREESAME filter
                // on top, with `want_ancestry()` true because `--simplify-merges`
                // sets `revs->rewrite_parents`.
                let sm =
                    super::simplify::merge_simplify(&repo, &commits, &info, first_parent)?;
                let ancestry = super::simplify::Ancestry {
                    walked: &walked,
                    treesame: &sm.treesame,
                    parents: &sm.parents,
                    first_parent,
                };
                let kept: HashSet<ObjectId> = commits
                    .iter()
                    .copied()
                    .filter(|id| {
                        sm.kept(id)
                            && super::simplify::shows(
                                sm.treesame.get(id).copied().unwrap_or(false),
                                sm.parents.get(id).map(Vec::as_slice).unwrap_or(&[]),
                                &walked,
                                true,
                                dense,
                                true,
                            )
                    })
                    .collect();
                for id in &kept {
                    let parents = sm.parents.get(id).cloned().unwrap_or_default();
                    // `simplify_commit()` reaches `rewrite_parents()` only under
                    // `revs->prune && revs->dense`; `--sparse` prints the list
                    // `simplify_one()` produced.
                    let display =
                        if dense { ancestry.rewrite(&parents) } else { parents.clone() };
                    simplified_display.insert(*id, display);
                }
                // `simplify_one()` rewrote `commit->parents` in place, so the
                // parent-count filters and the `--children` map below read the
                // simplified list rather than the recorded one.
                let rewritten: Vec<(ObjectId, Vec<ObjectId>)> = sm.parents.into_iter().collect();
                parents_of.extend(rewritten);
                commits.retain(|id| kept.contains(id));
            } else {
                // `want_ancestry()` is `revs->rewrite_parents || revs->children.name`:
                // `--parents` sets the first, `--children` the second. With it,
                // `get_commit_action()` keeps a TREESAME merge between two or more
                // relevant commits, because that merge ties the topology together.
                let want_ancestry = show_parents || show_children;
                for id in &commits {
                    let Some(classified) = info.get(id) else { continue };
                    // `if (revs->show_pulls && (commit->object.flags & PULL_MERGE))
                    // return commit_show;`. PULL_MERGE is set where the *first*
                    // parent's comparison came out different — the merge that
                    // brought a change in rather than diverted around it.
                    if show_pulls && classified.treesame_with.first() == Some(&false) {
                        continue;
                    }
                    if !super::simplify::shows(
                        classified.treesame,
                        &classified.parents,
                        &walked,
                        true,
                        dense,
                        want_ancestry,
                    ) {
                        treesame.insert(*id);
                    }
                }
            }
        } else {
            let mut simplified: Vec<(ObjectId, Vec<ObjectId>)> = Vec::new();
            for id in &commits {
                let parents = parents_of.get(id).map(Vec::as_slice).unwrap_or(&[]);
                // `if (!revs->dense && !commit->parents->next) return;`
                // (revision.c:996): under `--sparse` a non-merge is never compared at
                // all, so it is never TREESAME, is always shown, and keeps its parent.
                // A root has no `parents->next` either but is compared earlier, at
                // revision.c:979-997.
                if !dense && parents.len() == 1 {
                    continue;
                }
                let same = treesame_parent(
                    &repo,
                    *id,
                    parents,
                    first_parent,
                    &mut specs,
                    &parents_of,
                    show_pulls,
                )?;
                match same {
                    None => {}
                    Some(parent) => {
                        // The `revs->prune && revs->dense` display gate
                        // (revision.c:4221) is what drops a TREESAME commit. Under
                        // `--sparse` it does not fire, so the commit stays even though
                        // git has marked it — what `--sparse` leaves in place is only
                        // the in-place parent prune below.
                        if dense {
                            treesame.insert(*id);
                        }
                        if let Some(parent) = parent {
                            if parents.len() > 1 {
                                simplified.push((*id, vec![parent]));
                            }
                        }
                    }
                }
            }
            parents_of.extend(simplified);
            // `process_parents` simplifies a commit *before* queueing its parents, so
            // the side of a collapsed merge is never walked at all. Re-deriving what
            // the simplified links still reach drops those commits here too, which is
            // what keeps them out of the `--children` map.
            let reachable = reachable_from(&tips, &parents_of);
            commits.retain(|id| reachable.contains(id));
        }
    }

    // `--maximal-only`. `get_commit_action()` ignores a commit carrying
    // `CHILD_VISITED` (revision.c:4180), which `process_parents()` sets on each
    // parent of a commit it processes — after `try_to_simplify_commit()` has
    // pruned that commit's parent list, and only the first parent under
    // `--first-parent` (revision.c:1150-1205). Under `--no-walk` it returns before
    // that loop, so nothing is marked.
    //
    // `prepare_maximal_independent()` (builtin/rev-list.c:636-685) short-cuts the
    // plain case: with no exclusion and none of its listed modifiers, the pending
    // commits are replaced by `reduce_heads()` of them and the walk is turned off.
    // Under `--no-walk` that is the only way a tip reachable from another drops out.
    let fast_maximal = maximal_only
        && !seeds.iter().any(|s| s.uninteresting)
            && order == Order::Date
            && !first_parent
            && !reverse
            && max_count.is_none()
            && skip_count == 0
            && ages.min_age.is_none()
            && ages.max_age.is_none()
            && min_parents <= 0
            && max_parents.is_none()
            && pathspecs.is_empty()
            && !count_only
            && !left_right
            && !objects
            && filter.is_none()
            && !walk_reflogs
            && author_pats.is_empty()
            && committer_pats.is_empty()
            && grep_pats.is_empty()
            && !verbose_header
            && !show_parents
            && !edge_hint
            && !unpacked
            // `revs->limited` without an exclusion.
            && !ancestry_path
            && !cherry_mark
            && !cherry_pick
            && !left_only
            && !right_only
            && !show_children
            && !simplify_merges_opt
            && !simplify_by_decoration
            && !bisect;
    let maximal = if !maximal_only {
        None
    } else if fast_maximal {
        // The pending commits, in the date order `prepare_revision_walk()` sorted
        // them into (a stable sort) — which is also the order the walk pops the
        // tips in, so keeping them in `commits` keeps git's order.
        let mut heads: Vec<ObjectId> = Vec::new();
        for seed in seeds.iter().filter(|s| !s.uninteresting) {
            if !heads.contains(&seed.id) {
                heads.push(seed.id);
            }
        }
        if !unsorted_input {
            heads.sort_by_key(|id| std::cmp::Reverse(commit_date(&repo, *id)));
        }
        match super::merge_base::reduce_heads(&repo, &heads)? {
            Ok(heads) => Some(heads),
            Err(id) => return Err(anyhow!("could not read commit {id}")),
        }
    } else if no_walk {
        None
    } else {
        if prune {
            // A commit the simplified parents no longer reach was never processed.
            let reachable = reachable_from(&tips, &parents_of);
            maximal_processed.retain(|id| reachable.contains(id));
        }
        let passes = maximal_passes(
            &maximal_processed,
            |id| parents_of.get(id).cloned().unwrap_or_default(),
            first_parent,
            limited,
        );
        Some(commits.iter().copied().filter(|id| passes.contains(id)).collect::<Vec<_>>())
    };
    if let Some(keep) = maximal {
        let keep: HashSet<ObjectId> = keep.into_iter().collect();
        commits.retain(|id| keep.contains(id));
    }

    // 2. Reorder, 3. filter by parent count, 4. limit, 5. reverse — in that
    // order, because git sorts the whole list, then drops commits at output
    // time, and only counts what it actually emits against `--max-count`.
    // `prepare_revision_walk()` returns as soon as `revs->no_walk` survived
    // (revision.c:4009), which is *before* both `sort_in_topological_order()` and
    // `init_topo_walk()` — so `--topo-order` and `--date-order` are silently inert
    // under `--no-walk`, and the pending order (or its date sort) stands.
    if order != Order::Date && !no_walk {
        // `--topo-order`/`--date-order` make `prepare_revision_walk()` run
        // `limit_list()` and `sort_in_topological_order()` before it returns
        // (revision.c:4033-4039), so the failure is a setup failure and
        // `cmd_rev_list()` prints nothing at all.
        if let Some(abort) = abort {
            return Ok(abort.die_setup());
        }
        // `record_author_date()` (commit.c:866-891) reads the `author` header of
        // every listed commit up front; one without a parsable date keeps the
        // slab's zero and so sorts as the epoch rather than being dropped.
        let dates: Option<HashMap<ObjectId, i64>> = match order {
            Order::DateTopo => Some(commits.iter().map(|id| (*id, commit_date(&repo, *id))).collect()),
            Order::AuthorDateTopo => {
                Some(commits.iter().map(|id| (*id, author_date(&repo, *id))).collect())
            }
            Order::Date | Order::Topo => None,
        };
        // `--first-parent` narrows the sort's edges only when a commit-graph with
        // generation numbers is present: `prepare_revision_walk()` then picks
        // `init_topo_walk()`, which breaks after each commit's first parent, over
        // `sort_in_topological_order()`, which has no `rev_info` and counts every
        // parent (revision.c, commit.c).
        let first_parent = first_parent && repo.commit_graph().is_ok();
        let fp_parents: HashMap<ObjectId, Vec<ObjectId>> = match first_parent {
            true => parents_of
                .iter()
                .map(|(id, ps)| (*id, ps.iter().take(1).copied().collect()))
                .collect(),
            false => HashMap::new(),
        };
        let edges = if first_parent { &fp_parents } else { &parents_of };
        commits = topo_sort(&commits, edges, dates.as_ref());
    }

    // `set_children` runs over the limited list at the end of
    // `prepare_revision_walk()` (revision.c:4026-4027), before `find_bisection()`
    // reorders it and before any output-time filter,
    // and prepends each child, so a commit's children come out newest first.
    let mut children_of: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    if show_children {
        for id in &commits {
            for parent in parents_of.get(id).into_iter().flatten() {
                children_of.entry(*parent).or_default().insert(0, *id);
            }
        }
    }

    // `--bisect` replaces the whole list with the one commit `find_bisection`
    // picks, before any output-time filter runs. Under `--bisect-all` the list
    // survives whole, reordered by the search and carrying the distance each
    // commit was weighed at, which is decorated onto its line below.
    let mut bisect_dist: HashMap<ObjectId, i64> = HashMap::new();
    // The six `bisect_*` assignments, rendered once the search is done and
    // written in place of (or, under `--bisect-all`, after) the listing.
    let mut bisect_vars_text: Option<String> = None;
    // `mark_edges_uninteresting()` (list-objects.c:283-335) runs in
    // `cmd_rev_list()` (builtin/rev-list.c:938) against `revs->commits` — the list
    // `prepare_revision_walk()` left behind, after `limit_list()` and
    // `sort_in_topological_order()`. Everything below this point is
    // `get_revision()`'s work, applied per commit as the traversal streams them:
    // `--min-parents`/`--merges`, `--grep`, `--skip` and `--max-count` never
    // reach the edge list, so the snapshot is taken here: the parents of the listed
    // commits, which are all the pass looks at. Under `-g` the list is empty.
    let edge_source: Vec<ObjectId> = match (edge_hint || objects) && !walk_reflogs {
        true => commits.iter().filter_map(|id| parents_of.get(id)).flatten().copied().collect(),
        false => Vec::new(),
    };
    // Under `-g` the reflog entries never reach `revs->pending` (revision.c:305-316,
    // "do not add the commit itself"), so `find_bisection()` searches an empty
    // `revs->commits` while `get_revision_1()` still streams the reflog
    // (revision.c:4364-4387): the listing is the plain walk, no `dist=` is
    // weighed, and `show_bisect_vars()` bails out on the empty list with exit 1
    // (builtin/rev-list.c:441-442).
    if bisect && walk_reflogs && bisect_vars {
        return Ok(ExitCode::from(1));
    }
    if bisect && !walk_reflogs {
        let found = find_bisection(&commits, &parents_of, first_parent, bisect_all, &treesame);
        commits = found.commits.iter().map(|(id, _)| *id).collect();
        if bisect_all {
            bisect_dist = found.commits.iter().copied().collect();
        }
        if bisect_vars {
            // `show_bisect_vars()` bails out on an empty range before it prints
            // anything — `git rev-list --bisect-vars main ^main` writes nothing and
            // exits 1, which is the one exit-1 rev-list has that is not an error.
            // `--bisect-all` does not exempt it: stock answers the same way for
            // `--bisect-all --bisect-vars` over an empty range.
            if commits.is_empty() {
                return Ok(ExitCode::from(1));
            }
            let (reaches, all) = (found.reaches, found.all);
            let cnt = std::cmp::max(all - reaches, reaches);
            let rev = commits.first().map(ToString::to_string).unwrap_or_default();
            bisect_vars_text = Some(format!(
                "bisect_rev='{rev}'\nbisect_nr={}\nbisect_good={}\nbisect_bad={}\nbisect_all={all}\nbisect_steps={}\n",
                cnt - 1,
                all - reaches - 1,
                reaches - 1,
                estimate_bisect_steps(all),
            ));
        }
    }
    // `revs.show_decorations = 1` under `--bisect-all`: the listing carries the
    // ordinary short ref decorations, with the search's `dist=<n>` last.
    //
    // `cmd_rev_list()` loads them with a *NULL* filter, not `git log`'s
    // `set_default_decoration_filter()` one — so a ref outside the decorated
    // namespaces (`refs/top`) shows here even though `git log --decorate` hides
    // it, and `log.excludeDecoration` excludes nothing.
    let bisect_decorations = if bisect_all {
        let filter = super::log::DecorationFilter::unfiltered();
        Some(super::log::build_decorations(&repo, &filter)?)
    } else {
        None
    };

    // `simplify_commit` drops the TREESAME commits, then `commit_ignore` applies
    // the parent-count bounds and `commit_match` the header predicates.
    // `if (revs->unpacked && has_object_pack(revs->repo, &commit->object.oid))
    // continue;` (revision.c:4182), inside `get_revision_1()` — so it filters the
    // rendered stream, not the walk, exactly like `--no-merges` beside it.
    // `--unpacked`'s pack lookup, read once: `has_object_pack()` answers for
    // commits in `get_commit_action()` and for every other object in
    // `show_object()` (list-objects.c:44-46).
    let packed_objects: HashSet<ObjectId> = match unpacked {
        true => pack_objects(&repo, None),
        false => HashSet::new(),
    };
    if unpacked {
        commits.retain(|id| !packed_objects.contains(id));
    }
    // ```c
    // if (revs->no_kept_objects) {
    //         if (has_object_kept_pack(revs->repo, &commit->object.oid,
    //                                  revs->keep_pack_cache_flags))
    //                 return commit_ignore;
    // }
    // ```
    //
    // (revision.c:4183-4187.) Commits only: `show_object()` does not ask.
    if no_kept_on_disk {
        let kept = kept_pack_objects(&repo);
        commits.retain(|id| !kept.contains(id));
    }
    let parent_count_ok =
        |n: usize| n as i64 >= min_parents && max_parents.is_none_or(|max| n <= max);
    if !walk_reflogs {
        commits.retain(|id| !treesame.contains(id));
        commits.retain(|id| parent_count_ok(parents_of.get(id).map_or(0, Vec::len)));
    }

    // `--grep`/`--author`/`--committer`: git's `commit_match`, applied as each
    // commit is about to be shown rather than during the walk.
    // `get_log_output_encoding()`: `--encoding`, else `i18n.logOutputEncoding`, else
    // `i18n.commitEncoding`, else UTF-8 — for the grep filter and the pretty printer.
    let output_encoding = crate::revfilter::log_output_encoding(&repo, log_encoding.as_deref());
    let cfilter = CommitFilter {
        // `rev-list` loads no mailmap, so its header greps see the recorded identities.
        mailmap: None,
        author_res: compile_patterns(
            &author_pats,
            dialect,
            ignore_case,
            crate::revfilter::Origin::Header,
        )?,
        committer_res: compile_patterns(
            &committer_pats,
            dialect,
            ignore_case,
            crate::revfilter::Origin::Header,
        )?,
        grep_res: compile_patterns(
            &grep_pats,
            dialect,
            ignore_case,
            crate::revfilter::Origin::CommandLine,
        )?,
        reflog_res: Vec::new(),
        all_match,
        invert_grep,
        output_encoding: output_encoding.clone(),
    };
    if !cfilter.is_empty() && !walk_reflogs {
        let mut kept = Vec::with_capacity(commits.len());
        for id in &commits {
            let object = repo.find_object(*id)?;
            if cfilter.matches(&object.into_commit())? {
                kept.push(*id);
            }
        }
        commits = kept;
    }

    // `--no-walk` with a pathspec: since 2.56 `get_revision_1()`'s
    // `REV_WALK_NO_WALK` arm runs `try_to_simplify_commit()` on each named commit
    // as the reflog arm does (revision.c:4478-4482), so `get_commit_action()`
    // drops the TREESAME ones and `simplify_commit()` rewrites the parents of the
    // rest when ancestry is wanted (revision.c:4359-4385). The arm is only taken
    // when nothing made the walk limited or topological (`get_walk_mode()`,
    // revision.c:4423-4434; `--bisect` sets `revs->limited` too,
    // builtin/rev-list.c:916-917). The pass is the one `-g` uses, below.
    let no_walk_mode = no_walk
        && !walk_reflogs
        && order == Order::Date
        && !(ancestry_path
            || simplify_merges_opt
            || simplify_by_decoration
            || left_only
            || right_only
            || cherry_mark
            || cherry_pick
            || show_children
            || bisect);
    if no_walk_mode && !pathspecs.is_empty() {
        let mode = super::simplify::Mode {
            dense,
            simplify_history: !full_history,
            first_parent,
        };
        let nothing: HashSet<ObjectId> = HashSet::new();
        let mut sim = super::simplify::ReflogWalk::new(&repo, mode, false, &nothing, &nothing);
        let mut specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
        let mut diff =
            PathDiff { repo: &repo, specs: &mut specs, decorations: None, pathspec: true };
        let mut kept = Vec::with_capacity(commits.len());
        for id in std::mem::take(&mut commits) {
            sim.pop(id, &mut diff)?;
            if dense {
                if !sim.shows(id, show_parents) {
                    continue;
                }
                if show_parents {
                    sim.rewrite(id, &mut diff)?;
                }
            }
            parents_of.insert(id, sim.parents(id).to_vec());
            kept.push(id);
        }
        commits = kept;
    }

    // `-g`: each entry's parent list, as `show_commit()` will print it. A reflog
    // can name one commit several times, and what the walk did to it the first
    // time is still on the object the next — so the list belongs to the entry,
    // not to the commit id, and the filters that read it run entry by entry, in
    // `get_revision_1()`'s order: `try_to_simplify_commit()`, then
    // `get_commit_action()`'s parent counts, `commit_match()` and TREESAME test,
    // then `rewrite_parents()`, then `get_revision()`'s `--skip` and
    // `--max-count`. `finish_commit()` frees a printed commit's parents
    // (builtin/rev-list.c:228-234), so the next entry for it has none.
    let mut entry_parents: Option<Vec<Vec<ObjectId>>> = None;
    if walk_reflogs {
        let mode = super::simplify::Mode {
            dense,
            simplify_history: !full_history,
            first_parent,
        };
        // `revs->limited`: an UNINTERESTING commit pended before `-g`
        // (revision.c:431-435), or `--bisect` (builtin/rev-list.c:916-917).
        let limited = !hidden.is_empty() || bisect;
        let bottoms: HashSet<ObjectId> =
            seeds.iter().filter(|s| s.uninteresting && s.bottom).map(|s| s.id).collect();
        let mut sim = super::simplify::ReflogWalk::new(
            &repo,
            mode,
            limited,
            &reflog_uninteresting,
            &bottoms,
        );
        let mut specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
        let mut diff = PathDiff {
            repo: &repo,
            specs: &mut specs,
            decorations: simplify_decorations.as_ref(),
            pathspec: !pathspecs.is_empty(),
        };
        let want_ancestry = show_parents || show_children;
        let mut skip = skip_count;
        let mut kept: Vec<ObjectId> = Vec::new();
        let mut kept_parents: Vec<Vec<ObjectId>> = Vec::new();
        for id in std::mem::take(&mut commits) {
            if !counts.max_count_oldest && max_count.is_some_and(|max| kept.len() >= max) {
                break;
            }
            if prune {
                sim.pop(id, &mut diff)?;
            }
            if !parent_count_ok(sim.parents(id).len()) {
                continue;
            }
            if !cfilter.is_empty() && !cfilter.matches(&repo.find_object(id)?.into_commit())? {
                continue;
            }
            if prune && dense {
                if !sim.shows(id, want_ancestry) {
                    continue;
                }
                if want_ancestry {
                    sim.rewrite(id, &mut diff)?;
                }
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            kept.push(id);
            kept_parents.push(sim.parents(id).to_vec());
            // `--max-count-oldest` prints only once the walk is over, so nothing
            // is freed while it runs; its repeats are blanked below instead.
            if !counts.max_count_oldest {
                sim.free_parents(id);
            }
        }
        if counts.max_count_oldest {
            if let Some(max) = max_count {
                let drop = kept.len().saturating_sub(max);
                kept.drain(..drop);
                kept_parents.drain(..drop);
            }
            let mut printed: HashSet<ObjectId> = HashSet::new();
            for (id, parents) in kept.iter().zip(kept_parents.iter_mut()) {
                if !printed.insert(*id) {
                    parents.clear();
                }
            }
        }
        commits = kept;
        entry_parents = Some(kept_parents);
    }

    // `simplify_commit` rewrites the parent list of every shown commit when
    // `--parents` asked for ancestry, so a parent the path limit simplified away
    // is reported as the nearest ancestor that survived. The call sits under
    // `revs->prune && revs->dense && want_ancestry(revs)` (revision.c:4317-4318),
    // so `--sparse --parents` prints the ancestry the commits really have — as
    // the in-place prune left it, not as `rewrite_parents()` would.
    if prune && show_parents && dense && !walk_reflogs {
        // `--simplify-merges` already ran the same `rewrite_parents()` over the
        // list `simplify_one()` produced; rerunning it over the survivors would
        // rewrite a rewrite.
        let rewritten: Vec<(ObjectId, Vec<ObjectId>)> = if simplify_merges_opt {
            simplified_display.into_iter().collect()
        } else {
            let survivors: HashSet<ObjectId> = commits.iter().copied().collect();
            // A streamed walk rewrites each commit's parents as it shows it
            // (revision.c:4479-4490), reading ahead of the walk.
            if abort.is_some() {
                let mut specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
                let mut diff = PathDiff { repo: &repo, specs: &mut specs, decorations: None, pathspec: true };
                let walked = |id: &ObjectId| {
                    let parents = parents_of.get(id)?;
                    Some(match survivors.contains(id) {
                        true => None,
                        false => one_relevant_parent(parents, &parents_of, first_parent),
                    })
                };
                for (at, id) in commits.iter().enumerate() {
                    let parents = parents_of.get(id).map_or(&[][..], Vec::as_slice);
                    if let Some(ahead) =
                        super::log::rewrite_abort(&repo, parents, &walked, &mut diff, full_history, first_parent)?
                    {
                        abort = Some(ahead);
                        commits.truncate(at);
                        break;
                    }
                }
            }
            commits
                .iter()
                .map(|id| {
                    (
                        *id,
                        rewrite_parents(id, &survivors, &parents_of, first_parent),
                    )
                })
                .collect()
        };
        parents_of.extend(rewritten);
    }

    // `graph_is_interesting()` (graph.c:457) asks `get_commit_action()`, which
    // judges a commit by the filters alone; `--skip`/`--max-count` stop the walk
    // rather than reject a commit. So the set of commits the graph may draw a
    // lane towards is the list as it stands here, before the counts cut it —
    // which is why `rev-list --graph -1 <merge>` still draws the merge's `|\`.
    let graph_shown: HashSet<ObjectId> = match graph {
        true => commits.iter().copied().collect(),
        false => HashSet::new(),
    };
    // `revs->skip_count` is spent inside `get_revision()` before the `max_count`
    // check, so `--skip=2 --max-count=1` answers the third commit rather than none.
    if skip_count > 0 && !walk_reflogs {
        commits.drain(..skip_count.min(commits.len()));
    }
    // `--max-count-oldest` keeps the *last* `max_count` commits of the walk, still
    // in walk order (`retrieve_oldest_commits()`, revision.c:4596-4657), and
    // `--skip` cannot accompany it (revision.c:2353-2355). The whole walk has to
    // run, so no `abort` is short-circuited the way the head-limited form does.
    if walk_reflogs {
        // Spent entry by entry in the reflog pass above.
    } else if counts.max_count_oldest {
        if let Some(max) = max_count {
            let drop = commits.len().saturating_sub(max);
            commits.drain(..drop);
        }
    } else if let Some(max) = max_count {
        // `cmd_rev_list()` stops calling `get_revision()` once the cap is spent, so
        // a walk whose remaining commits were all going to be dropped by the cap
        // never reaches the parent it cannot read: `git rev-list -n 1` over a
        // history whose second commit is grafted to a missing parent exits 0.
        if commits.len() >= max {
            abort = None;
        }
        commits.truncate(max);
    }

    // `--boundary`: the parents of the commits the walk returned that were not
    // themselves returned, appended once `get_revision_1()` runs dry. The marking
    // runs over the emission order, so it has to happen before `--reverse` — which
    // `get_revision()` applies to the *whole* sequence, boundary commits included
    // (revision.c:4673-4692), putting them in front and reversing their own order.
    // The list is only made once `get_revision_1()` returns NULL (revision.c:4620-4632),
    // which a walk that died never does.
    let mut boundary_commits = if boundary && abort.is_none() {
        boundary_list_by(
            &repo,
            &commits,
            &mut parents_of,
            match order {
                Order::DateTopo => Some(commit_date as DateOf),
                Order::AuthorDateTopo => Some(author_date as DateOf),
                Order::Date | Order::Topo => None,
            },
        )
    } else {
        Vec::new()
    };

    // 6. Render.
    //
    // `--header` alone leaves `commit_format` unspecified, which rev-list then
    // sets to `raw` while `hdr_termination` stays NUL; an explicit `--pretty`
    // sets it to a newline and puts `commit ` in front of the object name.
    // Only a user format may drop the object-name line, so `--no-commit-header`
    // is ignored for every other format — including the `raw` that a bare
    // `--header` selects, which is still unspecified at the point git checks.
    include_header = include_header || !matches!(pretty, Some(Pretty::User(_)));
    let (pretty, hdr_term, header_prefix): (Option<Pretty>, u8, &[u8]) = match pretty {
        Some(p) => {
            let prefix: &[u8] = if matches!(p, Pretty::Oneline) || !include_header {
                b""
            } else {
                b"commit "
            };
            (Some(p), b'\n', prefix)
        }
        None if verbose_header => (Some(Pretty::Raw), 0, b""),
        None => (None, b'\n', b""),
    };

    let mut out: Vec<u8> = Vec::new();
    // What `mark_parents_uninteresting()` (revision.c:1043-1071) painted over the
    // ancestry of every `^rev`.
    let uninteresting = match edge_hint || objects {
        true => uninteresting_ancestry(&repo, &hidden, exclude_first_parent_only),
        false => HashSet::new(),
    };
    // `mark_edges_uninteresting()` (list-objects.c:283-335) runs before
    // `traverse_commit_list()`, so every `-<id>` precedes the listing itself.
    if edge_hint && (!hidden.is_empty() || edge_aggressive) {
        // `mark_edge_parents_uninteresting()` (list-objects.c:244) tests the
        // parent's UNINTERESTING flag.
        let mut edges: Vec<ObjectId> = Vec::new();
        // `parent->object.flags |= SHOWN` before `show_edge(parent)`, and every
        // later pass re-checks that flag, so an edge is printed once.
        let mut seen_edge: HashSet<ObjectId> = HashSet::new();
        // `limit_list()` drops every UNINTERESTING commit from `revs->commits`
        // (revision.c:1473-1479), so the first arm of the non-sparse loop is dead
        // for a limited walk and only the parent arm can fire here.
        for parent in &edge_source {
            if uninteresting.contains(parent) && seen_edge.insert(*parent) {
                edges.push(*parent);
            }
        }
        // ```c
        // if (revs->edge_hint_aggressive) {
        //         for (size_t i = 0; i < revs->cmdline.nr; i++) {
        //                 struct object *obj = revs->cmdline.rev[i].item;
        //                 struct commit *commit = (struct commit *)obj;
        //                 if (obj->type != OBJ_COMMIT || !(obj->flags & UNINTERESTING))
        //                         continue;
        // ```
        //
        // (list-objects.c:323-335.) The aggressive spelling adds every *excluded
        // command-line operand* to the edge list, whether or not it borders a
        // commit the walk showed — so `^<deep-rev>` contributes an edge of its
        // own. The `OBJ_COMMIT` test is on the object as named, which is why an
        // annotated tag operand contributes nothing.
        if edge_aggressive {
            for seed in &seeds {
                if seed.cmdline_commit
                    && uninteresting.contains(&seed.id)
                    && seen_edge.insert(seed.id)
                {
                    edges.push(seed.id);
                }
            }
        }
        for id in &edges {
            out.extend_from_slice(format!("-{id}\n").as_bytes());
        }
        // `create_boundary_commit_list()` skips a commit that carries `SHOWN`
        // (revision.c) — so `--objects-edge --boundary` prints the shared commit
        // once, here, rather than twice.
        boundary_commits.retain(|id| !edges.contains(id));
    }
    let mut count_left = 0usize;
    let mut count_right = 0usize;
    let mut count_same = 0usize;
    let mut disk_total: u64 = 0;

    let object_specs = if pathspecs.is_empty() {
        None
    } else {
        Some(super::log::PathspecMatcher::new(&repo, &pathspecs)?)
    };
    // `traverse_commit_list_filtered()` (list-objects.c:426) builds the filter
    // before the first commit is shown, so a `sparse:oid=` that does not resolve
    // dies with nothing printed. `--filter-print-omitted` hands it the
    // `omitted_objects` set to fill.
    let filter = match filter.as_ref().map(|f| list_objects_filter::Filter::init(&repo, f, print_omitted)) {
        Some(Err(message)) => return Ok(fatal(&message)),
        Some(Ok(f)) => Some(f),
        None => None,
    };
    // The same UNINTERESTING marking reaches the object walk: a tree or blob a
    // promisor pack holds is already "seen" and is never listed.
    let mut seen: HashSet<ObjectId> = match exclude_promisor {
        true => promisor_pack_objects(&repo),
        false => HashSet::new(),
    };
    // `mark_edges_uninteresting()` (`list-objects.c:283-335`) walks `revs->commits`
    // — the list `prepare_revision_walk()` left behind — and marks the trees of the
    // uninteresting parents of the commits in it, and no others: a blob an older
    // excluded commit held and the range brings back is listed. An exclusion that
    // leaves nothing to walk leaves that list empty, so nothing is marked and a tree
    // named on the command line survives: stock `git rev-list --objects ^main main`
    // prints nothing while `git rev-list --objects ^main main^{tree}` prints the
    // whole tree. Only `--no-walk` leaves uninteresting commits in the list, whose
    // own trees are marked; the aggressive pass marks those of the excluded
    // operands.
    if objects && !hidden.is_empty() {
        let own = match no_walk {
            true => hidden.clone(),
            false => Vec::new(),
        };
        let operands = seeds.iter().filter(|seed| edge_aggressive && seed.cmdline_commit).map(|seed| seed.id);
        let edges: HashSet<ObjectId> = own
            .into_iter()
            .chain(operands)
            .chain(edge_source)
            .filter(|id| uninteresting.contains(id))
            .collect();
        for id in edges {
            if let Some(tree) = commit_tree(&repo, id) {
                mark_tree_seen(&repo, tree, &mut seen);
            }
        }
    }
    let mut trav = Traversal {
        repo: &repo,
        filter,
        revisit: HashSet::new(),
        seen,
        not_user_given: HashSet::new(),
        missing,
        pathspecs: object_specs.as_ref(),
        lines: Vec::new(),
        absent: Vec::new(),
    };
    // The tag objects seeded from refs come ahead of any tree, named by the
    // tag's own name field.
    if objects {
        // `traverse_non_commits()` (`list-objects.c:344-375`), in pending order:
        // a tag prints its own line and stops there, a blob prints one line, and
        // a tree prints its own line and then everything under it — with
        // `pending->path` as the base, so `git rev-list --objects main:sub`
        // names the entries `sub/…`.
        // `mark_tree_contents_uninteresting()` runs while the pending list is
        // still being built, so it is a pass of its own — an excluded tree hides
        // its contents from an interesting tree named *before* it, not only after.
        for entry in pending.iter().filter(|e| e.uninteresting) {
            match entry.kind {
                gix::object::Kind::Tree => mark_tree_seen(&repo, entry.id, &mut trav.seen),
                _ => {
                    trav.seen.insert(entry.id);
                }
            }
        }
        // `do_traverse()` flags each commit's root tree `NOT_USER_GIVEN` as it
        // pends it (list-objects.c:397-403), and every commit comes off
        // `get_revision()` before `traverse_non_commits()` reaches the named
        // objects — only the first one does under `--in-commit-order`, whose
        // first `traverse_non_commits()` follows that commit.
        if trav.filter.is_some() {
            let walked = match in_commit_order {
                true => &commits[..commits.len().min(1)],
                false => &commits[..],
            };
            for commit in walked {
                if let Some(tree) = commit_tree(&repo, *commit) {
                    trav.not_user_given.insert(tree);
                }
            }
        }
        for entry in pending.iter().filter(|e| !e.uninteresting) {
            if trav.seen.contains(&entry.id) {
                continue;
            }
            // `list_objects_filter__filter_object()` (list-objects-filter.c:799)
            // consults the filter only for an object carrying `NOT_USER_GIVEN`; a
            // pending object has it only under `--filter-provided-objects`
            // (builtin/rev-list.c:958-966).
            let not_user_given = filter_provided_objects || trav.not_user_given.contains(&entry.id);
            let walked = match entry.kind {
                gix::object::Kind::Tag => process_tag(&mut trav, entry.id, &entry.name, not_user_given),
                gix::object::Kind::Tree => process_tree(&mut trav, entry.id, &mut Vec::new(), &entry.name, not_user_given),
                gix::object::Kind::Blob => process_blob(&mut trav, entry.id, &mut Vec::new(), &entry.name, not_user_given),
                gix::object::Kind::Commit => {
                    trav.seen.insert(entry.id);
                    trav.lines.push((entry.id, entry.name.clone()));
                    Ok(())
                }
            };
            if let Err(code) = walked {
                return Ok(code);
            }
        }
    }
    // `line_term` — `\n` by default, NUL under `-z` (builtin/rev-list.c:120).
    let line_term: u8 = match nul_term {
        true => 0,
        false => b'\n',
    };
    // The commits `setup_revisions()` read from the command line: every other
    // commit the walk returns was reached through a parent and carries
    // `NOT_USER_GIVEN` (revision.c:1160, 1207).
    let user_given_commits: HashSet<ObjectId> = seeds.iter().map(|s| s.id).collect();
    // ```c
    // printf("%s", oid_to_hex(&obj->oid));
    // if (arg_show_object_names) {
    //         if (line_term) {
    //                 putchar(info_term);
    //                 for (const char *p = name; *p && *p != '\n'; p++)
    //                         putchar(*p);
    //         } else if (*name) {
    //                 printf("%cpath=%s", info_term, name);
    //         }
    // }
    // putchar(line_term);
    // ```
    //
    // (`show_object`, builtin/rev-list.c:404-416.) `-z` names the field and
    // leaves it out entirely for an unnamed object, where the newline form
    // prints a trailing separator with nothing after it.
    let object_line = |id: &ObjectId, name: &[u8], out: &mut Vec<u8>| {
        out.extend_from_slice(id.to_string().as_bytes());
        if object_names {
            if !nul_term {
                out.push(b' ');
                let stop = name.iter().position(|b| *b == b'\n').unwrap_or(name.len());
                out.extend_from_slice(&name[..stop]);
            } else if !name.is_empty() {
                out.push(0);
                out.extend_from_slice(b"path=");
                out.extend_from_slice(name);
            }
        }
        out.push(line_term);
    };

    // Shown commits first, then the boundary commits git appends once the walk
    // has run out; both go through the same renderer. `--reverse` collects that
    // whole sequence through `commit_list_insert` and pops it back
    // (revision.c:4673-4692), so it reverses the two halves together.
    let mut emitted: Vec<(ObjectId, bool)> = commits
        .iter()
        .map(|id| (*id, false))
        .chain(boundary_commits.iter().map(|id| (*id, true)))
        .collect();
    // The parent list each record prints: the entry's own under `-g`, the
    // commit's otherwise. Boundary records always read the commit's.
    let mut emitted_parents: Vec<Option<Vec<ObjectId>>> = match entry_parents {
        Some(lists) => lists.into_iter().map(Some).collect(),
        None => Vec::new(),
    };
    emitted_parents.resize(emitted.len(), None);
    if reverse {
        emitted.reverse();
        emitted_parents.reverse();
        // The `--objects` walk below reads the commit list itself, in the same
        // order the records came out.
        commits.reverse();
    }

    // `--graph`: one block per record, drawn behind the graph rows once the whole
    // list is known. `show_log()` renders the record and hands it to
    // `graph_show_commit_msg()`, which is what [`super::log::render_graph`] does
    // with these.
    let mut graph_blocks: Vec<Option<super::log::GraphBlock>> = Vec::new();

    // `show_commit()` and `show_object()` print each record as the walk reaches it
    // (builtin/rev-list.c:250-416), into stdio's buffer, which `exit()` flushes
    // when a read further on dies; the listing printed whole only once the walk
    // ends is the one that is not staged: a summary, a graph, a `--reverse`d walk
    // that already failed, the bisect variables without `--bisect-all`.
    let streams = !graph
        && !count_only
        && !quiet
        && !disk_usage
        && !(reverse && abort.is_some())
        && (bisect_vars_text.is_none() || bisect_all);
    let stage = |out: &mut Vec<u8>| -> Result<()> {
        if streams {
            crate::cstdio::block().write_all(out)?;
            out.clear();
        }
        Ok(())
    };
    for ((id, is_boundary), own_parents) in emitted.iter().zip(&emitted_parents) {
        // What the walk read to hand this commit out, and the commits it skipped before it.
        if let Some(at) = walk_order[walk_pos..].iter().position(|c| c == id) {
            for c in &walk_order[walk_pos..=walk_pos + at] {
                print_lines(walk_lines.remove(c).unwrap_or_default());
            }
            walk_pos += at + 1;
        }
        stage(&mut out)?;
        let record_start = out.len();
        let record_parents: &[ObjectId] = match own_parents {
            Some(parents) => parents,
            None => parents_of.get(id).map_or(&[][..], Vec::as_slice),
        };
        // `do_traverse()` (list-objects.c:377) offers every commit to the
        // filter as `LOFS_COMMIT` and calls `show_commit()` — which does the
        // counting, the disk usage and the printing — only on `LOFR_DO_SHOW`.
        let commit_shown = list_objects_filter::filter_object(
            &repo,
            trav.filter.as_mut(),
            filter_provided_objects || !user_given_commits.contains(id),
            Situation::Commit,
            *id,
            b"",
            b"",
            &mut trav.revisit,
        ) & LOFR_DO_SHOW
            != 0;
        if commit_shown && disk_usage {
            match object_disk_size(&repo, *id) {
                Some(n) => disk_total += n,
                None => return Ok(fatal(&format!("unable to get disk usage of {id}"))),
            }
        }
        if commit_shown && count_only && !quiet {
            // `--count` with `--cherry-mark` reports the equivalent commits in a column of their
            // own rather than among the two sides (`print_commit_counts()`), which is how
            // `3\t2` distinguishes "three commits, two of them already upstream".
            if cherry_mark && patch_same.contains(id) {
                count_same += 1;
            } else if left.contains(id) {
                count_left += 1;
            } else {
                count_right += 1;
            }
        }
        // `show_commit` returns before rendering under `--quiet` and `--count`,
        // but `traverse_commit_list` still visits the objects behind each commit,
        // so the interleaved `--in-commit-order` listing below is not skipped.
        if commit_shown && !quiet && !count_only {
            out.extend_from_slice(header_prefix);
            // `--timestamp`: `show_commit()` prints the commit date in front of the
            // object name, which is how a caller sorts a list without re-reading each
            // object.
            if show_timestamp {
                // `commit->date`, a `timestamp_t` printed with `PRItime`, unsigned.
                // `repo_parse_commit()` takes it from the commit-graph when the
                // commit is there, the 34 bits the graph keeps (commit-graph.c:876-905,
                // fill_commit_graph_info()), and otherwise from the object with
                // `parse_commit_date()` (commit.c:128-194).
                let from_graph = timestamp_graph
                    .get_or_init(|| repo.commit_graph_if_enabled().ok().flatten())
                    .as_ref()
                    .and_then(|graph| graph.commit_by_id(*id))
                    .map(|commit| commit.committer_timestamp());
                let secs = from_graph.unwrap_or_else(|| {
                    repo.find_object(*id)
                        .ok()
                        .and_then(|o| o.try_into_commit().ok())
                        .and_then(|c| gix::objs::commit::walk::WalkInfo::from_bytes(&c.data, c.id().kind()).ok())
                        .map_or(0, |info| info.date as u64)
                });
                out.extend_from_slice(secs.to_string().as_bytes());
                out.push(b' ');
            }
            if include_header {
                // `get_revision_mark()` is the graph's own glyph under `--graph`:
                // `graph_show_commit()` draws `<`, `>`, `=` and `o` in the column
                // where it would otherwise draw `*`, so the mark is not also
                // printed in front of the object name.
                // `if (!revs->graph && line_term)` (builtin/rev-list.c:276):
                // `-z` drops the mark entirely rather than emitting it.
                if !graph && !nul_term {
                    out.extend_from_slice(revision_mark(
                        *is_boundary,
                        left.contains(id),
                        patch_same.contains(id),
                        left_right,
                        cherry_mark,
                    ));
                }
                // `if (revs->abbrev_commit && revs->abbrev)` — both are needed,
                // which is why `--abbrev=8` alone prints the whole id and
                // `--abbrev-commit --no-abbrev` does too.
                if abbrev_commit && abbrev_len != Some(0) {
                    out.extend_from_slice(id.attach(&repo).shorten_or_id().to_string().as_bytes());
                } else {
                    out.extend_from_slice(id.to_string().as_bytes());
                }
                // ```c
                // if (!line_term) {
                //         if (commit->object.flags & BOUNDARY)
                //                 printf("%cboundary=yes", info_term);
                // }
                // ```
                //
                // (builtin/rev-list.c:284-287.) Under `-z` the `-` prefix has no
                // line to sit in front of, so the fact is reported as a field.
                if nul_term && *is_boundary {
                    out.push(0);
                    out.extend_from_slice(b"boundary=yes");
                }
            }
            if show_parents {
                for parent in record_parents {
                    out.push(b' ');
                    out.extend_from_slice(parent.to_string().as_bytes());
                }
            }
            if show_children {
                for child in children_of.get(id).into_iter().flatten() {
                    out.push(b' ');
                    out.extend_from_slice(child.to_string().as_bytes());
                }
            }
            // `show_decorations()` comes after the parents and children
            // (builtin/rev-list.c:289-305). `--bisect-all`'s decoration list: the refs pointing at the commit,
            // then the `dist=<n>` `best_bisection_sorted()` attached to it, in
            // `format_decorations()`'s ` (a, b)` shape.
            if let Some(decos) = &bisect_decorations {
                let mut refs: Vec<u8> = Vec::new();
                super::log::format_decorations(
                    &mut refs,
                    decos,
                    id,
                    false,
                    &super::color::DecorateColors::disabled(),
                    &super::log::DecorationOpts { prefix: "", suffix: "", ..Default::default() },
                );
                // `dist=` is a name decoration `best_bisection_sorted()` adds only
                // to the commits it weighed (bisect.c:249-252); under `-g` it
                // weighed none, and a commit with no decoration at all gets no
                // parentheses (log-tree.c:433-440).
                let mut decos: Vec<Vec<u8>> = Vec::new();
                if !refs.is_empty() {
                    decos.push(refs);
                }
                if let Some(dist) = bisect_dist.get(id) {
                    decos.push(format!("dist={dist}").into_bytes());
                }
                if !decos.is_empty() {
                    out.extend_from_slice(b" (");
                    out.extend_from_slice(&decos.join(&b", "[..]));
                    out.push(b')');
                }
            }
            match &pretty {
                // git separates the object name from a oneline body with a space and
                // from every other body with the line terminator.
                Some(Pretty::Oneline) => out.push(b' '),
                _ if include_header => out.push(line_term),
                _ => {}
            }
            if let Some(p) = &pretty {
                let object = repo.find_object(*id)?;
                // `%m` is `get_revision_mark(NULL, commit)` (revision.c:4716-4734):
                // the `!revs` arm names the side whatever `--left-right` says.
                // The `!revs` arm is the `left_right` one.
                let mark = std::str::from_utf8(revision_mark(
                    *is_boundary,
                    left.contains(id),
                    patch_same.contains(id),
                    true,
                    false,
                ))
                .expect("an ASCII mark");
                let shown_parents = record_parents;
                let body = rev_list_pretty_body(
                    &repo,
                    &object.into_commit(),
                    p,
                    &date_mode,
                    shown_parents,
                    Some(0),
                    mark,
                    &output_encoding,
                )?;
                if !body.is_empty() {
                    out.extend_from_slice(&body);
                    out.push(hdr_term);
                } else if matches!(p, Pretty::Oneline) {
                    // An empty message under `oneline` still ends the line the
                    // `' '` after the name began (builtin/rev-list.c:373-374).
                    out.push(b'\n');
                }
            }
        }
        if graph {
            // A commit that printed nothing is `None`: git still runs it through
            // `graph_update()`, so its lane moves on with no row of its own.
            let text = out.split_off(record_start);
            let term = text.last() == Some(&hdr_term);
            graph_blocks.push((!text.is_empty()).then(|| super::log::GraphBlock::message_only(text, term)));
        }
        if objects && in_commit_order && !is_boundary {
            // The objects shown ahead of a missing one stand: see
            // [`print_before_die`].
            // The commit's own line stands too when a read of its trees dies.
            stage(&mut out)?;
            let failed = collect_commit_objects(&mut trav, *id).err();
            for (oid, name) in trav.lines.drain(..) {
                // `show_object()` (list-objects.c:38-48) returns *before* the
                // callback, so a packed object is left out of `--disk-usage` and
                // `--count` as well as out of the listing.
                if unpacked && packed_objects.contains(&oid) {
                    continue;
                }
                if disk_usage {
                    match object_disk_size(&repo, oid) {
                        Some(n) => disk_total += n,
                        None => return Ok(fatal(&format!("unable to get disk usage of {oid}"))),
                    }
                }
                count_right += 1;
                if !quiet && !count_only {
                    object_line(&oid, &name, &mut out);
                }
            }
            if let Some(code) = failed {
                print_before_die(&out, count_only || quiet || disk_usage)?;
                return Ok(code);
            }
        }
    }

    if graph {
        // The nodes the graph state machine walks, in emission order.
        // `revs->diffopt.use_color` is off here: a `--color` spelling that would
        // turn it on beside `--graph` is refused before the walk
        // ([`super::diff_opt_parse::DiffOpts::unported`]), so the graph is drawn plain.
        let shown = graph_shown;
        // `--boundary`: every parent of a commit the walk *returned* carries
        // CHILD_SHOWN, which `graph_is_interesting()` accepts on its own; the
        // boundary commits themselves are handed out below the marking loop and
        // mark none of theirs.
        let child_shown: HashSet<ObjectId> = match boundary {
            true => emitted
                .iter()
                .filter(|(_, b)| !*b)
                .flat_map(|(id, _)| parents_of.get(id).into_iter().flatten().copied())
                .collect(),
            false => HashSet::new(),
        };
        let nodes: Vec<super::log::Node> = emitted
            .iter()
            .map(|(id, is_boundary)| super::log::Node {
                id: *id,
                parents: parents_of.get(id).cloned().unwrap_or_default(),
                time: 0,
                source: String::new(),
                seq: 0,
                boundary: *is_boundary,
                symmetric_left: left.contains(id),
                patch_same: patch_same.contains(id),
                follow_path: None,
                graph_width: 0,
                reflog: None,
            })
            .collect();
        let interest = super::log::GraphInterest { child_shown, shown };
        // Every record here already ends in its own terminator, which
        // `show_log()` prints after the commit's remaining graph rows.
        let drawn = super::log::render_graph(
            &nodes,
            &graph_blocks,
            super::log::graph_colors(&repo),
            false,
            None,
            first_parent,
            left_right,
            &interest,
            graph_max_lanes,
            no_graph_indent,
            // A message-only record holds no combined patch.
            &mut Vec::new(),
        )?;
        out.extend_from_slice(&drawn);
    }

    // `traverse_commit_list()` (list-objects.c) drains `get_revision()` first and
    // only then calls `traverse_non_commits()`, so a walk that died never reaches
    // the object listing at all. `--in-commit-order` is the exception: it emits a
    // commit's objects inside the loop, alongside the commit, and those stand.
    if objects && !in_commit_order && abort.is_none() {
        let mut failed: Option<ExitCode> = None;
        // Each commit's objects are listed before the next commit's trees are read,
        // so a tree read that dies leaves the lines ahead of it printed.
        // The objects named on the command line are in `trav.lines` ahead of any
        // commit's; with no commit to list them alongside, the closing
        // `traverse_non_commits()` still lists them (list-objects.c:344-422), so
        // they get a pass of their own.
        let mut listed = 0;
        let passes = commits.iter().map(Some).chain(commits.is_empty().then_some(None));
        for commit in passes {
            stage(&mut out)?;
            if let Some(Err(code)) = commit.map(|commit| collect_commit_objects(&mut trav, *commit)) {
                failed = Some(code);
            }
            for (id, name) in &trav.lines[listed..] {
                // `show_object()` (list-objects.c:38-48), as above.
                if unpacked && packed_objects.contains(id) {
                    continue;
                }
                if disk_usage {
                    match object_disk_size(&repo, *id) {
                        Some(n) => disk_total += n,
                        None => return Ok(fatal(&format!("unable to get disk usage of {id}"))),
                    }
                }
                // Objects are always counted on the right, because a marked count and
                // `--objects` are mutually exclusive.
                count_right += 1;
                if !quiet && !count_only {
                    object_line(id, name, &mut out);
                }
            }
            listed = trav.lines.len();
            if failed.is_some() {
                break;
            }
        }
        if let Some(code) = failed {
            print_before_die(&out, count_only || quiet || disk_usage)?;
            return Ok(code);
        }
    }

    // The staged listing's buffer: see `stage` above.
    let mut sink = crate::cstdio::block();
    // Everything below the walk is a *summary* rather than a stream: a count, a
    // disk-usage total, a `--reverse`d listing. git computes those inside the
    // `while ((commit = get_revision(revs)))` loop and prints them once it ends,
    // so a walk that died never reaches the print — only the plain listing, which
    // git emits commit by commit, keeps the prefix it managed to produce.
    // The rest of what the walk read, then what it read for the commits an abort left
    // unlisted, which `die()` follows.
    for c in &walk_order[walk_pos..] {
        print_lines(walk_lines.remove(c).unwrap_or_default());
    }
    print_lines(std::mem::take(&mut abort_lines));
    if let Some(abort) = abort {
        // A pathspec puts `try_to_simplify_commit()` (revision.c:1182) ahead of
        // `process_parents()`'s parent loop, and its tree diff hits the unreadable
        // parent first — see [`super::log::WalkAbort::die_simplify`].
        let die = match pathspecs.is_empty() {
            true => super::log::WalkAbort::die_traverse,
            false => super::log::WalkAbort::die_simplify,
        };
        if count_only || quiet || disk_usage || reverse {
            return Ok(die(abort));
        }
        sink.write_all(&out)?;
        sink.flush()?;
        return Ok(die(abort));
    }
    // `show_bisect_vars()` prints the listing only under `BISECT_SHOW_ALL`, with a
    // `------` rule between it and the variables, and then `goto cleanup` — so the
    // `--count`, `--disk-usage` and omitted-object summaries never run.
    if let Some(vars) = bisect_vars_text {
        if bisect_all {
            sink.write_all(&out)?;
            writeln!(sink, "------")?;
        }
        sink.write_all(vars.as_bytes())?;
        sink.flush()?;
        return Ok(ExitCode::SUCCESS);
    }
    if count_only {
        if left_right && cherry_mark {
            writeln!(sink, "{count_left}\t{count_right}\t{count_same}")?;
        } else if left_right {
            writeln!(sink, "{count_left}\t{count_right}")?;
        } else if cherry_mark {
            writeln!(sink, "{}\t{count_same}", count_left + count_right)?;
        } else {
            writeln!(sink, "{}", count_left + count_right)?;
        }
    } else {
        sink.write_all(&out)?;
    }
    // ```c
    // if (arg_print_omitted) {
    //         oidset_iter_init(&omitted_objects, &iter);
    //         while ((oid = oidset_iter_next(&iter)))
    //                 printf("~%s\n", oid_to_hex(oid));
    // }
    // if (arg_missing_action == MA_PRINT || arg_missing_action == MA_PRINT_INFO) {
    //         oidmap_iter_init(&missing_objects, &iter);
    //         while ((entry = oidmap_iter_next(&iter)))
    //                 print_missing_object(entry, …);
    // }
    // ```
    //
    // (`builtin/rev-list.c:989-1010`.) Both are hash tables rather than lists, so
    // neither comes out in the order the walk found them — and the two use
    // different tables, so the same ids order differently in the two blocks. See
    // [`crate::oidhash`].
    if print_omitted {
        // `list_objects_filter__free()` merges a combine's per-sub-filter sets
        // into `omitted_objects` before this runs.
        let omitted = trav.filter.take().map(|f| f.finish().into_ids()).unwrap_or_default();
        for id in crate::oidhash::khash_order(&omitted) {
            writeln!(sink, "~{id}")?;
        }
    }
    // The map is keyed by id, so the order comes from the ids alone; the entry
    // each one names supplies the two fields `print-info` appends.
    let absent = std::mem::take(&mut trav.absent);
    let absent_ids: Vec<ObjectId> = absent.iter().map(|entry| entry.id).collect();
    for id in crate::oidhash::hashmap_order(&absent_ids) {
        let Some(entry) = absent.iter().find(|entry| entry.id == id) else {
            continue;
        };
        sink.write_all(&print_missing_object(entry, missing == Missing::PrintInfo, nul_term, missing_only))?;
    }
    if disk_usage {
        if disk_usage_human {
            writeln!(sink, "{}", human_size(disk_total))?;
        } else {
            writeln!(sink, "{disk_total}")?;
        }
    }
    sink.flush()?;

    Ok(ExitCode::SUCCESS)
}

/// A long option's value together with how many argv slots it took, so the caller
/// can advance past `--opt=value` (one) or `--opt value` (two) alike.
struct LongOpt {
    value: String,
    consumed: usize,
}

/// git's `parse_long_opt`: match `--<name>=<value>` or `--<name> <value>`.
fn long_opt_value(args: &[String], i: usize, name: &str) -> Option<LongOpt> {
    let a = args[i].as_str();
    let bare = format!("--{name}");
    if let Some(v) = a.strip_prefix(&format!("{bare}=")) {
        return Some(LongOpt {
            value: v.to_string(),
            consumed: 1,
        });
    }
    if a == bare {
        return Some(LongOpt {
            value: args.get(i + 1).cloned().unwrap_or_default(),
            consumed: 2,
        });
    }
    None
}

/// `cherry_pick_list()` (revision.c) — mark the commits whose *change* appears on both sides of a
/// symmetric difference.
///
/// ```c
/// if (!left_count || !right_count)
///         return 0;
/// left_first = left_count < right_count;
/// … /* patch ids for the smaller side */
/// … /* look the larger side up in that table */
/// ```
///
/// The smaller side is the one that gets a patch-id table, because that is the side whose diffs
/// have to be held in memory; every commit on the other side is then a lookup. A merge has no
/// patch id (`commit_patch_id()` answers `None`) and can never be equivalent.
///
/// Returns the ids marked `PATCHSAME` — on *both* sides, since git flags the pair.
fn cherry_pick_list(
    repo: &gix::Repository,
    commits: &[ObjectId],
    left: &HashSet<ObjectId>,
    paths: Option<&super::log::PathspecMatcher>,
) -> Result<HashSet<ObjectId>> {
    let (mut lefts, mut rights): (Vec<ObjectId>, Vec<ObjectId>) = (Vec::new(), Vec::new());
    for id in commits {
        match left.contains(id) {
            true => lefts.push(*id),
            false => rights.push(*id),
        }
    }
    let mut same = HashSet::new();
    if lefts.is_empty() || rights.is_empty() {
        return Ok(same);
    }
    // `left_first = left_count < right_count`.
    let (table_side, probe_side) = match lefts.len() < rights.len() {
        true => (&lefts, &rights),
        false => (&rights, &lefts),
    };

    let mut ids: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    for id in table_side {
        if let Some(pid) = super::cherry::commit_patch_id_within(repo, *id, paths)? {
            ids.entry(pid).or_default().push(*id);
        }
    }
    for id in probe_side {
        let Some(pid) = super::cherry::commit_patch_id_within(repo, *id, paths)? else {
            continue;
        };
        // `patch_id_iter_first()`: one match is enough, and git flags the commit it found as
        // well as the one it was looking for.
        if let Some(matches) = ids.get(&pid) {
            if let Some(other) = matches.first() {
                same.insert(*id);
                same.insert(*other);
            }
        }
    }
    Ok(same)
}

/// git's `get_revision_mark`: the character printed in front of the object name.
///
/// A boundary commit wins over everything, then a patch-equivalent one (which
/// this port never produces, see `--cherry-mark`), then the symmetric side under
/// `--left-right`, and finally `--cherry-mark`'s plain `+`.
fn revision_mark(
    is_boundary: bool,
    is_left: bool,
    is_patch_same: bool,
    left_right: bool,
    cherry_mark: bool,
) -> &'static [u8] {
    if is_boundary {
        b"-"
    } else if is_patch_same {
        // `else if (commit->object.flags & PATCHSAME) return "=";` — ahead of the symmetric
        // side, so `--cherry-mark --left-right` prints `=` rather than `<`/`>` for a commit that
        // exists on both sides.
        b"="
    } else if left_right {
        if is_left {
            b"<"
        } else {
            b">"
        }
    } else if cherry_mark {
        b"+"
    } else {
        b""
    }
}

/// Seed from a ref set: `--all`, `--branches`, `--tags`, `--remotes` (each with
/// an optional `=<pattern>`) and `--glob=<pattern>`, minus whatever `--exclude`
/// patterns the selection consumed.
///
/// `--all` is every ref under `refs/` in name order followed by `HEAD`; the
/// others are their own namespace only, with no `HEAD`. Which refs a selection
/// yields is [`super::log::RefSelection`]'s business — it is the same
/// `refs_for_each_ref_ext()` rule `git log` uses.
/// `exclude_hidden_refs()` (`revision.c`) → `parse_hide_refs_config()`
/// (`refs.c:1688-1708`): the `transfer.hideRefs` and `<section>.hideRefs`
/// patterns `--exclude-hidden=<section>` installs.
///
/// ```c
/// if (strcmp(section, "fetch") && strcmp(section, "receive") &&
///                 strcmp(section, "uploadpack"))
///         die(_("unsupported section for hidden refs: %s"), section);
/// ```
///
/// Trailing slashes are stripped from each pattern, because
/// [`ref_is_hidden`] matches on a `/` boundary of its own.
///
/// Known gap: git reads the two keys through one `repo_config()` pass, so their
/// relative order is the order they appear in the config *files*; this reads each
/// key separately and puts `transfer.hideRefs` first. The order is observable only
/// through a `!`-negated pattern that overlaps a positive one from the other key.
pub(super) fn hidden_ref_patterns(repo: &gix::Repository, section: &str) -> Result<Vec<String>, String> {
    if !matches!(section, "fetch" | "receive" | "uploadpack") {
        return Err(format!("unsupported section for hidden refs: {section}"));
    }
    let snapshot = repo.config_snapshot();
    let mut patterns = Vec::new();
    for key in ["transfer.hideRefs", &format!("{section}.hideRefs")] {
        for value in snapshot.strings(key).into_iter().flatten() {
            let mut pattern = value.to_string();
            while pattern.ends_with('/') {
                pattern.pop();
            }
            patterns.push(pattern);
        }
    }
    Ok(patterns)
}

/// `ref_is_hidden()` (`refs.c:1710-1740`): the *last* matching pattern decides,
/// `!` negates it, and a match is a prefix that ends at the end of the name or at
/// a `/`. `^` selects the un-stripped name, which is the same string here because
/// this port has no ref namespaces.
pub(super) fn ref_is_hidden(refname: &str, patterns: &[String]) -> bool {
    for pattern in patterns.iter().rev() {
        let (negated, pattern) = match pattern.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, pattern.as_str()),
        };
        let pattern = pattern.strip_prefix('^').unwrap_or(pattern);
        if let Some(rest) = refname.strip_prefix(pattern) {
            if rest.is_empty() || rest.starts_with('/') {
                return !negated;
            }
        }
    }
    false
}

/// `add_index_objects_to_pending()` → `do_add_index_objects_to_pending()`
/// (`revision.c:1797-1827`): every index blob, then every valid cache-tree.
///
/// ```c
/// for (i = 0; i < istate->cache_nr; i++) {
///         struct cache_entry *ce = istate->cache[i];
///         if (S_ISGITLINK(ce->ce_mode))
///                 continue;
///         …
///         add_pending_object_with_path(revs, &blob->object, "", ce->ce_mode, ce->name);
/// }
/// if (istate->cache_tree) { … add_cache_tree(istate->cache_tree, revs, &path, flags); }
/// ```
///
/// The blob's pending *path* is the index path and its *name* is empty, so
/// `git rev-list --objects --indexed-objects` labels each blob with its path.
/// `add_cache_tree()` pends the root under the empty path and each subtree under
/// its directory path, and only when `entry_count >= 0` — an invalidated
/// cache-tree entry contributes nothing.
///
/// `revs->single_worktree` is not consulted: this port reads the current index
/// only, so the linked-worktree indexes git also scans are not represented.
fn seed_index_objects(
    repo: &gix::Repository,
    negate: bool,
    pending: &mut Vec<Pending>,
) -> Result<(), String> {
    let index = repo.index_or_empty().map_err(|e| e.to_string())?;
    for entry in index.entries() {
        if entry.mode.is_submodule() {
            continue;
        }
        pending.push(Pending {
            id: entry.id,
            name: entry.path(&index).to_vec(),
            kind: gix::object::Kind::Blob,
            uninteresting: negate,
        });
    }
    if let Some(tree) = index.tree() {
        add_cache_tree(tree, Vec::new(), negate, pending);
    }
    Ok(())
}

/// `add_cache_tree()` (`revision.c:1742-1762`), depth-first from the root.
fn add_cache_tree(
    tree: &gix::index::extension::Tree,
    path: Vec<u8>,
    negate: bool,
    pending: &mut Vec<Pending>,
) {
    // `if (it->entry_count >= 0)`: a subtree whose entry count was invalidated by
    // an index change is skipped, though its children are still visited.
    if tree.num_entries.is_some() {
        pending.push(Pending {
            id: tree.id,
            name: path.clone(),
            kind: gix::object::Kind::Tree,
            uninteresting: negate,
        });
    }
    for child in &tree.children {
        let mut child_path = path.clone();
        if !child_path.is_empty() {
            child_path.push(b'/');
        }
        child_path.extend_from_slice(&child.name);
        add_cache_tree(child, child_path, negate, pending);
    }
}

fn seed_ref_set(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    sel: &super::log::RefSelection,
    negate: bool,
    hidden: &[String],
    seeds: &mut Vec<Seed>,
    pending: &mut Vec<Pending>,
    mut reflog: Option<&mut Vec<String>>,
) -> Result<(), String> {
    let refs = repo.references().map_err(|e| e.to_string())?;
    let iter = refs.all().map_err(|e| e.to_string())?;
    for reference in iter {
        let reference = match crate::fatal::ref_walk_entry(reference).map_err(|e| e.to_string())? {
            crate::fatal::RefWalkEntry::Ref(r) => r,
            // `handle_one_ref()` gets the null id of a ref that would not parse, and
            // `get_reference()` dies on it with the name the iterator reported.
            crate::fatal::RefWalkEntry::Broken(full) => {
                let Some(name) = sel.selects(&full) else { continue };
                if ref_is_hidden(name, hidden) {
                    continue;
                }
                return Err(format!("fatal: bad object {name}\n"));
            }
            crate::fatal::RefWalkEntry::Omitted => continue,
        };
        let full = reference.name().as_bstr().to_string();
        let Some(name) = sel.selects(&full) else { continue };
        // `ref_excluded()` tests the `--exclude` patterns and then
        // `ref_is_hidden()`, both against the name `handle_one_ref()` was given.
        if ref_is_hidden(name, hidden) {
            continue;
        }
        let target = match reference.try_id() {
            Some(id) => id.detach(),
            // Symbolic: follow it, but then there is no tag object to record.
            None => match reference.into_fully_peeled_id() {
                Ok(id) => id.detach(),
                Err(_) => continue,
            },
        };
        // `handle_one_ref()` hands every selected ref to `get_reference()`, which
        // `die(_("bad object %s"), path)`s when `parse_object()` cannot read the
        // id (revision.c:389-400). `path` is the name the iterator reported — the
        // full ref for `--all`, the trimmed one for `--branches`/`--tags`/
        // `--remotes`, which is `sel.selects()`'s answer here.
        match operands.one_ref(name, target, negate) {
            Err(died) => return Err(format!("fatal: {}\n", died.0)),
            Ok(super::revarg::Answer::Pended(pends)) => {
                reflog_for_walk(reflog.as_deref_mut(), name, pends.iter().any(|p| p.commit == Some(p.id)), negate)?;
                seed_pends(repo, pends, seeds, pending);
                continue;
            }
            Ok(_) => {}
        }
        if repo.find_object(target).is_err() {
            return Err(format!("fatal: bad object {name}\n"));
        }
        let cmdline_commit = names_a_commit(repo, target);
        reflog_for_walk(reflog.as_deref_mut(), name, cmdline_commit, negate)?;
        if let Some(id) = peel_recording_tags(repo, target, negate, pending) {
            seeds.push(Seed {
                id,
                uninteresting: negate,
                symmetric_left: false,
                bottom: negate,
                cmdline_commit,
            });
        }
    }
    // `handle_refs(refs, revs, flags, refs_head_ref)`: `--all` pends `HEAD` too,
    // after the ref list and under that literal name — which is why a `refs/…`
    // exclusion pattern never removes it.
    if sel.head && !sel.excluded("HEAD") && !ref_is_hidden("HEAD", hidden) {
        if let Ok(head) = repo.head_id() {
            match operands.one_ref("HEAD", head.detach(), negate) {
                Err(died) => return Err(format!("fatal: {}\n", died.0)),
                Ok(super::revarg::Answer::Pended(pends)) => {
                    let is_commit = pends.iter().any(|p| p.commit == Some(p.id));
                    reflog_for_walk(reflog.as_deref_mut(), "HEAD", is_commit, negate)?;
                    seed_pends(repo, pends, seeds, pending);
                    return Ok(());
                }
                Ok(_) => {}
            }
            let cmdline_commit = names_a_commit(repo, head.detach());
            reflog_for_walk(reflog.as_deref_mut(), "HEAD", cmdline_commit, negate)?;
            if let Some(id) = peel_recording_tags(repo, head.detach(), negate, pending) {
                seeds.push(Seed {
                    id,
                    uninteresting: negate,
                    symmetric_left: false,
                    bottom: negate,
                    cmdline_commit,
                });
            }
        }
    }
    Ok(())
}

/// `add_pending_object_with_path()` under `-g` (revision.c:305-318): a selected
/// ref whose tip is a commit names a reflog to walk rather than a commit to pend,
/// and `add_reflog_for_walk()` refuses an UNINTERESTING one — the `--not --all`
/// case — with `cannot walk reflogs for <name>` (reflog-walk.c:165-166). The name
/// is the one `handle_one_ref()` was given. An annotated tag is not a commit, so
/// it is pended as usual and walks no reflog.
fn reflog_for_walk(
    reflog: Option<&mut Vec<String>>,
    name: &str,
    is_commit: bool,
    negate: bool,
) -> Result<(), String> {
    let Some(names) = reflog else { return Ok(()) };
    if !is_commit {
        return Ok(());
    }
    if negate {
        return Err(format!("fatal: cannot walk reflogs for {name}\n"));
    }
    names.push(name.to_string());
    Ok(())
}

/// git's `handle_revision_arg`: turn one revision word into seeds.
///
/// A leading `^` flips the sense of the revision, `<a>..<b>` excludes everything
/// `<a>` reaches, and `<a>...<b>` excludes their merge bases and marks `<a>` as
/// the symmetric left side. `--not` has already flipped `negate`, and `^` flips
/// it once more, exactly as git XORs `UNINTERESTING | BOTTOM` in both places.
/// What `read_revisions_from_stdin()`'s `handle_revision_arg()` dies with for
/// one line (revision.c:2960-2976), or `None` when the line resolves. `log`
/// reads its revisions before resolving any of them, and a bad `--stdin` line
/// still has to be reported where git reports it: as the line is read.
///
/// `--ignore-missing` excuses only the line that does not resolve (`ret =
/// revs->ignore_missing ? 0 : -1`, revision.c:2223-2226); the `die()`s from
/// inside the lookup still fire.
pub(super) fn stdin_revision_error(
    repo: &gix::Repository,
    line: &str,
    negate: bool,
    ignore_missing: bool,
) -> Option<String> {
    // What a failed read or a tree or blob endpoint decides is the caller's pass
    // over the operands to report.
    use super::revarg::{Answer, Flags, Operands};
    let flags = Flags { not: negate, cant_be_filename: true, committish: false };
    let mut table = Operands::new(repo);
    table.ignore_missing = ignore_missing;
    table.silent = true;
    let (answer, _) = gix::odb::store::capture_errors(|| table.revision_arg(line, flags));
    if !matches!(answer, Ok(Answer::Sound)) {
        return None;
    }
    let text = seed_revision(repo, line, negate, true, &mut Vec::new(), &mut Vec::new()).err()?;
    match ignore_missing && text == unresolvable_in(repo, line, true) {
        true => None,
        false => Some(text),
    }
}

/// [`seed_revision`] once the object table has read the operand: what only a
/// failed read or a tree or blob endpoint decides is settled by
/// [`super::revarg::Operands::revision_arg`], and everything else resolves here.
fn seed_operand(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    spec: &str,
    negate: bool,
    cant_be_filename: bool,
    seeds: &mut Vec<Seed>,
    pending: &mut Vec<Pending>,
) -> Result<(), String> {
    use super::revarg::{Answer, Flags};
    let flags = Flags { not: negate, cant_be_filename, committish: false };
    match operands.revision_arg(spec, flags) {
        Err(died) => Err(format!("fatal: {}\n", died.0)),
        Ok(Answer::Unresolved) => Err(unresolvable_in(repo, spec, cant_be_filename)),
        Ok(Answer::Sound) => seed_revision(repo, spec, negate, cant_be_filename, seeds, pending),
        Ok(Answer::Pended(pends)) => {
            seed_pends(repo, pends, seeds, pending);
            Ok(())
        }
    }
}

/// Seeds for what [`super::revarg::Answer::Pended`] already resolved.
fn seed_pends(
    repo: &gix::Repository,
    pends: Vec<super::revarg::Pend>,
    seeds: &mut Vec<Seed>,
    pending: &mut Vec<Pending>,
) {
    for pend in pends {
        // The tags it peels through are pended for `--objects`.
        let path = operand_path(repo, &pend.name);
        peel_recording_tags_at(repo, pend.id, &path, pend.uninteresting, pending);
        let Some(id) = pend.commit else { continue };
        seeds.push(Seed {
            id,
            uninteresting: pend.uninteresting,
            symmetric_left: pend.left,
            bottom: pend.uninteresting,
            cmdline_commit: id == pend.id,
        });
    }
}

fn seed_revision(
    repo: &gix::Repository,
    spec: &str,
    negate: bool,
    cant_be_filename: bool,
    seeds: &mut Vec<Seed>,
    pending: &mut Vec<Pending>,
) -> Result<(), String> {
    let unknown = |s: &str| unresolvable_in(repo, s, cant_be_filename);
    // `handle_revision_arg_1()`'s parent-mark block, decoded once for every verb
    // by [`crate::objname::parents_only`]: `<rev>^@` pends the parents alone and
    // returns, while `<rev>^!` and `<rev>^-<n>` pend the selected parents with
    // `flags ^ (UNINTERESTING | BOTTOM)` and then put the truncated name back in
    // `arg` so the commit itself is pended after them.
    //
    // The mark is found with `strstr`'s first-match rule rather than by stripping
    // a suffix, which is why `main^!^!` carries no mark at all.
    let spec: &str = match crate::objname::parents_only(spec) {
        crate::objname::ParentsOnly::Absent => spec,
        // `strtol_i()` refused the `<n>`, so `add_parents_only()` is never
        // reached and the operand is neither resolved nor queued.
        crate::objname::ParentsOnly::BadParent => return Err(unknown(spec)),
        crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
            // `^@` keeps `flags`; `^!` and `^-<n>` pass
            // `flags ^ (UNINTERESTING | BOTTOM)`.
            let sense = if replaces { negate } else { !negate };
            let mut queued = Vec::new();
            let mut queue = |_name: &str, id: ObjectId, not: bool| queued.push((id, not));
            let answer = crate::objname::add_parents_only(repo, base, sense, nth, &mut queue);
            match answer {
                // `get_reference()`'s `die(_("bad object %s"), name)`, naming the
                // base with its leading `^` already stripped.
                crate::objname::Parents::BadObject => {
                    let name = crate::objname::uninteresting_mark(base).0;
                    return Err(format!("bad object {name}"));
                }
                // `return 0` leaves `arg` alone, so the operand carries its mark
                // into the ordinary resolution — where it cannot resolve.
                crate::objname::Parents::None => return Err(unknown(spec)),
                crate::objname::Parents::Queued => {}
            }
            for (id, not) in queued {
                seeds.push(Seed {
                    id,
                    uninteresting: not,
                    symmetric_left: false,
                    bottom: not,
                    cmdline_commit: true,
                });
            }
            // `if (add_parents_only(…)) { ret = 0; goto out; }` — `^@` claimed the
            // operand outright and never pends the named commit.
            if replaces {
                return Ok(());
            }
            // `arg = arg_minus_excl;` / `arg = arg_minus_dash;` — the base still
            // carries its own leading `^`, which the exclusion step below strips
            // for a *second* time, exactly as `handle_revision_arg_1()` does.
            base
        }
    };

    // `if (*arg == '^') { local_flags = UNINTERESTING | BOTTOM; arg++; }`, which
    // `handle_revision_arg_1()` reaches only after the marks are done with.
    // `verify_non_filename()` (setup.c:281-291) as `handle_revision_arg_1()` runs
    // it: after the name resolved and before `get_reference()`. `rev-list` shares
    // `setup_revisions()` with `log`, so the message and the `cant_be_filename`
    // gate are the shared ones.
    let non_filename = |name: &str| -> Option<String> {
        if cant_be_filename {
            return None;
        }
        crate::setup::verify_non_filename(repo, name).map(|m| format!("fatal: {m}\n"))
    };
    if let Some(rest) = spec.strip_prefix('^') {
        let Some((id, cmdline_commit)) = resolve_named(repo, rest, !negate, pending, crate::objname::disambiguate_filter(repo)) else {
            // `handle_commit()`'s tree/blob arms again: an excluded non-commit
            // pends nothing and is not an error. Stock `git rev-list --objects
            // ^main^{tree}` exits 0 with no output.
            if pend_non_commit(repo, rest, !negate, pending) {
                return Ok(());
            }
            return Err(unknown(spec));
        };
        // The `^` is already consumed, so the name git checks is what follows it.
        if let Some(message) = non_filename(rest) {
            return Err(message);
        }
        seeds.push(Seed {
            id,
            uninteresting: !negate,
            symmetric_left: false,
            bottom: !negate,
            cmdline_commit,
        });
        return Ok(());
    }
    if let Some((l, r)) = spec.split_once("...") {
        let left_spec = if l.is_empty() { "HEAD" } else { l };
        let right_spec = if r.is_empty() { "HEAD" } else { r };
        let (left, left_commit) = resolve_named(repo, left_spec, negate, pending, Some("committish")).ok_or_else(|| unknown(spec))?;
        let (right, right_commit) = resolve_named(repo, right_spec, negate, pending, Some("committish")).ok_or_else(|| unknown(spec))?;
        // `handle_dotdot_1()` restores the separator first, so the token is
        // checked as written rather than endpoint by endpoint.
        if let Some(message) = non_filename(spec) {
            return Err(message);
        }
        // `repo_get_merge_bases()` failing makes `handle_dotdot_1()` return -1
        // (revision.c:2105-2108): `paint_down_to_common()` has printed the parse's
        // own line and `could not parse commit %s` (commit-reach.c:252-266), and the
        // operand goes on to be diagnosed as one that names no revision.
        let bases = match repo.merge_bases_many(left, &[right]) {
            Ok(bases) => bases,
            Err(gix::repository::merge_bases_many::Error::MergeBase(
                gix::revision::plumbing::merge_base::Simple::UnparsableCommit(id),
            )) => {
                super::log::report_parse_failure(repo, id);
                return Err(format!("error: could not parse commit {id}\n{}", unknown(spec)));
            }
            Err(err) => return Err(err.to_string()),
        };
        for base in bases {
            seeds.push(Seed {
                id: base.detach(),
                uninteresting: !negate,
                symmetric_left: false,
                bottom: !negate,
                cmdline_commit: true,
            });
        }
        seeds.push(Seed {
            id: left,
            uninteresting: negate,
            symmetric_left: true,
            bottom: negate,
            cmdline_commit: left_commit,
        });
        seeds.push(Seed {
            id: right,
            uninteresting: negate,
            symmetric_left: false,
            bottom: negate,
            cmdline_commit: right_commit,
        });
        return Ok(());
    }
    if let Some((l, r)) = spec.split_once("..") {
        let left_spec = if l.is_empty() { "HEAD" } else { l };
        let right_spec = if r.is_empty() { "HEAD" } else { r };
        let (left, left_commit) = resolve_named(repo, left_spec, !negate, pending, Some("committish")).ok_or_else(|| unknown(spec))?;
        let (right, right_commit) = resolve_named(repo, right_spec, negate, pending, Some("committish")).ok_or_else(|| unknown(spec))?;
        // Same restore-then-check as the symmetric form above.
        if let Some(message) = non_filename(spec) {
            return Err(message);
        }
        seeds.push(Seed {
            id: left,
            uninteresting: !negate,
            symmetric_left: false,
            bottom: !negate,
            cmdline_commit: left_commit,
        });
        seeds.push(Seed {
            id: right,
            uninteresting: negate,
            symmetric_left: false,
            bottom: negate,
            cmdline_commit: right_commit,
        });
        return Ok(());
    }
    seed_plain(repo, spec, negate, cant_be_filename, seeds, pending)
}

/// Record the commits reading one revision word caused to be parsed.
///
/// Only `--no-walk` cares: nothing paints UNINTERESTING there, so how far
/// `mark_parents_uninteresting()` reaches is decided by which commits already
/// had their parent list loaded (see [`super::log::no_walk_uninteresting`]).
/// Two things load one: navigating a `~<n>`/`^<n>` chain, and the merge-base
/// search a `<a>...<b>` runs, which parses its way past the bases it finds.
fn note_parsed(
    repo: &gix::Repository,
    spec: &str,
    added: &[Seed],
    parsed: &mut HashSet<ObjectId>,
) -> Result<()> {
    for endpoint in spec.trim_start_matches('^').split("..") {
        let e = endpoint.trim_start_matches('.');
        parsed.extend(super::log::navigation_path(repo, if e.is_empty() { "HEAD" } else { e }));
    }
    if spec.contains("...") {
        let bases: Vec<ObjectId> = added.iter().map(|s| s.id).collect();
        parsed.extend(super::log::ancestor_closure(repo, &bases)?);
    }
    Ok(())
}

/// One ordinary revision word, pended with the flags `--not` left in force.
fn seed_plain(
    repo: &gix::Repository,
    spec: &str,
    negate: bool,
    cant_be_filename: bool,
    seeds: &mut Vec<Seed>,
    pending: &mut Vec<Pending>,
) -> Result<(), String> {
    let Some((id, cmdline_commit)) = resolve_named(repo, spec, negate, pending, crate::objname::disambiguate_filter(repo)) else {
        // `get_oid_basic()` reads a ref without touching the object it names, so a
        // ref pointing at something the database does not have resolves and then
        // dies in `get_reference()`: `die(_("bad object %s"), name)`
        // (revision.c:389-400), naming the operand. That beats the unresolvable
        // text below, which is for a name `get_oid_basic()` itself refused.
        if let Some(named) = repo
            .rev_parse_single(crate::objname::canonical_spec(repo, spec).as_ref())
            .ok()
            .map(|id| id.detach())
        {
            if repo.find_object(named).is_err() {
                return Err(format!("fatal: bad object {spec}\n"));
            }
        }
        // `get_reference()` answers for any object type; only `handle_commit()`
        // insists on a commit, and its tree and blob arms pend rather than fail.
        // So `git rev-list main^{tree}` and `git rev-list main:base.txt` are not
        // errors at all — they simply contribute no commits.
        if pend_non_commit(repo, spec, negate, pending) {
            return Ok(());
        }
        return Err(unresolvable_in(repo, spec, cant_be_filename));
    };
    // `verify_non_filename()` (revision.c:2156-2157), between the name resolving
    // and `get_reference()`: an operand that is both a revision and a working-tree
    // path is ambiguous unless a `--` was seen.
    if !cant_be_filename {
        if let Some(message) = crate::setup::verify_non_filename(repo, spec) {
            return Err(format!("fatal: {message}\n"));
        }
    }
    seeds.push(Seed {
        id,
        uninteresting: negate,
        symmetric_left: false,
        bottom: negate,
        cmdline_commit,
    });
    Ok(())
}

/// `handle_commit()`'s tree and blob arms (`revision.c`), for an operand that
/// resolved to something [`resolve`] could not peel to a commit.
///
/// ```c
/// if (object->type == OBJ_TREE) {
///         struct tree *tree = (struct tree *)object;
///         if (!revs->tree_objects)
///                 return NULL;
///         if (flags & UNINTERESTING) {
///                 mark_tree_contents_uninteresting(revs->repo, tree);
///                 return NULL;
///         }
///         add_pending_object_with_path(revs, object, name, mode, path);
///         return NULL;
/// }
/// ```
///
/// Returns whether the operand was claimed. It is claimed whatever `--objects`
/// says — the `!revs->tree_objects` guard drops the object, it does not turn the
/// argument back into an error — which is why `git rev-list main^{tree}` exits 0
/// with no output at all rather than reporting an unknown revision.
///
/// The recorded name is `oc.path`, the path arm the operand read the object out
/// of, and it is empty for a peel such as `main^{tree}`. `traverse_non_commits()`
/// uses it as the base for everything below a tree.
fn pend_non_commit(
    repo: &gix::Repository,
    spec: &str,
    negate: bool,
    pending: &mut Vec<Pending>,
) -> bool {
    let bare = spec.strip_prefix('^').unwrap_or(spec);
    let Some(id) = crate::objname::resolve_quiet(repo, bare) else {
        return false;
    };
    let Ok(object) = repo.find_object(id) else {
        return false;
    };
    // A tag whose chain ends at a tree or a blob was already handled by
    // `handle_commit()`'s tag loop in [`resolve_named`], which pended the tags
    // and the object they peel to — the operand is no error, as with
    // `git rev-list --objects <tag-on-a-blob>`.
    if object.kind == gix::object::Kind::Tag {
        return object
            .peel_tags_to_end()
            .is_ok_and(|end| matches!(end.kind, gix::object::Kind::Tree | gix::object::Kind::Blob));
    }
    if !matches!(object.kind, gix::object::Kind::Tree | gix::object::Kind::Blob) {
        return false;
    }
    let name = operand_path(repo, bare);
    pending.push(Pending { id, name, kind: object.kind, uninteresting: negate });
    true
}

/// `oc.path`, which `get_oid_with_context()` fills in only for the path arm — the
/// path the object was reached through, and empty for every other spelling.
///
/// `handle_commit()` carries it into `add_pending_object_with_path()`, and
/// `traverse_non_commits()` uses it as the base for everything under a tree, so
/// `git rev-list --objects main:sub` names its entries `sub` and `sub/s.txt`
/// rather than `` and `s.txt`.
pub(super) fn operand_path(repo: &gix::Repository, spec: &str) -> Vec<u8> {
    let Ok(canonical) = crate::objpath::canonical_paths(repo, spec) else {
        return Vec::new();
    };
    match crate::objpath::split(canonical.as_ref()) {
        crate::objpath::Split::Index { path, .. } | crate::objpath::Split::Tree { path, .. } => {
            path.as_bytes().to_vec()
        }
        _ => Vec::new(),
    }
}

/// git's `--bisect` pseudo-option: seed from the bisect refs.
///
/// `refs/bisect/<term_bad>*` are the tips and `refs/bisect/<term_good>*` are
/// excluded, with the terms coming from `BISECT_TERMS` when a session renamed
/// them (`read_bisect_terms`, defaults `bad`/`good`). Both are prefix matches,
/// which is how the per-commit `good-<oid>` refs are picked up.
pub(super) fn bisect_ref_tips(
    repo: &gix::Repository,
) -> anyhow::Result<Vec<(ObjectId, bool)>> {
    let terms = std::fs::read_to_string(repo.path().join("BISECT_TERMS")).unwrap_or_default();
    let mut lines = terms.lines();
    let term_bad = lines.next().filter(|l| !l.is_empty()).unwrap_or("bad");
    let term_good = lines.next().filter(|l| !l.is_empty()).unwrap_or("good");

    let mut out = Vec::new();
    for reference in repo.references()?.all()? {
        let Ok(reference) = reference else { continue };
        let full = reference.name().as_bstr().to_string();
        let Some(rest) = full.strip_prefix("refs/bisect/") else {
            continue;
        };
        let excluded = if rest.starts_with(term_bad) {
            false
        } else if rest.starts_with(term_good) {
            true
        } else {
            continue;
        };
        let target = match reference.try_id() {
            Some(id) => id.detach(),
            None => match reference.into_fully_peeled_id() {
                Ok(id) => id.detach(),
                Err(_) => continue,
            },
        };
        if let Some(commit) = repo.find_object(target).ok().and_then(|o| o.peel_to_commit().ok()) {
            out.push((commit.id, excluded));
        }
    }
    Ok(out)
}

/// git's `--bisect` pseudo-option for `rev-list`, which also records the tag
/// objects it peeled through so `--objects` can list them.
fn seed_bisect_refs(
    repo: &gix::Repository,
    negate: bool,
    seeds: &mut Vec<Seed>,
    pending: &mut Vec<Pending>,
) -> Result<(), String> {
    let terms = std::fs::read_to_string(repo.path().join("BISECT_TERMS")).unwrap_or_default();
    let mut lines = terms.lines();
    let term_bad = lines.next().filter(|l| !l.is_empty()).unwrap_or("bad");
    let term_good = lines.next().filter(|l| !l.is_empty()).unwrap_or("good");

    let refs = repo.references().map_err(|e| e.to_string())?;
    for reference in refs.all().map_err(|e| e.to_string())? {
        let reference = reference.map_err(|e| e.to_string())?;
        let full = reference.name().as_bstr().to_string();
        let Some(rest) = full.strip_prefix("refs/bisect/") else {
            continue;
        };
        let excluded = if rest.starts_with(term_bad) {
            false
        } else if rest.starts_with(term_good) {
            true
        } else {
            continue;
        };
        let target = match reference.try_id() {
            Some(id) => id.detach(),
            None => match reference.into_fully_peeled_id() {
                Ok(id) => id.detach(),
                Err(_) => continue,
            },
        };
        let cmdline_commit = names_a_commit(repo, target);
        if let Some(id) = peel_recording_tags(repo, target, excluded != negate, pending) {
            // The good refs are handed `*flags ^ (UNINTERESTING | BOTTOM)`.
            let uninteresting = excluded != negate;
            seeds.push(Seed {
                id,
                uninteresting,
                symmetric_left: false,
                bottom: uninteresting,
                cmdline_commit,
            });
        }
    }
    Ok(())
}

/// git's `find_bisection`: the commit that splits the range most evenly.
///
/// A commit's weight is the number of commits it reaches, itself included. The
/// search returns the first commit whose weight is within one of half the range
/// (`approx_halfway`), and otherwise the commit with the best split
/// (`best_bisection`). Merges are weighed by the explicit `count_distance()`
/// walk first, because their parents' reaches overlap and cannot be summed;
/// everything else inherits `parent + 1` in the cheap fill-in pass.
///
/// A TREESAME commit — one a pathspec limit walks past — changes nothing, so git
/// never *picks* one and never counts one: it is left out of `all`, adds nothing
/// to a `count_distance()` walk it is on, and inherits its parent's weight
/// unchanged instead of parent + 1.
///
/// `find_all` is `FIND_BISECTION_ALL`: the halfway shortcut is disabled (every
/// weight is computed) and the answer is the whole range sorted by
/// `best_bisection_sorted()`'s key rather than the single best commit.
fn find_bisection(
    commits: &[ObjectId],
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
    first_parent_only: bool,
    find_all: bool,
    treesame: &HashSet<ObjectId>,
) -> Bisection {
    // git reverses the list while counting, so the oldest commit comes first.
    // Only the tree-changing commits are counted: `if (!(flags & TREESAME)) nr++`.
    let list: Vec<ObjectId> = commits.iter().rev().copied().collect();
    let nr = list.iter().filter(|id| !treesame.contains(*id)).count() as i64;
    if nr == 0 {
        return Bisection::default();
    }
    let slot: HashMap<ObjectId, usize> = list.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    // A parent outside the list is one the walk marked UNINTERESTING.
    let interesting = |id: &ObjectId| slot.contains_key(id);
    let parents = |id: &ObjectId| -> &[ObjectId] {
        let all = parents_of.get(id).map(Vec::as_slice).unwrap_or(&[]);
        if first_parent_only && !all.is_empty() {
            &all[..1]
        } else {
            all
        }
    };
    // `approx_halfway`: within one of the midpoint, or within ~0.1% of it.
    let approx_halfway = |w: i64| {
        let diff = 2 * w - nr;
        (-1..=1).contains(&diff) || diff.abs() < nr / 1024
    };

    // -1: one interesting parent, weight still to compute. -2: a merge, whose
    // weight needs the explicit walk.
    let mut weights: Vec<i64> = vec![0; list.len()];
    let mut counted = 0i64;
    for (n, id) in list.iter().enumerate() {
        match parents(id).iter().filter(|p| interesting(p)).count() {
            // A root reaches only itself — unless it is TREESAME, which reaches
            // nothing at all and keeps the zero weight it was allocated with.
            0 => {
                weights[n] = i64::from(!treesame.contains(id));
                counted += 1;
            }
            1 => weights[n] = -1,
            _ => weights[n] = -2,
        }
    }

    for n in 0..list.len() {
        if weights[n] != -2 {
            continue;
        }
        let mut visited: HashSet<ObjectId> = HashSet::new();
        weights[n] =
            count_distance(list[n], parents_of, &slot, &mut visited, first_parent_only, treesame);
        if !find_all && approx_halfway(weights[n]) {
            return Bisection::single(list[n], weights[n], nr);
        }
        counted += 1;
    }

    while counted < nr {
        let mut progressed = false;
        for n in 0..list.len() {
            if weights[n] >= 0 {
                continue;
            }
            // The first interesting parent whose weight is already known.
            let known = parents(&list[n]).iter().find_map(|p| {
                let i = *slot.get(p)?;
                (weights[i] >= 0).then_some(weights[i])
            });
            let Some(w) = known else { continue };
            counted += 1;
            progressed = true;
            // A TREESAME commit reaches exactly what its parent does, and the
            // halfway shortcut is not even tried on one (git checks it only in the
            // `else` arm).
            if treesame.contains(&list[n]) {
                weights[n] = w;
                continue;
            }
            weights[n] = w + 1;
            if !find_all && approx_halfway(weights[n]) {
                return Bisection::single(list[n], weights[n], nr);
            }
        }
        if !progressed {
            break;
        }
    }

    // `best_bisection_sorted()`: every candidate, keyed on the same distance the
    // single-answer path maximises, ordered by descending distance and — for the
    // ties that are the normal case — ascending object id (`compare_commit_dist`).
    // `reaches` stays the *weight* of the commit that comes out first, not its
    // distance, since git reads it back off the head of the list it returns.
    if find_all {
        let mut sorted: Vec<(ObjectId, i64, i64)> = list
            .iter()
            .enumerate()
            .filter(|(_, id)| !treesame.contains(*id))
            .map(|(n, id)| (*id, weights[n].min(nr - weights[n]), weights[n]))
            .collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let reaches = sorted.first().map_or(0, |(_, _, w)| *w);
        return Bisection {
            commits: sorted.into_iter().map(|(id, dist, _)| (id, dist)).collect(),
            reaches,
            all: nr,
        };
    }

    // `best_bisection`: the commit whose smaller side is largest, TREESAME
    // commits skipped since picking one would name a commit the pathspec says
    // changed nothing.
    let mut best = list[0];
    let mut best_weight = weights[0];
    let mut best_distance = -1i64;
    for (n, id) in list.iter().enumerate() {
        if treesame.contains(id) {
            continue;
        }
        let distance = weights[n].min(nr - weights[n]);
        if distance > best_distance {
            best = *id;
            best_weight = weights[n];
            best_distance = distance;
        }
    }
    Bisection::single(best, best_weight, nr)
}

/// What `find_bisection()` hands back: the commits to show and the two
/// out-parameters `show_bisect_vars()` reads — `reaches`, the weight of the first
/// of them, and `all`, the size of the range that was searched.
#[derive(Default)]
struct Bisection {
    /// Each commit with the distance `best_bisection_sorted()` weighed it at.
    /// Without `--bisect-all` this is the one chosen commit, whose distance is
    /// never printed.
    commits: Vec<(ObjectId, i64)>,
    reaches: i64,
    all: i64,
}

impl Bisection {
    /// The single-commit answer, which is every path but `FIND_BISECTION_ALL`.
    fn single(id: ObjectId, weight: i64, all: i64) -> Self {
        Self { commits: vec![(id, weight.min(all - weight))], reaches: weight, all }
    }
}

/// Port of `estimate_bisect_steps()` (bisect.c): how many more rounds a range of
/// `all` commits is expected to take.
///
/// ```c
/// int estimate_bisect_steps(int all)
/// {
///         int n, x, e;
///
///         if (all < 3)
///                 return 0;
///
///         n = log2u(all);
///         e = 1 << n;
///         x = all - e;
///
///         return (e < 3 * x) ? n : n - 1;
/// }
/// ```
fn estimate_bisect_steps(all: i64) -> i64 {
    if all < 3 {
        return 0;
    }
    let n = i64::from(63 - (all as u64).leading_zeros());
    let e = 1i64 << n;
    let x = all - e;
    if e < 3 * x {
        n
    } else {
        n - 1
    }
}

/// git's `count_distance`: how many listed commits `start` reaches, itself
/// included, counting each at most once across the whole walk.
fn count_distance(
    start: ObjectId,
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
    slot: &HashMap<ObjectId, usize>,
    visited: &mut HashSet<ObjectId>,
    first_parent_only: bool,
    treesame: &HashSet<ObjectId>,
) -> i64 {
    let mut nr = 0;
    let mut cur = Some(start);
    while let Some(id) = cur {
        if !slot.contains_key(&id) || !visited.insert(id) {
            break;
        }
        // `if (!(commit->object.flags & TREESAME)) nr++;` — a commit the pathspec
        // walked past is still traversed, it just does not count.
        if !treesame.contains(&id) {
            nr += 1;
        }
        let parents = parents_of.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        cur = parents.first().copied();
        if first_parent_only {
            continue;
        }
        // A merge's extra parents are separate strands, counted recursively.
        for extra in parents.iter().skip(1) {
            nr += count_distance(*extra, parents_of, slot, visited, first_parent_only, treesame);
        }
    }
    nr
}

/// The commit's committer timestamp, or 0 when the object cannot be read — the
/// value git's `parse_commit_gently` failure path leaves behind.
pub(crate) fn commit_date(repo: &gix::Repository, id: ObjectId) -> i64 {
    let Ok(object) = repo.find_object(id) else {
        return 0;
    };
    if object.kind != gix::object::Kind::Commit {
        return 0;
    }
    object.into_commit().time().map(|t| t.seconds).unwrap_or(0)
}

/// `record_author_date()`: the `author` header's timestamp, or 0 when the commit
/// has no author line or its date does not parse.
fn author_date(repo: &gix::Repository, id: ObjectId) -> i64 {
    let author = || -> Option<i64> {
        let commit = repo.find_object(id).ok()?.try_into_commit().ok()?;
        Some(commit.author().ok()?.time().ok()?.seconds)
    };
    author().unwrap_or(0)
}

/// The commit's parent ids, empty when the object cannot be read.
pub(crate) fn commit_parents(repo: &gix::Repository, id: ObjectId) -> Vec<ObjectId> {
    let Ok(object) = repo.find_object(id) else {
        // `repo_parse_commit_gently()` asks the commit-graph first (commit.c:611).
        let graph = repo.commit_graph_if_enabled().ok().flatten();
        return graph
            .as_ref()
            .and_then(|graph| {
                let parents = graph.commit_by_id(id)?.iter_parents();
                parents.map(|at| Some(graph.id_at(at.ok()?).to_owned())).collect()
            })
            .unwrap_or_default();
    };
    if object.kind != gix::object::Kind::Commit {
        return Vec::new();
    }
    object
        .into_commit()
        .parent_ids()
        .map(|p| p.detach())
        .collect()
}

/// Everything `roots` reaches through `parents_of`, the roots included.
///
/// This is how git's flag propagation behaves: `process_parents` ORs the
/// inherited flags onto every parent it walks, so a flag set on a tip ends up on
/// its whole ancestry.
fn reachable_from(
    roots: &[ObjectId],
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
) -> HashSet<ObjectId> {
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut stack: Vec<ObjectId> = roots.to_vec();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        for parent in parents_of.get(&id).into_iter().flatten() {
            if !seen.contains(parent) {
                stack.push(*parent);
            }
        }
    }
    seen
}

/// git's `limit_to_ancestry`: keep only the commits that can reach a bottom
/// commit, marking bottom-up until no more progress is made.
///
/// Shared with `fast-export`, which reaches `limit_list` through the same
/// `setup_revisions` and so has to apply the identical filter to its own walk.
pub(super) fn limit_to_ancestry(
    bottoms: &[ObjectId],
    list: &[ObjectId],
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
) -> Vec<ObjectId> {
    let mut marked: HashSet<ObjectId> = bottoms.iter().copied().collect();
    let mut progress = true;
    while progress {
        progress = false;
        // Reversed so a parent is usually settled before its children are asked.
        for id in list.iter().rev() {
            if marked.contains(id) {
                continue;
            }
            if parents_of
                .get(id)
                .into_iter()
                .flatten()
                .any(|p| marked.contains(p))
            {
                marked.insert(*id);
                progress = true;
            }
        }
    }
    list.iter()
        .copied()
        .filter(|id| marked.contains(id))
        .collect()
}

/// `one_relevant_parent()`: the first parent when there is only one (or under
/// `--first-parent`), otherwise the sole relevant parent, if there is exactly one.
///
/// `relevant_commit()`: a parent outside the walk is UNINTERESTING, and only a
/// BOTTOM one of those counts as relevant — which a rewritten chain never is.
fn one_relevant_parent(
    parents: &[ObjectId],
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
    first_parent: bool,
) -> Option<ObjectId> {
    if first_parent || parents.len() == 1 {
        return parents.first().copied();
    }
    let mut relevant = parents.iter().filter(|p| parents_of.contains_key(*p));
    match (relevant.next(), relevant.next()) {
        (Some(sole), None) => Some(*sole),
        _ => None,
    }
}

/// git's `rewrite_parents` over `rewrite_one`, then `remove_duplicate_parents`.
///
/// Under a path limit a parent that is TREESAME — here, one the walk visited but
/// the path filter dropped — is replaced by the ancestor the simplification kept,
/// following `one_relevant_parent` at each step. A chain that runs into a root
/// commit loses the parent entirely (`rewrite_one_noparents`), and a parent the
/// walk never visited is UNINTERESTING and stays as it is.
fn rewrite_parents(
    id: &ObjectId,
    survivors: &HashSet<ObjectId>,
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
    first_parent: bool,
) -> Vec<ObjectId> {

    let mut out: Vec<ObjectId> = Vec::new();
    for start in parents_of.get(id).into_iter().flatten() {
        let mut p = *start;
        let keep = loop {
            let Some(parents) = parents_of.get(&p) else {
                // UNINTERESTING: `rewrite_one` stops and keeps it.
                break Some(p);
            };
            if survivors.contains(&p) {
                // Not TREESAME: this is the ancestor the rewrite was looking for.
                break Some(p);
            }
            if parents.is_empty() {
                break None;
            }
            match one_relevant_parent(parents, parents_of, first_parent) {
                Some(next) => p = next,
                None => break Some(p),
            }
        };
        // `remove_duplicate_parents`: two rewritten parents can land on the same
        // commit, and git keeps only the first.
        if let Some(keep) = keep {
            if !out.contains(&keep) {
                out.push(keep);
            }
        }
    }
    out
}

/// git's `--boundary` list, shared by every command that offers the flag:
/// `log`, `show`, `whatchanged`, `rev-list`, `shortlog` and the prerequisite
/// lines of `bundle create` (which is `revs.boundary = 1` over the same
/// machinery, bundle.c:590-601).
///
/// **Membership.** `get_revision_internal()` marks *every* parent of every
/// commit it returns, not only the ones a `^rev` hid: `for (l = c->parents; l;
/// l = l->next) { if (p->flags & (CHILD_SHOWN | SHOWN)) continue; p->flags |=
/// CHILD_SHOWN; add_object_array(p, NULL, &revs->boundary_commits); }`
/// (revision.c:4583-4591). A parent kept out of the output by `--merges`,
/// `--no-merges`, a parent-count bound, a date limit or a header grep is never
/// *returned*, so it never gains SHOWN and stays on the list —
/// `create_boundary_commit_list()` drops only the ones that were shown
/// (revision.c:4494-4497). `shown` here is what the command actually emitted,
/// which is also why a `--skip`ped or `--max-count`-truncated commit marks
/// nothing: `get_revision_1()`'s result is discarded before the loop above runs.
///
/// **Order.** `create_boundary_commit_list()` walks `revs->boundary_commits` in
/// marking order but splices each survivor onto the *front* of `revs->commits`
/// with `commit_list_insert()` (revision.c:4490-4500), so the list it hands to
/// `sort_in_topological_order(&revs->commits, revs->sort_order)`
/// (revision.c:4506) is in **reverse marking order**. That sort seeds its queue
/// in list order and, for the default `REV_SORT_IN_GRAPH_ORDER`, reverses the
/// seed so a LIFO pop reproduces it (commit.c:1015-1016 with the
/// `compare == NULL` stack in prio-queue.c) — the tips therefore come out in
/// list order, i.e. reverse marking order. `--topo-order` keeps that sort order
/// (revision.c:2437); only `--date-order` (`REV_SORT_BY_COMMIT_DATE`,
/// revision.c:2454) replaces it, which is what `by_date` selects.
///
/// `parents_of` is filled in for the boundary commits themselves — the walk
/// never visited them, and both the sort here and `--parents` need the links.
pub(crate) fn boundary_list(
    repo: &gix::Repository,
    shown: &[ObjectId],
    parents_of: &mut HashMap<ObjectId, Vec<ObjectId>>,
    by_date: bool,
) -> Vec<ObjectId> {
    boundary_list_by(repo, shown, parents_of, by_date.then_some(commit_date as DateOf))
}

/// A commit's sort key for [`boundary_list_by`].
type DateOf = fn(&gix::Repository, ObjectId) -> i64;

/// [`boundary_list`] with the date the topological sort orders by chosen by the
/// caller: `None` keeps the graph-order stack, `Some(commit_date)` is
/// `--date-order` and `Some(author_date)` is `--author-date-order`
/// (`REV_SORT_BY_AUTHOR_DATE`, revision.c:2456-2458).
fn boundary_list_by(
    repo: &gix::Repository,
    shown: &[ObjectId],
    parents_of: &mut HashMap<ObjectId, Vec<ObjectId>>,
    date_of: Option<DateOf>,
) -> Vec<ObjectId> {
    let shown_set: HashSet<ObjectId> = shown.iter().copied().collect();
    let mut candidates: Vec<ObjectId> = Vec::new();
    let mut child_shown: HashSet<ObjectId> = HashSet::new();
    for id in shown {
        for parent in parents_of.get(id).into_iter().flatten() {
            if child_shown.insert(*parent) {
                candidates.push(*parent);
            }
        }
    }
    let list: Vec<ObjectId> = candidates
        .into_iter()
        .rev()
        .filter(|id| !shown_set.contains(id))
        .collect();
    for id in &list {
        parents_of
            .entry(*id)
            .or_insert_with(|| commit_parents(repo, *id));
    }
    let dates: Option<HashMap<ObjectId, i64>> =
        date_of.map(|date_of| list.iter().map(|id| (*id, date_of(repo, *id))).collect());
    topo_sort(&list, parents_of, dates.as_ref())
}

/// git's `print_disk_usage` under `--disk-usage=human`: `strbuf_humanise_bytes`.
fn human_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    const TIB: u64 = GIB * 1024;
    if bytes >= TIB {
        format!("{:.2} TiB", bytes as f64 / TIB as f64)
    } else if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} bytes")
    }
}

/// Resolve `spec` to the commit it names, recording any annotated tag peeled
/// through on the way. `None` means the spec does not name a commit.
///
/// Silent by design. `get_oid_basic()` has two warnings — the ambiguous 40-hex
/// refname and the reflog that does not reach back far enough — and they come out
/// of one call, in one order, with one short-circuit rule across a range's two
/// endpoints. [`super::log::warn_operand`] is that whole rule, and it runs once at
/// the site that reads an operand off argv or stdin; this is called several times
/// per operand (both endpoints, then again to diagnose a failure), so warning here
/// would multiply them.
fn resolve(
    repo: &gix::Repository,
    spec: &str,
    uninteresting: bool,
    pending: &mut Vec<Pending>,
) -> Option<ObjectId> {
    // `get_oid_basic()` reads a `<ref>@{…}` operand with `repo_dwim_log()` and
    // `read_ref_at()` (`object-name.c:742-789`), never with the revspec grammar,
    // and the two disagree: gitoxide answers with the selected entry's raw *new*
    // id where `read_ref_at()` keeps the ref's current value — the null id after a
    // `git branch -m` round trip. See [`crate::objname::reflog_oid`].
    // The test is on the *reduced* name: a `^{…}`, `~<n>` or `:<path>` suffix is
    // applied to what the reader answered, never folded into the selector. See
    // [`crate::objname::reflog_spec_oid`].
    // The operand's `oc.path` travels with it: `handle_revision_arg()` reads it
    // out of `get_oid_with_context()` and hands it to `handle_commit()`, whose
    // tree and blob arms pend under it. Without it a `<rev>:<path>` operand
    // reached its tree arm with an empty path and the walk under that tree was
    // named from the root — `s.txt` where git says `sub/s.txt`.
    resolve_named(repo, spec, uninteresting, pending, crate::objname::disambiguate_filter(repo)).map(|(id, _)| id)
}

/// [`resolve`], also reporting whether the object the operand *named* — before
/// `handle_commit()` peeled it — is a commit, which is what `add_rev_cmdline()`
/// records and what the aggressive edge pass then filters on.
fn resolve_named(
    repo: &gix::Repository,
    spec: &str,
    uninteresting: bool,
    pending: &mut Vec<Pending>,
    want: Option<&'static str>,
) -> Option<(ObjectId, bool)> {
    // `want` is the disambiguator `get_oid_with_context()` is called with:
    // `GET_OID_COMMITTISH` for `handle_dotdot_1()`'s endpoints (revision.c:2074), none
    // for a name, since `cmd_rev_list()` sets no `REVARG_COMMITTISH`. A hex prefix is
    // `get_short_oid()`'s to decide under it (see [`crate::objname::hinted_spec`]).
    let spec = crate::objname::hinted_spec(repo, spec, want)?;
    let spec = spec.as_ref();
    let path = operand_path(repo, spec);
    // `get_oid_basic()`'s `@{-…}` gates (see [`crate::objname::nth_prior_refused`]).
    if crate::objname::nth_prior_refused(repo, spec) {
        return None;
    }
    let named = if crate::objname::resolves_through_reflog(spec) {
        crate::objname::reflog_spec_oid(repo, spec)?
    } else {
        // `at_mark()` compares with `strncasecmp`, so `main@{PUSH}` is the same
        // operand as `main@{push}`; gitoxide's parser is case-sensitive.
        repo.rev_parse_single(crate::objname::canonical_spec(repo, spec).as_ref()).ok()?.detach()
    };
    let cmdline_commit = names_a_commit(repo, named);
    peel_recording_tags_at(repo, named, &path, uninteresting, pending).map(|id| (id, cmdline_commit))
}

/// Whether `add_rev_cmdline()` would record this operand as an `OBJ_COMMIT`.
///
/// `get_reference()` answers with the object as named — unpeeled — and
/// `add_rev_cmdline()` stores exactly that (revision.c:1521-1536, 2229-2234), so
/// an annotated tag leaves an `OBJ_TAG` entry that
/// `mark_edges_uninteresting()`'s aggressive pass steps over.
fn names_a_commit(repo: &gix::Repository, id: ObjectId) -> bool {
    matches!(repo.find_object(id).map(|o| o.kind), Ok(gix::object::Kind::Commit))
}

/// Peel `id` down to a commit, pushing every tag object passed through onto
/// `pending` under its own name — which is what `--objects` reports for them.
///
/// ```c
/// while (object->type == OBJ_TAG) {
///         struct tag *tag = (struct tag *) object;
///         if (revs->tag_objects && !(flags & UNINTERESTING))
///                 add_pending_object(revs, object, tag->tag);
///         …
///         object = parse_object(revs->repo, get_tagged_oid(tag));
///         …
///         /*
///          * We'll handle the tagged object by looping or dropping
///          * through to the non-tag handlers below. Do not
///          * propagate path data from the tag's pending entry.
///          */
///         path = NULL;
///         mode = 0;
/// }
/// ```
///
/// (`handle_commit()`, revision.c.) A chain that ends at a tree or a blob is not
/// a seed for the commit walk, but it is still an object to list — pended with
/// *no* path, which is why `git rev-list --objects --all` prints a tagged blob
/// with an empty name rather than the one its tree gives it.
fn peel_recording_tags(
    repo: &gix::Repository,
    id: ObjectId,
    uninteresting: bool,
    pending: &mut Vec<Pending>,
) -> Option<ObjectId> {
    peel_recording_tags_at(repo, id, &[], uninteresting, pending)
}

/// [`peel_recording_tags`] for an operand that carries an `oc.path`.
///
/// `path` is what `handle_revision_arg()` read out of `get_oid_with_context()`
/// and is the base a pended tree's contents are named from. The C resets it in
/// the tag loop — "Do not propagate path data from the tag's pending entry",
/// `path = NULL` — so a chain that peels through a tag lands on its tree with no
/// path, exactly as if the tree had been named on its own.
fn peel_recording_tags_at(
    repo: &gix::Repository,
    id: ObjectId,
    path: &[u8],
    uninteresting: bool,
    pending: &mut Vec<Pending>,
) -> Option<ObjectId> {
    let mut id = id;
    let mut path = path.to_vec();
    loop {
        let object = repo.find_object(id).ok()?;
        let kind = object.kind;
        match kind {
            gix::object::Kind::Commit => return Some(id),
            gix::object::Kind::Tree | gix::object::Kind::Blob => {
                pending.push(Pending {
                    id,
                    name: std::mem::take(&mut path),
                    kind,
                    uninteresting,
                });
                return None;
            }
            gix::object::Kind::Tag => {
                let tag = object.into_tag();
                let tag_id = tag.id;
                let (name, target) = {
                    let decoded = tag.decode().ok()?;
                    (decoded.name.to_vec(), decoded.target())
                };
                // `if (revs->tag_objects && !(flags & UNINTERESTING))
                // add_pending_object(revs, object, tag->tag);` (revision.c:396) —
                // an excluded tag operand is peeled but never listed, so
                // `git rev-list --objects ^<tag> <rev>` prints no tag object.
                // The flag is carried rather than the entry dropped because
                // `flags` is read off the *object* (revision.c:388), which any
                // later `^` spelling of the same name has already marked: an
                // exclusion reaches a pending entry made earlier, which is how
                // `--objects --all --not --tags` lists no tags at all.
                pending.push(Pending {
                    id: tag_id,
                    name,
                    kind: gix::object::Kind::Tag,
                    uninteresting,
                });
                // `path = NULL; mode = 0;` — the tagged object is not reached
                // through the operand's path arm.
                path.clear();
                id = target;
            }
        }
    }
}

/// Drop repeats while keeping the first occurrence — git ignores a seed it has
/// already queued, so the earliest mention is the one that fixes the order.
fn dedup_in_place(ids: &mut Vec<ObjectId>) {
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(*id));
}

/// git's `sort_in_topological_order`: emit no commit before all of its children.
///
/// `dates` selects the tie-break, which is git's `sort_order`. `None` is
/// `REV_SORT_IN_GRAPH_ORDER` — a LIFO stack, which keeps a branch contiguous and
/// is what `--topo-order` and the boundary list use. `Some(dates)` is
/// `REV_SORT_BY_COMMIT_DATE` for `--date-order`: a priority queue that takes the
/// newest ready commit, with insertion order breaking equal timestamps.
pub(crate) fn topo_sort(
    commits: &[ObjectId],
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
    dates: Option<&HashMap<ObjectId, i64>>,
) -> Vec<ObjectId> {
    let lifo = dates.is_none();
    // Every listed commit starts at 1, then gains one per listed child.
    let mut indegree: HashMap<ObjectId, usize> = commits.iter().map(|id| (*id, 1usize)).collect();
    for id in commits {
        for parent in parents_of.get(id).into_iter().flatten() {
            if let Some(n) = indegree.get_mut(parent) {
                if *n != 0 {
                    *n += 1;
                }
            }
        }
    }

    // The tips are the commits no listed commit reaches.
    let mut queue: Vec<ObjectId> = commits
        .iter()
        .filter(|id| indegree.get(*id) == Some(&1))
        .copied()
        .collect();
    // git reverses the seed queue so that popping a LIFO stack still yields the
    // tips in traversal order.
    if lifo {
        queue.reverse();
    }

    let mut out = Vec::with_capacity(commits.len());
    while !queue.is_empty() {
        let id = if lifo {
            queue.pop()
        } else {
            // `prio_queue_get` with `compare_commits_by_commit_date` hands back
            // the newest commit, and ties go to whichever entered the queue first.
            let date_of = |id: &ObjectId| dates.and_then(|d| d.get(id)).copied().unwrap_or(0);
            let at = (0..queue.len())
                .max_by_key(|i| (date_of(&queue[*i]), -(*i as i64)))
                .unwrap_or(0);
            Some(queue.remove(at))
        };
        let Some(id) = id else { break };
        for parent in parents_of.get(&id).into_iter().flatten() {
            if let Some(n) = indegree.get_mut(parent) {
                if *n == 0 {
                    continue;
                }
                *n -= 1;
                if *n == 1 {
                    queue.push(*parent);
                }
            }
        }
        indegree.insert(id, 0);
        out.push(id);
    }
    out
}

/// The commits an exclusion paints UNINTERESTING: `hidden` and everything behind
/// it, or behind first parents alone under `--exclude-first-parent-only`. What the
/// walk could not parse it has reported already, and nothing lies behind it
/// (revision.c:1155-1159).
fn uninteresting_ancestry(repo: &gix::Repository, hidden: &[ObjectId], first_only: bool) -> HashSet<ObjectId> {
    let mut painted = HashSet::new();
    let mut queue = hidden.to_vec();
    while let Some(id) = queue.pop() {
        if painted.insert(id) {
            let (parents, _) = gix::odb::store::capture_errors(|| commit_parents(repo, id));
            queue.extend(parents.into_iter().take(if first_only { 1 } else { usize::MAX }));
        }
    }
    painted
}

/// The root tree of one commit, walked the way `do_traverse()` pends it
/// (list-objects.c:397-404): with `NOT_USER_GIVEN` set and an empty path.
fn collect_commit_objects(trav: &mut Traversal<'_>, commit: ObjectId) -> Result<(), ExitCode> {
    let Some(tree) = commit_tree(trav.repo, commit) else {
        return Ok(());
    };
    process_tree(trav, tree, &mut Vec::new(), b"", true)
}

/// git's `show_object()` callback (builtin/rev-list.c:366, 379) as far as the
/// listing goes: `finish_object()` first asks whether the object exists, and a
/// missing one goes to `finish_object__ma()` instead of being listed.
fn show_object(
    trav: &mut Traversal<'_>,
    id: ObjectId,
    name: &[u8],
    kind: gix::object::Kind,
    exists: bool,
) -> Result<(), ExitCode> {
    if !exists {
        return match note_missing(trav.repo, id, name, kind, &mut trav.absent, trav.missing) {
            Some(code) => Err(code),
            None => Ok(()),
        };
    }
    trav.lines.push((id, name.to_vec()));
    Ok(())
}

/// `process_tag()` (list-objects.c:221).
fn process_tag(trav: &mut Traversal<'_>, id: ObjectId, name: &[u8], not_user_given: bool) -> Result<(), ExitCode> {
    let r = list_objects_filter::filter_object(
        trav.repo,
        trav.filter.as_mut(),
        not_user_given,
        Situation::Tag,
        id,
        b"",
        b"",
        &mut trav.revisit,
    );
    if r & LOFR_MARK_SEEN != 0 {
        trav.seen.insert(id);
    }
    if r & LOFR_DO_SHOW != 0 {
        show_object(trav, id, name, gix::object::Kind::Tag, true)?;
    }
    Ok(())
}

/// `process_blob()` (list-objects.c:51). The filter runs *before* the show
/// callback, and only the callback looks the object up — so a `blob:none` walk
/// never touches a blob at all, which is what lets it list a partial clone whose
/// blobs are not there.
fn process_blob(
    trav: &mut Traversal<'_>,
    id: ObjectId,
    path: &mut Vec<u8>,
    name: &[u8],
    not_user_given: bool,
) -> Result<(), ExitCode> {
    if trav.seen.contains(&id) {
        return Ok(());
    }
    let pathlen = path.len();
    path.extend_from_slice(name);
    let r = list_objects_filter::filter_object(
        trav.repo,
        trav.filter.as_mut(),
        not_user_given,
        Situation::Blob,
        id,
        path,
        &path[pathlen..],
        &mut trav.revisit,
    );
    if r & LOFR_MARK_SEEN != 0 {
        trav.seen.insert(id);
    }
    let shown = match r & LOFR_DO_SHOW != 0 {
        true => {
            // `finish_object()` asks `odb_read_object_info_extended()` with no `object_info`, which
            // finds the object without reading it, and with no flags, so a miss gets the second read
            // (builtin/rev-list.c:385-396, odb.c:571-584).
            let exists = trav.repo.objects.contains_recheck(&id);
            show_object(trav, id, path, gix::object::Kind::Blob, exists)
        }
        false => Ok(()),
    };
    path.truncate(pathlen);
    shown
}

/// `process_tree()` (list-objects.c:149): offer the tree to the filter as
/// `LOFS_BEGIN_TREE`, walk its entries unless the filter said `LOFR_SKIP_TREE`,
/// then offer it again as `LOFS_END_TREE`. `base` is the path of the tree being
/// walked into, `/`-terminated when non-empty, and is restored on return.
///
/// A tree the repository lacks is `die("bad tree object %s")` unless `--missing`
/// asked otherwise. Otherwise the filter still decides whether the tree is shown,
/// and showing it reports it missing through [`note_missing`].
fn process_tree(
    trav: &mut Traversal<'_>,
    id: ObjectId,
    base: &mut Vec<u8>,
    name: &[u8],
    not_user_given: bool,
) -> Result<(), ExitCode> {
    if trav.seen.contains(&id) {
        return Ok(());
    }
    // `repo_parse_tree_gently(tree, 1)` reads the tree once (tree.c:185-204): its
    // `odb_read_object()` dies on a tree only a pack that gave up on it holds (odb.c:597-603), and
    // the listing written so far is flushed on the way out, which the walk's caller does for this
    // port; a tree that is missing is a quiet failure, an object of another type an error.
    // The entries are collected first so the tree borrow ends before recursing.
    let entries: Option<Vec<(ObjectId, Vec<u8>, gix::object::tree::EntryMode)>> =
        match gix::odb::store::find::with_corrupt_reads_as_errors(|| trav.repo.find_object(id)) {
            Err(err) => match super::fsck::corrupt_packed_message(&err) {
                Some(msg) => return Err(fatal(&msg)),
                None => None,
            },
            Ok(object) if object.kind != gix::object::Kind::Tree => {
                eprintln!("error: Object {id} not a tree");
                None
            }
            Ok(object) => Some(
                object
                    .into_tree()
                    .iter()
                    .filter_map(|e| e.ok())
                    .map(|e| (e.object_id(), e.filename().to_vec(), e.mode()))
                    .collect(),
            ),
        };
    let failed_parse = entries.is_none();
    let baselen = base.len();
    base.extend_from_slice(name);
    // ```c
    // if (failed_parse) {
    //         ...
    //         if (!revs->do_not_die_on_missing_objects)
    //                 die("bad tree object %s", oid_to_hex(&obj->oid));
    // }
    // ```
    //
    // (list-objects.c:173-187.) `cmd_rev_list()` sets
    // `do_not_die_on_missing_objects` for every `--missing=` action but `error`,
    // so only the default dies here — in `process_tree()`'s own words, not
    // `finish_object__ma()`'s. A promisor tree `--exclude-promisor-objects`
    // pre-filters never gets this far: it is already in `seen`.
    if failed_parse && trav.missing == Missing::Error {
        return Err(fatal(&format!("bad tree object {id}")));
    }

    let r = list_objects_filter::filter_object(
        trav.repo,
        trav.filter.as_mut(),
        not_user_given,
        Situation::BeginTree,
        id,
        base,
        &base[baselen..],
        &mut trav.revisit,
    );
    if r & LOFR_MARK_SEEN != 0 {
        trav.seen.insert(id);
    }
    if r & LOFR_DO_SHOW != 0 {
        show_object(trav, id, base, gix::object::Kind::Tree, !failed_parse)?;
    }
    if !base.is_empty() {
        base.push(b'/');
    }

    if r & LOFR_SKIP_TREE == 0 {
        if let Some(entries) = entries {
            process_tree_contents(trav, &entries, base)?;
        }
    }

    let r = list_objects_filter::filter_object(
        trav.repo,
        trav.filter.as_mut(),
        not_user_given,
        Situation::EndTree,
        id,
        base,
        &base[baselen..],
        &mut trav.revisit,
    );
    if r & LOFR_MARK_SEEN != 0 {
        trav.seen.insert(id);
    }
    if r & LOFR_DO_SHOW != 0 {
        show_object(trav, id, base, gix::object::Kind::Tree, !failed_parse)?;
    }
    base.truncate(baselen);
    Ok(())
}

/// `process_tree_contents()` (list-objects.c:100): every entry the pathspecs
/// admit, subtrees recursed into where they stand, gitlinks skipped because
/// their commit lives in another repository. Everything reached here carries
/// `NOT_USER_GIVEN`.
fn process_tree_contents(
    trav: &mut Traversal<'_>,
    entries: &[(ObjectId, Vec<u8>, gix::object::tree::EntryMode)],
    base: &mut Vec<u8>,
) -> Result<(), ExitCode> {
    for (id, filename, mode) in entries {
        let is_tree = mode.is_tree();
        if trav.pathspecs.is_some() {
            let baselen = base.len();
            base.extend_from_slice(filename);
            let interesting = entry_interesting(base, is_tree, trav.pathspecs);
            base.truncate(baselen);
            if !interesting {
                continue;
            }
        }
        if trav.filter.is_some() && !mode.is_commit() {
            trav.not_user_given.insert(*id);
        }
        if is_tree {
            process_tree(trav, *id, base, filename, true)?;
        } else if mode.is_commit() {
            // ignore gitlink
        } else {
            process_blob(trav, *id, base, filename, true)?;
        }
    }
    Ok(())
}

/// The tree a commit points at, or `None` if the object is missing or is not a
/// commit. Never panics: gix's `into_commit` would, and a panic reads as a crash.
fn commit_tree(repo: &gix::Repository, id: ObjectId) -> Option<ObjectId> {
    let Ok(object) = repo.find_object(id) else {
        return super::log::graph_only_tree(repo, id);
    };
    if object.kind != gix::object::Kind::Commit {
        return None;
    }
    Some(object.into_commit().tree_id().ok()?.detach())
}

/// `rev_compare_tree()` for the shared simplification passes, over rev-list's own
/// tree comparison so there is one pathspec engine in play and not two.
pub(super) struct PathDiff<'a> {
    pub(super) repo: &'a gix::Repository,
    pub(super) specs: &'a mut super::log::PathspecMatcher,
    /// The decorations `--simplify-by-decoration` asks about, if it was given.
    pub(super) decorations: Option<&'a super::log::Decorations>,
    /// `revs->prune_data.nr != 0`.
    pub(super) pathspec: bool,
}

impl super::simplify::TreeDiff for PathDiff<'_> {
    fn differs(&mut self, commit: ObjectId, parent: Option<ObjectId>) -> Result<bool> {
        // `rev_compare_tree()` (revision.c:789-805): a decorated commit differs from
        // every parent and an undecorated one, with no pathspec, from none. A root
        // goes through `rev_same_tree_as_empty()` instead, which never asks.
        if let (Some(decorations), Some(_)) = (self.decorations, parent) {
            if decorations.decorates(&commit) {
                return Ok(true);
            }
            if !self.pathspec {
                return Ok(false);
            }
        }
        let Some(tree) = commit_tree(self.repo, commit) else {
            return Ok(false);
        };
        let parent_tree = parent.and_then(|id| commit_tree(self.repo, id));
        diff_touches_path(self.repo, parent_tree, tree, self.specs)
    }
}

/// The `REV_TREE_NEW` arm of `try_to_simplify_commit()` (revision.c):
///
/// ```c
/// case REV_TREE_NEW:
///         if (revs->remove_empty_trees &&
///             rev_same_tree_as_empty(revs, p)) {
///                 /* We are adding all the specified paths from this parent, so
///                  * the history beyond this parent is not interesting. Remove
///                  * its parents (they are grandparents for us). IOW, we pretend
///                  * this parent is a "root" commit. */
///                 p->parents = NULL;
///         }
/// ```
///
/// Returns every parent that is turned into a root that way. A parent that
/// *differs* from its child over the pathspec while carrying nothing the pathspec
/// matches can only differ by additions, which is exactly `REV_TREE_NEW` — so the
/// two-sided test here is the same decision, expressed with the tree comparison
/// this file already has.
///
/// The parent loop reproduces the shape of the C one, because which parents are
/// reached is part of the answer: `--first-parent` breaks at the second parent,
/// `!revs->dense` returns before a single-parent commit is compared at all, and a
/// TREESAME relevant parent ends the loop with a `return` while
/// `revs->simplify_history` is on (`--full-history` clears it and the loop runs on).
fn empty_tree_roots(
    repo: &gix::Repository,
    commits: &[ObjectId],
    parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
    first_parent: bool,
    dense: bool,
    simplify_history: bool,
    specs: &mut super::log::PathspecMatcher,
) -> Result<HashSet<ObjectId>> {
    let walked: HashSet<ObjectId> = commits.iter().copied().collect();
    let mut roots: HashSet<ObjectId> = HashSet::new();
    for id in commits {
        let Some(tree) = commit_tree(repo, *id) else { continue };
        let parents = parents_of.get(id).map(Vec::as_slice).unwrap_or(&[]);
        // `if (!commit->parents) { … return; }` — a root has nothing to cut.
        if parents.is_empty() {
            continue;
        }
        // `if (!revs->dense && !commit->parents->next) return;`
        if !dense && parents.len() == 1 {
            continue;
        }
        let considered = if first_parent { &parents[..1] } else { parents };
        for p in considered {
            let parent_tree = commit_tree(repo, *p);
            if !diff_touches_path(repo, parent_tree, tree, specs)? {
                // REV_TREE_SAME. `relevant_commit(p)` is the walked set here, as
                // it is for [`treesame_parent`].
                if simplify_history && walked.contains(p) {
                    break;
                }
                continue;
            }
            match parent_tree {
                // `rev_same_tree_as_empty(revs, p)`: the parent against the empty
                // tree, under the same pathspec.
                Some(pt) if diff_touches_path(repo, None, pt, specs)? => {}
                _ => {
                    roots.insert(*p);
                }
            }
        }
    }
    Ok(roots)
}

/// git's TREESAME test for one commit under a path limit.
///
/// `None` means the commit differs from every parent considered and is shown.
/// `Some(parent)` means it is TREESAME and simplified away, naming the first
/// *relevant* parent it matched — the one `try_to_simplify_commit` collapses the
/// commit's parent list onto. `Some(None)` is a commit with no such parent: a
/// root whose tree holds no matching path, or one TREESAME only to a parent the
/// walk never visited.
///
/// A single-parent commit is TREESAME iff it does not differ from its parent for
/// the paths; a merge iff it does not differ from at least one parent, which is
/// git's default merge simplification. `--first-parent` limits a merge to its
/// first parent. This decides the shown set; it does not reproduce git's
/// traversal pruning, which only diverges for merges limited to a path that names
/// a real tracked file.
fn treesame_parent(
    repo: &gix::Repository,
    commit: ObjectId,
    parents: &[ObjectId],
    first_parent: bool,
    specs: &mut super::log::PathspecMatcher,
    walked: &HashMap<ObjectId, Vec<ObjectId>>,
    show_pulls: bool,
) -> Result<Option<Option<ObjectId>>> {
    let Some(tree) = commit_tree(repo, commit) else {
        return Ok(Some(None));
    };
    if parents.is_empty() {
        return Ok(match diff_touches_path(repo, None, tree, specs)? {
            true => None,
            false => Some(None),
        });
    }
    let considered = if first_parent { &parents[..1] } else { parents };
    let mut same: Option<Option<ObjectId>> = None;
    for (nth, parent) in considered.iter().enumerate() {
        let parent_tree = commit_tree(repo, *parent);
        if diff_touches_path(repo, parent_tree, tree, specs)? {
            continue;
        }
        // A parent outside the walk is UNINTERESTING, and `relevant_commit`
        // refuses to simplify onto one, so keep looking for a relevant match.
        if walked.contains_key(parent) {
            // `if (!revs->show_pulls || !nth_parent) commit->object.flags |=
            // TREESAME;`: matching a *later* parent makes this merge a diversion,
            // which `--show-pulls` keeps.
            if show_pulls && nth > 0 {
                return Ok(None);
            }
            return Ok(Some(Some(*parent)));
        }
        same = Some(None);
    }
    Ok(same)
}

/// Whether the diff turning `old_tree` (empty when `None`) into `new_tree` touches
/// any of `pathspecs`. Rename tracking is off so a rename shows as a deletion and
/// an addition, letting either endpoint's path match.
fn diff_touches_path(
    repo: &gix::Repository,
    old_tree: Option<ObjectId>,
    new_tree: ObjectId,
    specs: &mut super::log::PathspecMatcher,
) -> Result<bool> {
    let Some(new) = tree_object(repo, new_tree) else {
        return Ok(false);
    };
    let old = old_tree
        .and_then(|id| tree_object(repo, id))
        .unwrap_or_else(|| repo.empty_tree());

    // The diff has to be RECURSIVE for the pathspec to see real file paths: a
    // tree-level walk reports `src` where the change is `src/gen/table.rs`, and
    // `:(exclude)src/gen` then fails to exclude anything, because `src` itself is
    // not what the spec names. `diff_tree_to_tree` is the same file-granular diff
    // `log` decides TREESAME with, so the two can never disagree.
    let changes = repo
        .diff_tree_to_tree(Some(&old), Some(&new), gix::diff::Options::default())
        .map_err(|e| anyhow!("{e}"))?;

    Ok(changes
        .iter()
        .filter(|c| !super::log::change_is_tree(c))
        .any(|c| specs.matches(super::log::change_path(c))))
}

/// The entries of a tree object, or `None` if it is missing or not a tree.
fn tree_object(repo: &gix::Repository, id: ObjectId) -> Option<gix::Tree<'_>> {
    let object = repo.find_object(id).ok()?;
    if object.kind != gix::object::Kind::Tree {
        return None;
    }
    Some(object.into_tree())
}

/// Record `tree` and everything under it as already-emitted, without listing it.
fn mark_tree_seen(repo: &gix::Repository, tree: ObjectId, seen: &mut HashSet<ObjectId>) {
    if !seen.insert(tree) {
        return;
    }
    let Some(object) = tree_object(repo, tree) else {
        return;
    };
    for entry in object.iter() {
        let Ok(entry) = entry else { return };
        if entry.mode().is_commit() {
            continue;
        }
        let id = entry.object_id();
        if entry.mode().is_tree() {
            mark_tree_seen(repo, id, seen);
        } else {
            seen.insert(id);
        }
    }
}

/// git's `missing_objects_map_entry`: one object the walk could not read, with
/// the two fields `--missing=print-info` renders beside its id.
///
/// ```c
/// struct missing_objects_map_entry {
///         struct oidmap_entry entry;
///         char *path;
///         unsigned type;
/// };
/// ```
///
/// (builtin/rev-list.c:90-94.) `path` is the name `show_object()` was called
/// with, and is empty for an object reached through no path at all — a root
/// tree, or a tip named on the command line — which is git's `NULL`. `type` is
/// `obj->type`, and git's `0` (nothing has looked the object up) is [`None`]
/// here; `print_missing_object` prints neither field when it is unset.
struct MissingObject {
    id: ObjectId,
    path: Vec<u8>,
    kind: Option<gix::object::Kind>,
}

/// One line of the missing-object section, as git's `print_missing_object()`.
///
/// ```c
/// if (line_term)
///         printf("?%s", oid_to_hex(&entry->entry.oid));
/// else
///         printf("%s%cmissing=yes", oid_to_hex(&entry->entry.oid), info_term);
///
/// if (!print_missing_info) {
///         putchar(line_term);
///         return;
/// }
///
/// if (entry->path && *entry->path) {
///         strbuf_addf(&sb, "%cpath=", info_term);
///         if (line_term) {
///                 quote_path(entry->path, NULL, &path, QUOTE_PATH_QUOTE_SP);
///                 strbuf_addbuf(&sb, &path);
///         } else {
///                 strbuf_addstr(&sb, entry->path);
///         }
/// }
/// if (entry->type)
///         strbuf_addf(&sb, "%ctype=%s", info_term, type_name(entry->type));
/// ```
///
/// (builtin/rev-list.c:154-190.) Only the `line_term` half is reachable here:
/// the `-z` that clears both terminators is `rev-list`'s own option and this
/// port does not carry it, so the separator is a space and every line ends in a
/// newline. An empty `path` prints no `path=` field at all — git's
/// `entry->path && *entry->path` — which is what a root tree or a tip named on
/// the command line leaves behind.
fn print_missing_object(
    entry: &MissingObject,
    print_missing_info: bool,
    nul_term: bool,
    missing_only: bool,
) -> Vec<u8> {
    // `if (line_term) printf("?%s", …); else printf("%s%cmissing=yes", …, info_term);`
    // (builtin/rev-list.c:165-176): `-z` has no room for a `?` prefix, so the
    // fact becomes a NUL-introduced field, and the path is written raw rather
    // than through `quote_path()` (lines 183-195). Under `--missing-only` (2.56)
    // every line is a missing object, so the `?` is dropped and the bare id is
    // what a script reads; `-z` keeps its `missing=yes` field.
    let (info_term, mut out) = match nul_term {
        true => (0u8, format!("{}\0missing=yes", entry.id).into_bytes()),
        false if missing_only => (b' ', entry.id.to_string().into_bytes()),
        false => (b' ', format!("?{}", entry.id).into_bytes()),
    };
    if !print_missing_info {
        out.push(if nul_term { 0 } else { b'\n' });
        return out;
    }
    if !entry.path.is_empty() {
        out.push(info_term);
        out.extend_from_slice(b"path=");
        match nul_term {
            true => out.extend_from_slice(&entry.path),
            false => out.extend_from_slice(&quote_path_sp(&entry.path)),
        }
    }
    if let Some(kind) = entry.kind {
        out.push(info_term);
        out.extend_from_slice(b"type=");
        out.extend_from_slice(kind.as_bytes());
    }
    out.push(if nul_term { 0 } else { b'\n' });
    out
}

/// `quote_path(in, NULL, out, QUOTE_PATH_QUOTE_SP)` (quote.c:350-372).
///
/// A `NULL` prefix leaves `relative_path()` returning the path unchanged, so the
/// only thing the flag adds over ordinary `write_name_quoted()` output is the
/// double-quote pair a path containing a space gets even when nothing in it
/// needs escaping — git wraps it itself and passes `CQUOTE_NODQ` so the escaper
/// does not add a second pair.
fn quote_path_sp(path: &[u8]) -> Vec<u8> {
    if !path.contains(&b' ') {
        return crate::quote::quoted_name_bytes(path);
    }
    let mut out = vec![b'"'];
    crate::quote::cq_body(path, &mut out);
    out.push(b'"');
    out
}

/// What stands on stdout when `finish_object__ma()` dies part-way through the
/// object listing.
///
/// `traverse_commit_list()` prints as it goes — every commit, then (or, under
/// `--in-commit-order`, alongside each commit) its trees and blobs — so the
/// listing up to the missing object has already been written when the `die()`
/// fires. A summary (`--count`, `--disk-usage`, `--quiet`) is printed only once
/// the walk ends, so it never is.
fn print_before_die(out: &[u8], summary: bool) -> Result<()> {
    if summary {
        return Ok(());
    }
    let mut sink = crate::cstdio::block();
    sink.write_all(out)?;
    sink.flush()?;
    Ok(())
}

/// git's `finish_object__ma`: record or reject an object the repository lacks.
/// `Some(code)` means the walk must stop with that exit code.
fn note_missing(
    repo: &gix::Repository,
    id: ObjectId,
    path: &[u8],
    kind: gix::object::Kind,
    absent: &mut Vec<MissingObject>,
    missing: Missing,
) -> Option<ExitCode> {
    match missing {
        Missing::Error => Some(fatal(&format!("missing {kind} object '{id}'"))),
        Missing::AllowAny => None,
        // ```c
        // case MA_PRINT:
        // case MA_PRINT_INFO:
        //         add_missing_object_entry(&obj->oid, name, obj->type);
        //         return;
        // ```
        //
        // (builtin/rev-list.c:210-213.) One arm for both: the two actions record
        // the same entry and differ only where it is printed.
        Missing::Print | Missing::PrintInfo => {
            // `add_missing_object_entry()` returns early on an id the map already
            // holds, so the first path and type an object was seen under are the
            // ones reported.
            if !absent.iter().any(|entry| entry.id == id) {
                absent.push(MissingObject {
                    id,
                    path: path.to_vec(),
                    kind: Some(kind),
                });
            }
            None
        }
        // ```c
        // case MA_ALLOW_PROMISOR:
        //         if (is_promisor_object(the_repository, &obj->oid))
        //                 return;
        //         die("unexpected missing %s object '%s'", …);
        // ```
        //
        // (`finish_object__ma()`, builtin/rev-list.c:215-220.)
        Missing::AllowPromisor => match promisor_objects(repo).contains(&id) {
            true => None,
            false => Some(fatal(&format!("unexpected missing {kind} object '{id}'"))),
        },
    }
}

/// `is_promisor_object()` (packfile.c): every object a `.promisor` pack holds,
/// plus every object those reference — which is what makes a blob the pack's
/// trees point at "promised" even though it was never sent.
///
/// git builds the set once per process and keeps it; so does this, because the
/// walk asks about one object at a time.
pub(super) fn promisor_objects(repo: &gix::Repository) -> &'static HashSet<ObjectId> {
    static SET: std::sync::OnceLock<HashSet<ObjectId>> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        let mut set = promisor_pack_objects(repo);
        // `add_promisor_object()` walks each packed object and adds what it
        // names: a tree's entries, a commit's tree and parents, a tag's target.
        for id in set.clone() {
            let Ok(object) = repo.find_object(id) else { continue };
            match object.kind {
                gix::object::Kind::Tree => {
                    if let Ok(tree) = object.try_into_tree() {
                        if let Ok(iter) = tree.decode() {
                            set.extend(iter.entries.iter().map(|e| e.oid.to_owned()));
                        }
                    }
                }
                gix::object::Kind::Commit => {
                    if let Ok(commit) = object.try_into_commit() {
                        if let Ok(decoded) = commit.decode() {
                            set.insert(decoded.tree());
                            set.extend(decoded.parents());
                        }
                    }
                }
                gix::object::Kind::Tag => {
                    if let Ok(tag) = object.try_into_tag() {
                        if let Ok(target) = tag.target_id() {
                            set.insert(target.detach());
                        }
                    }
                }
                gix::object::Kind::Blob => {}
            }
        }
        set
    })
}

/// `repo_has_promisor_remote()` (promisor-remote.c:222-225), which is
/// `promisor_remote_init()` (:166-189) having found one: a `remote.<name>.promisor`
/// that is true, a `remote.<name>.partialclonefilter` at all — the filter alone
/// creates the entry (:146-160) — or the remote `extensions.partialClone` names.
/// A name beginning with `/` is refused (`promisor_remote_new()`, :74-78).
pub(super) fn has_promisor_remote(repo: &gix::Repository) -> bool {
    let snapshot = repo.config_snapshot();
    if let Some(sections) = snapshot.plumbing().sections_by_name("remote") {
        for section in sections {
            let Some(name) = section.header().subsection_name() else { continue };
            if name.starts_with(b"/") {
                continue;
            }
            if section.value("partialclonefilter").is_some() {
                return true;
            }
            let promisor = section
                .value("promisor")
                .and_then(|v| gix::config::Boolean::try_from(v.as_ref() as &gix::bstr::BStr).ok())
                .is_some_and(|b| b.0);
            if promisor {
                return true;
            }
        }
    }
    snapshot.string("extensions.partialClone").is_some()
}

/// Every object this repository's packs hold — git's `has_object_pack()` asked in
/// bulk, which is what `--unpacked` filters on.
pub(super) fn packed_objects(repo: &gix::Repository) -> HashSet<ObjectId> {
    pack_objects(repo, None)
}

/// The objects held by every pack with a `.promisor` file beside it — git's
/// `FOR_EACH_OBJECT_PROMISOR_ONLY` enumeration.
pub(super) fn promisor_pack_objects(repo: &gix::Repository) -> HashSet<ObjectId> {
    pack_objects(repo, Some("promisor"))
}

/// The objects held by every pack with a `.keep` file beside it — what
/// `has_object_kept_pack(…, KEPT_PACK_ON_DISK)` answers for.
pub(super) fn kept_pack_objects(repo: &gix::Repository) -> HashSet<ObjectId> {
    pack_objects(repo, Some("keep"))
}

/// The ids in this repository's packs — only those of packs with a `<sidecar>`
/// file beside the `.idx` (`.promisor`, `.keep`) when one is named.
fn pack_objects(repo: &gix::Repository, sidecar: Option<&str>) -> HashSet<ObjectId> {
    let mut set = HashSet::new();
    let store = repo.objects.store_ref();
    for dir in std::iter::once(store.path().to_path_buf())
        .chain(store.alternate_db_paths().ok().into_iter().flatten())
    {
        let Ok(entries) = std::fs::read_dir(dir.join("pack")) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("idx")
                || sidecar.is_some_and(|ext| !path.with_extension(ext).exists())
            {
                continue;
            }
            let Ok(index) = gix::odb::pack::index::File::at(&path, repo.object_hash()) else {
                continue;
            };
            set.extend(index.iter().map(|entry| entry.oid));
        }
    }
    set
}

/// git's `tree_entry_interesting`: an entry is listed when a pathspec names it or
/// an ancestor of it, and a tree is also listed when a pathspec could match
/// something underneath it, because the walk has to descend to reach that.
fn entry_interesting(
    path: &[u8],
    is_tree: bool,
    specs: Option<&super::log::PathspecMatcher>,
) -> bool {
    let Some(specs) = specs else { return true };
    if is_tree {
        specs.may_contain_match(path)
    } else {
        specs.matches(path)
    }
}

/// git's `get_object_disk_usage`: the bytes the object occupies in the object
/// database — the loose file's size, or the packed entry's length.
///
/// `None` means the object could not be located at all, which git reports as
/// "unable to get disk usage of <oid>".
fn object_disk_size(repo: &gix::Repository, id: ObjectId) -> Option<u64> {
    let hex = id.to_string();
    let store = repo.objects.store_ref();
    for dir in std::iter::once(store.path().to_path_buf())
        .chain(store.alternate_db_paths().ok().into_iter().flatten())
    {
        // `do_oid_object_info_extended()` asks `find_pack_entry()` first and only
        // falls back to `loose_object_info()` when no pack has the object
        // (object-file.c). `repack` without `-d` leaves the loose copies behind,
        // so an object can be both — and the packed entry is the one git measures.
        if let Some(size) = packed_entry_size(&dir.join("pack"), id) {
            return Some(size);
        }
        let loose = dir.join(&hex[..2]).join(&hex[2..]);
        if let Ok(md) = std::fs::metadata(&loose) {
            return Some(md.len());
        }
    }
    None
}

/// The length of `id`'s entry inside a pack: the gap to the next entry in
/// offset order, which is what git's reverse index computes.
fn packed_entry_size(pack_dir: &std::path::Path, id: ObjectId) -> Option<u64> {
    // `sort_pack()` (packfile.c) puts local packs first and, among them, the
    // youngest first — "younger packs tend to contain more recent objects" — and
    // `find_pack_entry()` takes the first hit, so two packs holding the same
    // object are not interchangeable.
    let mut indexes: Vec<(std::time::SystemTime, std::path::PathBuf)> = std::fs::read_dir(pack_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("idx"))
        .map(|path| {
            let mtime = std::fs::metadata(&path)
                .and_then(|md| md.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (mtime, path)
        })
        .collect();
    indexes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path) in indexes {
        let Ok(index) = gix::odb::pack::index::File::at(&path, id.kind()) else {
            continue;
        };
        let Some(entry_index) = index.lookup(id.as_ref()) else {
            continue;
        };
        let offset = index.pack_offset_at_index(entry_index);
        // Every entry's offset, so the next one after `offset` bounds this entry.
        let mut next = None;
        for other in 0..index.num_objects() {
            let candidate = index.pack_offset_at_index(other);
            if candidate > offset && next.is_none_or(|n| candidate < n) {
                next = Some(candidate);
            }
        }
        let end = match next {
            Some(n) => n,
            // The last entry runs to the pack trailer, which is one hash long.
            None => {
                let pack = path.with_extension("pack");
                std::fs::metadata(pack).ok()?.len() - id.kind().len_in_bytes() as u64
            }
        };
        return Some(end - offset);
    }
    None
}

/// Print the `error()` lines an object read printed while they were held.
fn print_lines(lines: Vec<String>) {
    for line in lines {
        eprintln!("{line}");
    }
}
