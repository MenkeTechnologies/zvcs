//! `git fast-export` — dump revisions in the `git fast-import` stream format.
//!
//! Backed entirely by the vendored gitoxide (`src/ported`). The commit order is
//! stock git's `rev-list --topo-order --reverse`, produced by
//! `gix_traverse::commit::topo` (a port of git's `sort_in_topological_order`);
//! the per-commit ref label is git's `--source` decoration, propagated over a
//! commit-date-ordered walk exactly as `add_parents_to_list` does it. Both of
//! those break ties by the order `revs->pending` was filled in, so that order is
//! preserved rather than sorted, and the topo seed is reversed to stand in for
//! the `prio_queue_reverse` gix's queue does not do. The
//! tree-vs-tree walk is implemented here rather than through
//! `gix::Repository::diff_tree_to_tree` so the change order matches git's
//! recursive `diff_tree_oid` emission order, which the blob export order depends
//! on; the `M`/`D` lines are then re-sorted with git's own `depth_first`
//! comparator, as `show_filemodify` does.
//!
//! ### Argument handling
//!
//! git processes a `fast-export` command line in a fixed order, and the exit code
//! depends on which stage rejects it. The order is *not* argv order: `cmd_
//! fast_export` runs its own `parse_options` to completion before `setup_revisions`
//! ever sees argv, so every option fast-export owns is diagnosed ahead of every
//! rev-list option, diff option and revision argument, wherever they sit relative
//! to one another. This module reproduces the stages:
//!
//! 1. no arguments at all → the option usage on stderr, exit 129
//! 2. `parse_options` sweeps the whole command line for fast-export's own table
//!    (`--signed-tags`, `--signed-commits`, `--tag-of-filtered-object`,
//!    `--reencode`, `--progress`, `--anonymize`, `--export-marks`, …). A bad value
//!    is its callback's own `error: <msg>` line — no option list behind it — and
//!    exit 129. `PARSE_OPT_KEEP_UNKNOWN_OPT` copies everything else through in
//!    order for stage 3, and `--` ends this sweep and is dropped, so an option
//!    behind the separator is never fast-export's to parse (nor is a `-h`).
//! 3. `setup_revisions` walks what survived, left to right, so here the *earlier*
//!    argument wins: `--max-count`/`--skip` die `fatal: '<v>': not an integer`
//!    (128), a malformed `-M`/`-C`/`-B` score is `error: …` (129), and a positional
//!    that resolves is a revision. One that does not ends revision parsing
//!    outright: it and every argument after it are pathspecs, checked by
//!    `verify_filename` — so a later `--max-count=1` is reported as a path
//!    beginning with `-`, not applied. A `^` that fails is `fatal: bad revision`,
//!    since it could only ever have been a revision.
//! 4. leftover/unknown arguments → the option usage on stderr, exit 129
//! 5. `--anonymize-map` without `--anonymize` → fatal, exit 128
//! 6. `--ancestry-path` with no negative revision → fatal, exit 128
//!
//! ### Covered (byte-identical stdout, exit code and marks file against stock git)
//!
//! * `fast-export --all`, `--branches`, `--tags`, `--remotes`, `--reflog`
//! * `<rev>...`, `<a>..<b>`, `<a>...<b>`, `^<rev>`, `--not`
//! * the `--not` flag word and its XOR. `--not` *toggles* `UNINTERESTING |
//!   BOTTOM` rather than setting it, and every later argument XORs its own
//!   contribution into the result: `^X` under `--not` is **positive**, a second
//!   `--not` cancels the first, `--all`/`--branches`/`--tags`/`--remotes`/
//!   `--reflog` become negative while it is in force, `A..B` swaps ends, and
//!   `A...B` shows its merge bases while hiding both endpoints
//! * command-line order and duplication in `revs->cmdline`: each pseudo-option is
//!   its own `handle_refs` pass, so `--tags --all` labels a commit `refs/tags/…`
//!   where `--all --tags` labels it `refs/heads/…`, and a ref two selectors both
//!   reach is filed twice — which is what makes an annotated tag's block appear
//!   once per entry (`tag_refs` is never sorted or deduplicated, and `handle_tag`
//!   has no already-emitted guard, so `--mark-tags` hands the second copy a fresh
//!   mark)
//! * `M`/`D` line order: git's `depth_first` (a common-prefix comparison where
//!   the longer name wins a tie), applied after the blob export, so blob marks
//!   still follow tree order while `C.a`, `C2`, `C3/x` and everything under a
//!   deleted `d/` all precede the plain `C` or the file that replaces `d`
//! * the source label a commit prints under: the dwimmed cmdline ref name when
//!   there is one, and otherwise the pending entry's name — the argument as
//!   typed minus any `^` — so a raw object id and a `--not ^main` both label
//!   their commits with the spec the user wrote
//! * git's sticky `UNINTERESTING`: a commit excluded once (`^rev`, the left side
//!   of a range, `--not`) stays excluded however many times it is named
//!   positively afterwards — by `--all`/`--branches`/`--tags`/`--remotes` picking
//!   up the ref it points at, or by a bare `fast-export main ^main`. The ref is
//!   still recorded and still gets its trailing `reset <ref>\nfrom <null-oid>`,
//!   because `get_tags_and_duplicates` skips on the command-line *entry's* flags
//!   rather than the object's
//! * blob / commit / `reset` / lightweight-tag / annotated-tag stanzas, including
//!   the trailing `reset` block (`extra_refs`, sorted-unique and walked
//!   backwards) and `tag` block (`tag_refs`, walked backwards in insertion
//!   order), with `from <null-oid>` for refs whose commit was excluded
//! * `--no-data`, `--data`, `--full-tree`, `--use-done-feature`,
//!   `--show-original-ids`, `--mark-tags`, `--progress=<n>`, `--export-marks=<file>`
//! * `--import-marks=<file>` / `--import-marks-if-exists=<file>` — pre-seed the
//!   mark table from a prior export: already-marked blobs and commits are not
//!   re-emitted (a tag always is — `handle_tag` never consults the mark table,
//!   and `export_marks` only writes commit marks anyway), the id counter
//!   continues past the highest imported mark, and
//!   `from :<mark>` links an incremental commit to its imported parent.
//!   `--import-marks` dies `could not open '<file>' for reading` (128) on a
//!   missing file; the `-if-exists` form treats it as empty
//! * `--reference-excluded-parents` — a parent outside the stream is named by raw
//!   object id (`from <oid>` / `merge <oid>`) instead of being dropped, and naming
//!   it changes two more things: the commit is diffed against that parent's tree
//!   rather than emitted as a root against the empty one, and a ref left on an
//!   excluded commit is `reset` to its object id instead of the null oid. Under
//!   `--anonymize` the `from` goes through `anonymize_oid` but the trailing `reset`
//!   does not, matching git
//! * `--refspec=<src>:<dst>` — renames exported ref labels/resets/tags through the
//!   exact and single-`*` wildcard forms; a ref matching no refspec passes through
//!   unchanged. A refspec with an empty source (`--refspec=:<ref>`) is a deletion: after the
//!   refs and tags it prints `reset <ref>` from the null id, once per such refspec (`handle_deletes()`)
//! * `--anonymize` with `--no-data`, `--show-original-ids`, or a gitlink entry —
//!   `original-oid` keeps git's real id, and hash-named object refs (`--no-data`
//!   blobs, gitlinks) use git's `anonymize_oid` sequential fake ids
//! * `--signed-tags=(verbatim|warn|warn-verbatim|warn-strip|strip|abort)`, applied
//!   to the last line of the (possibly anonymized) message that opens a signature
//!   block of any format, as `parse_signed_buffer()` finds it
//! * `--tag-of-filtered-object=(abort|drop|rewrite)`, `rewrite` moving a tag of a
//!   filtered commit to the ancestor the path limit kept (the same `rewrite_commit()`
//!   walk the trailing `reset`s use), or deleting its ref when none survives
//! * `--signed-commits=<mode>`: `verbatim`/`warn-verbatim` write each `gpgsig`
//!   and `gpgsig-sha256` header as a `gpgsig <hash> <format>` data block,
//!   `strip`/`warn-strip` drop them, and `abort` dies once the stanza's idents
//!   are out, as `handle_commit` does
//! * `--reencode=<mode>` on a commit with an `encoding` header: `yes` re-encodes
//!   the message to UTF-8 and drops the header (keeping both when the conversion
//!   fails), `no` writes an `encoding` line, `abort` dies before the stanza;
//!   `--anonymize` replaces the message and so never consults the mode
//! * `--anonymize`, and `--anonymize-map=<from>[:<to>]` seeding it: the seed
//!   table is consulted by every `anonymize_str()` caller — path and ref
//!   components, idents, object ids and tag messages — ahead of that caller.s own
//!   table, and a hit never advances the generated `<prefix><n>` counter
//! * rev-list limiting: `--max-count[=]<n>`, `-n[ ]<n>`, `-<n>`, `--skip[=]<n>`, `--no-merges`,
//!   `--merges`, `--first-parent`, `--topo-order`, `--date-order`, `--reverse`
//! * `--ancestry-path` (without a pathspec) — git's `limit_to_ancestry` over the
//!   walked list, keeping only the commits that descend from a bottom commit
//!   (every negative revision is one). A commit whose first parent is dropped
//!   that way is exported against the empty tree, and a ref left on a dropped
//!   commit takes the same trailing `reset` an excluded ref gets
//! * accepted no-ops (as in git for a pathspec-less export): `--full-history`,
//!   `--simplify-merges`, `--sparse`, `--dense`, `--boundary` (without negative
//!   revisions)
//! * the diffcore rename/copy detection family that `setup_revisions` forwards —
//!   `-M`/`-C` and their `--find-renames`/`--find-copies` long forms (with an
//!   optional `<n>`/`<n>%`/`<n>/<m>` score), plus `--find-copies-harder`,
//!   `--no-renames` and `--rename-empty`/`--no-rename-empty`. They run
//!   [`super::diffcore_rename`] — git's own `diffcore_rename()` — over each
//!   commit's change list, so a rename comes out as `R <old> <new>` and a copy as
//!   `C <old> <new>`, including `show_filemodify`'s rule that a source the same
//!   commit already rewrote falls back to a plain `M`. A malformed score is
//!   validated exactly as `diff_scoreopt_parse` does — the bare `error: invalid
//!   argument to find-renames` line, exit 129. `-B`/`--break-rewrites` is
//!   accepted and validated but does not drive `diffcore_break()`, and
//!   `--irreversible-delete`/`-D` only shortens a patch, which is never printed.
//! * path limiting: a plain pathspec — whether after `--` or bare, since for
//!   fast-export `--` only separates and never changes classification — filters
//!   the export to commits whose diff touches it, with git's default history
//!   simplification and parent rewriting so pruned parents and refs re-point at
//!   the nearest shown ancestor (or the null oid when none survives)
//! * integer flag values matched to git's own parsers: `--progress` accepts a
//!   base-0, k/m/g-suffixed, signed value and rejects the rest with a usage
//!   error; `--max-count`/`--skip` take a strict signed decimal (negative =
//!   "no limit" / "no skip") and die `not an integer` on garbage; `--reencode`
//!   accepts a `git_parse_maybe_bool` value or `abort`
//!
//! ### Honest limitations (bailed on with a precise message, never silently ignored)
//!
//! * `--ancestry-path` together with a pathspec — the option also clears
//!   `revs->simplify_history`, and the path limit here implements git's default
//!   simplification rather than the full-history one that leaves a TREESAME merge
//!   standing. `--ancestry-path=<commit>` is not recognised either: git adds that
//!   commit to the pending list under its own `ANCESTRY_PATH` flag and keeps the
//!   commit's ancestors as well, which the walk here does not model.
//! * `--boundary` (with negative revisions), and magic/glob pathspecs
//!   (`:(glob)`, `:!exclude`, `*.rs`), whose matcher this port does not
//!   reproduce.

use anyhow::{anyhow, bail, Result};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::io::Write;
use std::process::ExitCode;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;
use gix::objs::tree::{EntryKind, EntryMode};

use super::diffcore_rename;

/// git's `fast_export_usage` block, byte-for-byte, including the trailing blank
/// line. Printed to stderr for both "no arguments" and "leftover arguments".
const USAGE: &str = "\
usage: git fast-export [<options>] [<revision-range>] [[--] <path>...]

    --[no-]progress <n>   show progress after <n> objects
    --[no-]signed-tags <mode>
                          select handling of signed tags
    --[no-]signed-commits <mode>
                          select handling of signed commits
    --[no-]tag-of-filtered-object <mode>
                          select handling of tags that tag filtered objects
    --[no-]reencode <mode>
                          select handling of commit messages in an alternate encoding
    --[no-]export-marks <file>
                          dump marks to this file
    --[no-]import-marks <file>
                          import marks from this file
    --[no-]import-marks-if-exists <file>
                          import marks from this file if it exists
    --[no-]fake-missing-tagger
                          fake a tagger when tags lack one
    --[no-]full-tree      output full tree for each commit
    --[no-]use-done-feature
                          use the done feature to terminate the stream
    --no-data             skip output of blob data
    --data                opposite of --no-data
    --[no-]refspec <refspec>
                          apply refspec to exported refs
    --[no-]anonymize      anonymize output
    --anonymize-map <from:to>
                          convert <from> to <to> in anonymized output
    --[no-]reference-excluded-parents
                          reference parents which are not in fast-export stream by object id
    --[no-]show-original-ids
                          show original object ids of blobs/commits
    --[no-]mark-tags      label tags with mark ids

";

/// git's `usage_with_options`: the option list on stderr, exit 129.
fn usage_exit() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// git's `error()` followed by an option-parsing failure: a single `error: <msg>`
/// line on stderr (no option list) and exit 129. This is what `diff_scoreopt_parse`
/// reaching a bad rename/copy/break score produces.
fn usage_error(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::from(129)
}

/// The value of one of fast-export's ten value-taking options, in either of the
/// two spellings `parse_long_opt()` accepts.
///
/// ```c
/// static enum parse_opt_result get_arg(struct parse_opt_ctx_t *p, ...)
/// {
///         if (p->opt) {
///                 *arg = p->opt;
///                 p->opt = NULL;
///         } ...
///         } else if (p->argc > 1) {
///                 p->argc--;
///                 *arg = *++p->argv;
///         } else
///                 return error(_("%s requires a value"), optname(opt, flags));
/// ```
/// (parse-options.c:47-62)
///
/// `glued` is `p->opt`, the tail of a `--<name>=<value>` token, and is used
/// as-is when present — including when it is empty, since `p->opt` is a non-NULL
/// pointer to a `\0` there. Otherwise the next argv slot is the value, whatever
/// it looks like: `get_arg()` reads `*++p->argv` without inspecting it, so
/// `--export-marks --anonymize` writes marks to a file called `--anonymize`.
///
/// Only when there is no next slot is this an error, and it is
/// `PARSE_OPT_ERROR`: one `error: option `<name>' requires a value` line on
/// stderr, **no usage block**, exit 129. Every entry in `cmd_fast_export`'s table
/// (builtin/fast-export.c:1323-1367) is long-only, so `optname()` always renders
/// the `option `<name>'` form and never `switch `<c>'`.
///
/// Before this existed the separated spelling was not recognised at all: the
/// option token fell through to `PARSE_OPT_KEEP_UNKNOWN_OPT`'s bucket and its
/// value became a revision argument, so `fast-export --progress 1 HEAD` died
/// `fatal: ambiguous argument '1'` where stock exported the history, and the
/// missing-value case surfaced as the leftover-argument usage block instead of
/// the `error:` line.
fn option_value(
    args: &[String],
    i: &mut usize,
    glued: Option<&str>,
    name: &str,
) -> Result<String> {
    match glued {
        Some(v) => Ok(v.to_string()),
        None => crate::parseopt::get_arg(args, i, crate::parseopt::OptName::Long(name))
            .map(str::to_string),
    }
}

/// git's `die()`: `fatal: <msg>` on stderr, exit 128.
fn fatal(msg: &str) -> ExitCode {
    eprintln!("fatal: {msg}");
    ExitCode::from(128)
}

/// A `die()` reached while the stream is already being produced.
///
/// git writes the stream as it goes, so everything emitted before the failure is
/// still on stdout when it exits; this port buffers, so the buffer is flushed
/// first to keep both streams byte-identical.
struct Fatal(String);

fn die_midstream(out: &[u8], f: &Fatal) -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(out);
    let _ = stdout.flush();
    fatal(&f.0)
}

/// How a signature found in a tag (or commit) is dealt with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignedMode {
    Verbatim,
    WarnVerbatim,
    WarnStrip,
    Strip,
    Abort,
}

impl SignedMode {
    /// git's `parse_sign_mode` (`gpg-interface.c`) as narrowed by fast-export's
    /// `parse_opt_sign_mode`, which additionally rejects the three
    /// `*-if-invalid` modes `parse_sign_mode` accepts — they are for signing, not
    /// exporting, so fast-export treats them as unknown like any other word.
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "verbatim" | "ignore" => SignedMode::Verbatim,
            "warn" | "warn-verbatim" => SignedMode::WarnVerbatim,
            "warn-strip" => SignedMode::WarnStrip,
            "strip" => SignedMode::Strip,
            "abort" => SignedMode::Abort,
            _ => return None,
        })
    }
}

/// `--tag-of-filtered-object`: what to do with a tag whose object was not exported.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FilteredTagMode {
    Abort,
    Drop,
    Rewrite,
}

/// `--reencode`: what to do with a commit carrying an `encoding` header.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReencodeMode {
    Yes,
    No,
    Abort,
}

/// The traversal order; git's `--topo-order` (fast-export's default) or `--date-order`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    Topo,
    Date,
}

/// Parsed command-line options for a single `fast-export` invocation.
struct Opts {
    no_data: bool,           // --no-data / --data: refer to blobs by hash
    full_tree: bool,         // --full-tree: `deleteall` plus the whole tree per commit
    use_done: bool,          // --use-done-feature: `feature done` header and `done` trailer
    show_original_ids: bool, // --show-original-ids: `original-oid <sha>` directives
    mark_tags: bool,         // --mark-tags: give annotated tags a mark too
    fake_missing_tagger: bool, // --fake-missing-tagger
    progress: Option<i64>,   // --progress=<n>: a `progress` line every <n> objects
    export_marks: Option<String>, // --export-marks=<file>
    signed_tags: SignedMode, // --signed-tags=<mode>
    signed_commits: SignedMode, // --signed-commits=<mode>
    filtered_tag: FilteredTagMode, // --tag-of-filtered-object=<mode>
    reencode: ReencodeMode,  // --reencode=<mode>
    anonymize: bool,         // --anonymize
    reference_excluded_parents: bool, // --reference-excluded-parents
    refspecs: Vec<BString>,  // --refspec=<refspec> (applied to exported ref names)
    /// `-M`/`-C`/`--find-renames`/`--find-copies` and friends, which
    /// `setup_revisions()` forwards into `diff_scoreopt_parse` and which
    /// `show_filemodify` then renders as `R`/`C` stanzas.
    rename: diffcore_rename::Options,
}

/// The tagger git invents for a tag object that has none, when asked to
/// (builtin/fast-export.c:921-923).
const FAKE_TAGGER: &str = "tagger Unspecified Tagger <unspecified-tagger> 0 +0000";

/// git's `null_oid()` as printed in a `reset` for an excluded commit.
const NULL_OID: &str = "0000000000000000000000000000000000000000";

/// `git fast-export` — see the module documentation for the covered surface.
pub fn fast_export(args: &[String]) -> Result<ExitCode> {
    // Dispatch passes the subcommand itself at index 0.
    let args = match args.first().map(String::as_str) {
        Some("fast-export") => &args[1..],
        _ => args,
    };

    // git: `if (argc == 1) usage_with_options(...)` — a bare `fast-export` is a
    // usage error, while any single option makes it a (possibly empty) export.
    if args.is_empty() {
        return Ok(usage_exit());
    }

    let mut opts = Opts {
        no_data: false,
        full_tree: false,
        use_done: false,
        show_original_ids: false,
        mark_tags: false,
        fake_missing_tagger: false,
        progress: None,
        export_marks: None,
        signed_tags: SignedMode::Abort,
        signed_commits: SignedMode::Strip,
        filtered_tag: FilteredTagMode::Abort,
        reencode: ReencodeMode::Abort,
        anonymize: false,
        reference_excluded_parents: false,
        refspecs: Vec::new(),
        rename: diffcore_rename::Options::default(),
    };

    // Revision selection, in command-line order so `--not` scopes correctly.
    //
    // `negate` is git's `flags` word carried across `setup_revisions`' sweep,
    // narrowed to the one bit fast-export cares about. `--not` *toggles* it
    // (`*flags ^= UNINTERESTING | BOTTOM`, revision.c:2907), so a second `--not`
    // turns negation back off, and every later argument — pseudo-option and
    // revision alike — is read through its current value.
    let mut negate = false;
    let mut use_reflog = false;
    let mut reflog_negated = false;
    let mut read_from_stdin = false;

    // rev-list limiting.
    let mut order = Order::Topo;
    let mut first_parent = false;
    let mut no_merges = false;
    let mut only_merges = false;
    let mut max_count: Option<usize> = None;
    let mut skip: usize = 0;
    let mut ancestry_path = false;
    let mut boundary = false;

    // Deferred diagnostics — git reports these only after the revision walk has
    // been set up, so the order of checks below has to match.
    let mut leftover = false;
    let mut anonymize_map: Vec<String> = Vec::new();
    // (path, if_exists): --import-marks dies on a missing file, --import-marks-if-exists is silent.
    let mut import_filename: Option<String> = None;
    let mut import_filename_if_exists: Option<String> = None;
    let mut refspecs: Vec<String> = Vec::new();
    let mut pathspecs: Vec<String> = Vec::new();

    // ---- Stage 1: git's `parse_options` over fast-export's own option table. ----
    // `cmd_fast_export` runs `parse_options(..., PARSE_OPT_KEEP_ARGV0 |
    // PARSE_OPT_KEEP_UNKNOWN_OPT)` to completion *before* `setup_revisions` ever
    // looks at argv, so this is a full left-to-right sweep of its own table and
    // nothing else: an option it owns reports its error here, ahead of anything a
    // later rev-list option, diff option or revision argument would have said.
    // Options it does not own — and every positional — are kept, in order, for
    // stage 2. `parse_options_step()` breaks on `--` and, with
    // `PARSE_OPT_KEEP_DASHDASH` unset, drops it, so a token behind the separator
    // is no longer fast-export's to parse and reaches `setup_revisions` verbatim.
    // The `-h` test lives inside that same loop, which is why a `-h` behind the
    // separator is not a help request either.
    let mut rest: Vec<&str> = Vec::new();
    let mut ai = 0usize;
    while ai < args.len() {
        let s = args[ai].as_str();
        // `parse_long_opt()` (parse-options.c:462-560) splits the token at the
        // first `=` and matches only the part in front of it, leaving the tail in
        // `p->opt` for `get_arg()`. Everything this table does not own is copied
        // through *verbatim*, `=<value>` included, so `name` is only ever used to
        // match — never to rebuild an argument for stage 2.
        let (name, glued) = match s.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v)),
            _ => (s, None),
        };
        // Step past the option token first, the way `parse_options_step()` does,
        // so `option_value()` reads the argument after it.
        ai += 1;
        match name {
            "--" => {
                rest.extend(args[ai..].iter().map(String::as_str));
                break;
            }

            // parse_options()'s own `-h`: the block on stdout, exit 0 — not
            // `usage_exit()`, whose stderr is reserved for rejections.
            // `--help-all` reaches the same renderer with USAGE_FULL, which this
            // table renders identically: it has no `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => return Ok(super::show_usage(USAGE)),

            "--no-data" => opts.no_data = true,
            "--data" => opts.no_data = false,
            "--full-tree" => opts.full_tree = true,
            "--use-done-feature" => opts.use_done = true,
            "--show-original-ids" => opts.show_original_ids = true,
            "--mark-tags" => opts.mark_tags = true,
            "--fake-missing-tagger" => opts.fake_missing_tagger = true,
            "--anonymize" => opts.anonymize = true,
            "--reference-excluded-parents" => opts.reference_excluded_parents = true,

            "--progress" => {
                // `OPT_INTEGER(0, "progress", &progress, …)`
                // (builtin/fast-export.c:1324) is an `OPTION_INTEGER` over a C
                // `int`, so `do_get_value()` rejects a bad value in three
                // distinguishable ways (parse-options.c:260-288): an empty value
                // "expects a numerical value", an out-of-range one names the
                // value and the bounds, and anything else "expects an integer
                // value with an optional k/m/g suffix". Each is `opterror()`'s
                // single `error:` line and exit 129, with no option list behind
                // it. Collapsing the three into the last wording — which this
                // arm used to do — got `--progress=` and `--progress=2147483648`
                // wrong.
                let v = option_value(args, &mut ai, glued, "progress")?;
                match crate::optint::integer(&crate::optint::long_opt("progress"), &v) {
                    Ok(n) => opts.progress = Some(n),
                    Err(e) => return Ok(usage_error(e.message())),
                }
            }
            "--export-marks" => {
                opts.export_marks = Some(option_value(args, &mut ai, glued, "export-marks")?);
            }
            "--import-marks" => {
                import_filename = Some(option_value(args, &mut ai, glued, "import-marks")?);
            }
            "--import-marks-if-exists" => {
                import_filename_if_exists =
                    Some(option_value(args, &mut ai, glued, "import-marks-if-exists")?);
            }
            "--refspec" => refspecs.push(option_value(args, &mut ai, glued, "refspec")?),
            "--anonymize-map" => {
                let v = option_value(args, &mut ai, glued, "anonymize-map")?;
                // `parse_opt_anonymize_map()` (fast-export.c:1292-1302) is the
                // option's callback, so an empty side is refused while the options
                // are parsed: its `error()` alone, exit 129.
                let (key, value) = v.split_once(':').unwrap_or((v.as_str(), v.as_str()));
                if key.is_empty() || value.is_empty() {
                    return Ok(usage_error("--anonymize-map token cannot be empty"));
                }
                anonymize_map.push(v);
            }
            // git's `parse_opt_sign_mode` names the failing option through
            // `opt->long_name`, so the two sign-mode options share one message
            // shape and differ only in that name.
            "--signed-tags" => {
                let v = option_value(args, &mut ai, glued, "signed-tags")?;
                match SignedMode::parse(&v) {
                    Some(m) => opts.signed_tags = m,
                    None => return Ok(usage_error(&format!("unknown signed-tags mode: {v}"))),
                }
            }
            "--signed-commits" => {
                let v = option_value(args, &mut ai, glued, "signed-commits")?;
                match SignedMode::parse(&v) {
                    Some(m) => opts.signed_commits = m,
                    None => return Ok(usage_error(&format!("unknown signed-commits mode: {v}"))),
                }
            }
            "--tag-of-filtered-object" => {
                let v = option_value(args, &mut ai, glued, "tag-of-filtered-object")?;
                opts.filtered_tag = match v.as_str() {
                    "abort" => FilteredTagMode::Abort,
                    "drop" => FilteredTagMode::Drop,
                    "rewrite" => FilteredTagMode::Rewrite,
                    // `parse_opt_tag_of_filtered_mode` spells the option short.
                    _ => return Ok(usage_error(&format!("unknown tag-of-filtered mode: {v}"))),
                };
            }
            "--reencode" => {
                // git's `parse_opt_reencode_mode`: a `git_parse_maybe_bool` value
                // (so `yes`/`true`/`on`/`1`/any non-zero int → yes, `no`/`false`/
                // `off`/`0`/empty → no), else a case-insensitive `abort`.
                let v = option_value(args, &mut ai, glued, "reencode")?;
                match parse_reencode(&v) {
                    Some(m) => opts.reencode = m,
                    None => return Ok(usage_error(&format!("unknown reencoding mode: {v}"))),
                }
            }

            // Not fast-export's: `PARSE_OPT_KEEP_UNKNOWN_OPT` copies it through
            // for `setup_revisions`, and so does a bare positional.
            _ => rest.push(s),
        }
    }

    let repo = crate::setup::discover()?;

    // ---- Stage 2: `setup_revisions` over what `parse_options` kept. ----
    // Before its own sweep, `setup_revisions` searches the argv it was handed for
    // a `--` and truncates there, pushing everything behind the separator into
    // `prune_data` as pathspecs without inspecting them at all. fast-export's
    // `parse_options` already consumed the *first* `--`, so this only ever fires
    // on a second one — and when it does, `seen_dashdash` also declares every
    // argument in front of it a revision.
    // `parse_short_opt()`'s character loop (parse-options.c:426-461) over the
    // diff table, which is where every short option fast-export understands
    // lives: its own table declares none, so stage 1 keeps `-DM` whole and
    // `diff_opt_parse()` is what splits it. Only a word the diff table owns end
    // to end is rewritten — the synthetic `-<rest>` token a clump leaves behind
    // (parse-options.c:1095-1096) is not offered to `handle_revision_opt()`
    // again, so splitting a word the table does not finish would hand the sweep
    // below an option stock never lets it see.
    let expanded = crate::parseopt::expand_short_owned_words(
        &rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
        super::diff::DIFF_SHORT_OPTS,
    );
    let mut rest: Vec<&str> = expanded.iter().map(String::as_str).collect();

    let mut seen_dashdash = false;
    if let Some(p) = rest.iter().position(|t| *t == "--") {
        pathspecs.extend(rest[p + 1..].iter().map(|t| t.to_string()));
        rest.truncate(p);
        seen_dashdash = true;
    }

    // Then one left-to-right sweep, so the first rejection in *this* stream wins
    // — a bad `--max-count` before a bad revision reports the integer, and the
    // other way round reports the ambiguous argument.
    let mut sel = Selection::default();
    let mut i = 0;
    while i < rest.len() {
        let s = rest[i];
        i += 1;
        // git's `setup_revisions` forwards the diffcore rename/copy/break-detection
        // options (`-M`/`-C`/`-B` and their long forms) straight into
        // `diff_scoreopt_parse`. They only steer diffcore-rename, whose `R`/`C`
        // stanzas this port does not emit (see the module note), so a well-formed
        // value is inert; a malformed score is the same usage error (exit 129, the
        // bare `error:` line with no option list) git's parser produces.
        match classify_rename_opt(s, &mut opts.rename) {
            RenameOpt::Ok => continue,
            RenameOpt::Usage(msg) => return Ok(usage_error(msg)),
            RenameOpt::Other => {}
        }
        match s {
            // ---- rev-list selection ----
            // Each of these is a fresh `handle_refs(refs, revs, *flags, …)` pass
            // over its own ref subset (revision.c:2808-2841), so naming one twice
            // — or naming a ref both through `--all` and through `--tags` — files
            // the ref *twice* in `revs->cmdline`. That duplication is visible in
            // the output, so the passes are recorded rather than folded into a set.
            "--all" => sel.args.push(CmdArg::Refs(RefKind::All, negate)),
            "--branches" => sel.args.push(CmdArg::Refs(RefKind::Branches, negate)),
            "--tags" => sel.args.push(CmdArg::Refs(RefKind::Tags, negate)),
            "--remotes" => sel.args.push(CmdArg::Refs(RefKind::Remotes, negate)),
            "--reflog" => {
                use_reflog = true;
                reflog_negated = negate;
            }
            "--not" => negate = !negate,
            // `setup_revisions()` (revision.c:3088-3098) and
            // `read_revisions_from_stdin()` (revision.c:2975-3021): one revision or
            // pseudo-option per line up to an empty line or EOF, with a `--not` of
            // its own that does not reach the command line, and after a `--` line
            // every remaining line a pathspec.
            "--stdin" => {
                if read_from_stdin {
                    return Ok(fatal("--stdin given twice?"));
                }
                read_from_stdin = true;
                let mut input = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut input)?;
                let mut lines = input.lines();
                let mut stdin_negate = false;
                let mut seen_end_of_options = false;
                while let Some(line) = lines.next() {
                    if line.is_empty() {
                        break;
                    }
                    let line = line.to_str_lossy();
                    if line == "--" {
                        pathspecs.extend(lines.by_ref().map(|l| l.to_str_lossy().into_owned()));
                        break;
                    }
                    if !seen_end_of_options && line.starts_with('-') {
                        match &*line {
                            "--end-of-options" => seen_end_of_options = true,
                            "--all" => sel.args.push(CmdArg::Refs(RefKind::All, stdin_negate)),
                            "--branches" => sel.args.push(CmdArg::Refs(RefKind::Branches, stdin_negate)),
                            "--tags" => sel.args.push(CmdArg::Refs(RefKind::Tags, stdin_negate)),
                            "--remotes" => sel.args.push(CmdArg::Refs(RefKind::Remotes, stdin_negate)),
                            "--not" => stdin_negate = !stdin_negate,
                            _ => return Ok(fatal(&format!("invalid option '{line}' in --stdin mode"))),
                        }
                        continue;
                    }
                    match add_rev_token(&repo, &line, stdin_negate, &mut sel) {
                        Ok(()) => {}
                        Err(Some(message)) => {
                            eprint!("{message}");
                            return Ok(ExitCode::from(128));
                        }
                        Err(None) => return Ok(fatal(&format!("bad revision '{line}'"))),
                    }
                }
            }

            // ---- rev-list ordering and limiting ----
            "--topo-order" => order = Order::Topo,
            "--date-order" | "--author-date-order" => order = Order::Date,
            // fast-export sets `revs.reverse` itself after parsing, so an
            // explicit `--reverse` on the command line has no effect.
            "--reverse" => {}
            "--first-parent" => first_parent = true,
            "--no-merges" => no_merges = true,
            "--merges" => only_merges = true,
            "--ancestry-path" => ancestry_path = true,
            "--boundary" => boundary = true,
            // History simplification without a pathspec leaves the commit set
            // untouched, which is the only way fast-export can be invoked here.
            "--full-history" | "--simplify-merges" | "--sparse" | "--dense" => {}

            _ if s.starts_with("--max-count=") => {
                // rev-list's `--max-count` is a strict signed decimal (`atoi`
                // family): garbage dies `fatal: '<v>': not an integer` (128, not
                // the 129 usage path), and a negative value means "no limit".
                let v = &s["--max-count=".len()..];
                match parse_signed_int(v) {
                    Some(n) => max_count = if n < 0 { None } else { Some(n as usize) },
                    None => return Ok(fatal(&format!("'{v}': not an integer"))),
                }
            }
            _ if s.starts_with("--skip=") => {
                // Same parser as `--max-count`; git clamps a negative skip to 0.
                let v = &s["--skip=".len()..];
                match parse_signed_int(v) {
                    Some(n) => skip = if n < 0 { 0 } else { n as usize },
                    None => return Ok(fatal(&format!("'{v}': not an integer"))),
                }
            }
            // The forms `handle_revision_opt()` takes besides the stuck long ones
            // (revision.c:2373-2410): `parse_long_opt()`'s separate `--max-count <n>`
            // and `--skip <n>`, which die when no word follows (diff.c:5374-5375),
            // `-<digits>` like head(1), `-n <n>`, whose missing value is an `error()`
            // that `setup_revisions()` turns into exit 128, and the stuck `-n<n>`.
            "--max-count" | "--skip" | "-n" => {
                let Some(v) = rest.get(i).copied() else {
                    return Ok(if s == "-n" {
                        eprintln!("error: -n requires an argument");
                        ExitCode::from(128)
                    } else {
                        fatal(&format!("Option '{s}' requires a value"))
                    });
                };
                i += 1;
                let Some(n) = parse_signed_int(v) else {
                    return Ok(fatal(&format!("'{v}': not an integer")));
                };
                if s == "--skip" {
                    skip = if n < 0 { 0 } else { n as usize };
                } else {
                    max_count = if n < 0 { None } else { Some(n as usize) };
                }
            }
            _ if (s.len() > 1 && s.as_bytes()[1].is_ascii_digit() && s.starts_with('-'))
                || (s.starts_with("-n") && s.len() > 2) =>
            {
                let v = if s.starts_with("-n") { &s[2..] } else { &s[1..] };
                match parse_signed_int(v) {
                    Some(n) => max_count = if n < 0 { None } else { Some(n as usize) },
                    None => return Ok(fatal(&format!("'{v}': not an integer"))),
                }
            }

            // Anything else beginning with `-` survives both option parsers and
            // ends up as a leftover argument, which git turns into a usage error
            // — but only once the whole revision walk has been set up, so a bad
            // revision later on the line still reports first.
            _ if s.starts_with('-') && s != "-" => leftover = true,

            _ => {
                match add_rev_token(&repo, s, negate, &mut sel) {
                    Ok(()) => continue,
                    // A `die()` raised from inside `handle_revision_arg_1()`
                    // rather than a `-1` returned from it: the operand never
                    // reaches the pathspec sweep below.
                    Err(Some(message)) => {
                        eprint!("{message}");
                        return Ok(ExitCode::from(128));
                    }
                    Err(None) => {}
                }
                // `handle_revision_arg` failed — but two shapes never *return* a
                // failure at all, they die inside it: a range whose endpoints
                // resolved to objects the database does not have, and a
                // full-length hex name `get_oid()` decoded and `parse_object()`
                // could not find. Neither reaches the `^` fatal or the pathspec
                // sweep below, so both are asked about first.
                if let Some(message) = super::log::early_revision_fatal(&repo, s, seen_dashdash) {
                    eprint!("{message}");
                    return Ok(ExitCode::from(128));
                }
                // A `^` could only ever have been a revision, and so could
                // anything before a `--` the sweep above found, so both die
                // outright instead of falling back to a path. Note that `--not`
                // is *not* such a case: it flags the revisions that follow
                // without declaring them revisions, so an argument after it can
                // still turn out to be a pathspec.
                if seen_dashdash || s.starts_with('^') {
                    eprintln!("fatal: bad revision '{s}'");
                    return Ok(ExitCode::from(128));
                }
                // Otherwise this argument *and every one after it* are pathspecs:
                // `setup_revisions` runs `verify_filename` over `argv + i`, pushes
                // the whole tail into `prune_data` and breaks out of the loop. So
                // revision and option parsing both stop here — which is why a
                // later `--max-count=1` is not an option at all but a path that
                // begins with `-`, and reported as one.
                for (n, t) in rest[i - 1..].iter().enumerate() {
                    if let Some(code) = verify_filename(t, n == 0) {
                        return Ok(code);
                    }
                }
                pathspecs.extend(rest[i - 1..].iter().map(|t| t.to_string()));
                break;
            }
        }
    }

    // `diff_setup_done()` (diff.c:5267-5268), which `setup_revisions()` runs once
    // the sweep is over: `--find-copies-harder` turns copy detection on by itself,
    // whatever `-M`/`--no-renames` said before or after it.
    if opts.rename.find_copies_harder {
        opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
    }

    // ---- Stage 3: leftover arguments. ----
    if leftover {
        return Ok(usage_exit());
    }

    // ---- Stage 4: the `--anonymize-map` fatal. ----
    // The `--ancestry-path` one comes later: git raises it from `limit_list`,
    // inside `prepare_revision_walk`, which runs after the marks file is read
    // and after the ref pseudo-options have been expanded — and `--not --all`
    // is a way of supplying bottom commits without naming one positionally.
    if !anonymize_map.is_empty() && !opts.anonymize {
        return Ok(fatal("the option '--anonymize-map' requires '--anonymize'"));
    }

    // ---- `--import-marks[-if-exists]`: seed the mark table from a prior export. ----
    // git's `read_marks`: each `:<mark> <oid>` line pre-marks that object so it is
    // never re-emitted, and the id counter continues past the highest imported
    // mark. `--import-marks` dies on a missing file; `--import-marks-if-exists`
    // treats a missing file as empty.
    // cmd_fast_export() (fast-export.c:1400-1408) has printed `feature done` by
    // the time it refuses the two options together.
    if import_filename.is_some() && import_filename_if_exists.is_some() {
        let prefix: &[u8] = if opts.use_done { b"feature done\n" } else { b"" };
        return Ok(die_midstream(
            prefix,
            &Fatal(
                "options '--import-marks' and '--import-marks-if-exists' cannot be used together"
                    .to_string(),
            ),
        ));
    }
    let import_marks: Option<(String, bool)> = match (import_filename, import_filename_if_exists) {
        (Some(path), _) => Some((path, false)),
        (None, Some(path)) => Some((path, true)),
        (None, None) => None,
    };
    // `if (import_filename && revs.prune_data.nr) full_tree = 1;` (fast-export.c:1411-1412):
    // only the plain `--import-marks`, not the `-if-exists` form.
    if matches!(import_marks, Some((_, false))) && !pathspecs.is_empty() {
        opts.full_tree = true;
    }
    let mut imported_marks: Vec<(u32, ObjectId)> = Vec::new();
    let mut imported_max: u32 = 0;
    if let Some((path, if_exists)) = &import_marks {
        match std::fs::read(path) {
            Ok(bytes) => {
                // ```c
                // line_end = strchr(line, '\n');
                // if (line[0] != ':' || !line_end)
                //         die("corrupt mark line: %s", line);
                // *line_end = '\0';
                //
                // mark = strtoumax(line + 1, &mark_end, 10);
                // if (!mark || mark_end == line + 1
                //         || *mark_end != ' ' || get_oid_hex(mark_end + 1, &oid))
                //         die("corrupt mark line: %s", line);
                // ```
                //
                // (`builtin/fast-export.c:1078-1086`.) A line that is not a mark
                // is fatal, not skipped — pointing `--import-marks` at an
                // ordinary file stops the export at its first line. The first
                // check fires before `*line_end = '\0'`, so its message still
                // carries the line's own newline and `die()`'s follows it.
                let mut rest = bytes.as_slice();
                while !rest.is_empty() {
                    // `fgets()` keeps the terminator and returns NULL at end of
                    // input, so the only line that can arrive without one is a
                    // final unterminated line — which fails the `!line_end` half.
                    let (line, tail) = match rest.iter().position(|b| *b == b'\n') {
                        Some(nl) => rest.split_at(nl + 1),
                        None => (rest, &rest[rest.len()..]),
                    };
                    rest = tail;
                    let corrupt = |body: &[u8]| {
                        fatal(&format!("corrupt mark line: {}", String::from_utf8_lossy(body)))
                    };
                    if line.first() != Some(&b':') || line.last() != Some(&b'\n') {
                        return Ok(corrupt(line));
                    }
                    let body = &line[..line.len() - 1];
                    // `strtoumax(line + 1, &mark_end, 10)`: the digits stop at the
                    // first byte that is not one, and `mark_end == line + 1`
                    // catches a run with no digits at all.
                    let digits = body[1..]
                        .iter()
                        .take_while(|b| b.is_ascii_digit())
                        .count();
                    let mark: u32 = std::str::from_utf8(&body[1..1 + digits])
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let mark_end = &body[1 + digits..];
                    if mark == 0 || digits == 0 || mark_end.first() != Some(&b' ') {
                        return Ok(corrupt(body));
                    }
                    // `get_oid_hex()` reads exactly `hexsz` hex digits and ignores
                    // whatever follows them.
                    let hexsz = repo.object_hash().len_in_hex();
                    let Some(hex) = mark_end.get(1..1 + hexsz) else {
                        return Ok(corrupt(body));
                    };
                    let Ok(id) = ObjectId::from_hex(hex) else {
                        return Ok(corrupt(body));
                    };
                    // `last_idnum` is raised before the object is looked at, so a
                    // mark naming an object this repository does not have has
                    // already moved the counter when the run dies.
                    imported_max = imported_max.max(mark);
                    // `oid_object_info()` then `if (type != OBJ_COMMIT) continue;`
                    // — only commits are pre-marked, and a missing object is
                    // fatal.
                    let Ok(header) = repo.find_header(id) else {
                        return Ok(fatal(&format!("object not found: {id}")));
                    };
                    if header.kind() != gix::object::Kind::Commit {
                        continue;
                    }
                    imported_marks.push((mark, id));
                }
            }
            Err(e) if *if_exists && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                let reason = if e.kind() == std::io::ErrorKind::NotFound {
                    "No such file or directory".to_string()
                } else {
                    e.to_string()
                };
                return Ok(fatal(&format!(
                    "could not open '{path}' for reading: {reason}"
                )));
            }
        }
    }

    // ---- Options this port does not implement: refuse rather than mis-export. ----
    // `--ancestry-path` also sets `revs->simplify_history = 0`, which only bites
    // once a pathspec is in play: the path limit below implements git's *default*
    // simplification, where a TREESAME merge collapses onto that parent. Full
    // history keeps the merge instead, so the two are only interchangeable
    // without a pathspec.
    if ancestry_path && !pathspecs.is_empty() {
        bail!("--ancestry-path with a pathspec is not supported");
    }
    // ---- `--anonymize-map=<from>[:<to>]`: seed the anonymizer's tables. ----
    // ```c
    // delim = strchr(arg, ':');
    // if (delim) { keylen = delim - arg; value = delim + 1; }
    // else       { keylen = strlen(arg); value = arg; }
    // if (!keylen || !*value)
    //         return error(_("--anonymize-map token cannot be empty"));
    // add_anonymized_entry(map, memhash(arg, keylen), arg, keylen,
    //                      xstrdup(value));
    // ```
    //
    // (`builtin/fast-export.c:1292-1305`.) With no `:<to>` the token maps to
    // itself, which is how `--anonymize-map=README.md` keeps that one path
    // readable in an otherwise anonymised stream. `add_anonymized_entry()`
    // (fast-export.c:149-170) puts the entry with `hashmap_put_entry()`, which
    // replaces an equal key, so a token named twice keeps its last mapping; the
    // callback has already refused an empty side.
    let mut seeds: HashMap<BString, BString> = HashMap::new();
    for spec in &anonymize_map {
        let (key, value) = match spec.split_once(':') {
            Some((k, v)) => (k, v),
            None => (spec.as_str(), spec.as_str()),
        };
        seeds.insert(BString::from(key), BString::from(value));
    }

    // ---- `--refspec`: rename exported refs through push-style refspecs. ----
    opts.refspecs = refspecs.iter().map(|s| BString::from(s.as_str())).collect();

    // ---- Ref selection (`--all` and friends), in git's iteration order. ----
    // Each pseudo-option is expanded where it stood on the command line, so
    // `revs->cmdline` comes out in argv order — and a ref two selectors both
    // reach (`--all --tags` on `refs/tags/v1`) is filed twice, exactly as git's
    // two `handle_refs` passes file it. That duplication is not cosmetic: it is
    // what makes `handle_tags_and_duplicates` emit the annotated tag's block
    // once per entry.
    let mut cmdline: Vec<Pending> = Vec::new();
    for arg in &sel.args {
        let (kind, negated) = match arg {
            CmdArg::Rev(p) => {
                cmdline.push(p.clone());
                continue;
            }
            CmdArg::Refs(kind, negated) => (*kind, *negated),
        };
        let prefix: Option<&[u8]> = match kind {
            RefKind::All => None,
            RefKind::Branches => Some(b"refs/heads/"),
            RefKind::Tags => Some(b"refs/tags/"),
            RefKind::Remotes => Some(b"refs/remotes/"),
        };
        let mut names: Vec<BString> = Vec::new();
        for reference in repo.references()?.all()? {
            let reference = reference.map_err(|e| anyhow!("{e}"))?;
            // `handle_one_ref()`'s `if (flag & REF_ISSYMREF) return 0;`: a
            // symbolic ref never becomes a `revs->cmdline` entry, so
            // `refs/remotes/origin/HEAD` — the one every clone has — contributes
            // neither a source name nor a trailing `reset`. Only the ref it
            // points at does.
            if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) {
                continue;
            }
            let name = reference.name().as_bstr().to_owned();
            if prefix.is_none_or(|p| name.starts_with(p)) {
                names.push(name);
            }
        }
        names.sort();
        // git's `--all` also feeds `head_ref` after `for_each_ref`, which only
        // contributes a distinct entry when HEAD is detached; otherwise it
        // resolves to a ref already listed.
        if kind == RefKind::All && repo.head()?.is_detached() {
            names.push(BString::from("HEAD"));
        }
        for name in names {
            let spec = name.to_str().map_err(|_| anyhow!("non-UTF-8 ref {name:?}"))?;
            let Ok(target) = repo.rev_parse_single(spec) else {
                continue;
            };
            let target = target.detach();
            // `handle_one_ref()` pends the object whatever its type; a ref to a
            // blob or a tree (or a tag of one) is sorted out by
            // `get_tags_and_duplicates()` and the walk, not here.
            let Some(object) = peeled(&repo, target) else {
                continue;
            };
            cmdline.push(Pending {
                dwim: Some((name.clone(), target)),
                pending_name: name,
                commit: object,
                kind: kind_of(&repo, object),
                negated,
            });
        }
    }

    // ---- Ref bookkeeping, mirroring `get_tags_and_duplicates`. ----
    // `sources` is git's `--source` decoration: the ref name a commit is printed
    // under. The first cmdline ref reaching a commit wins; later ones become
    // standalone `reset` stanzas. Annotated tags claim a source too, but never
    // produce a duplicate `reset`.
    let mut sources: HashMap<ObjectId, BString> = HashMap::new();
    // Every commit-valued cmdline ref, whether or not it ends up labelling a
    // commit. git's comment on this list: "make sure this ref gets properly
    // updated eventually, whether through a commit or manually at the end".
    let mut commit_refs: Vec<(BString, ObjectId)> = Vec::new();
    let mut tag_refs: Vec<(BString, ObjectId)> = Vec::new();
    // The blobs `get_tags_and_duplicates()` exports before the walk starts.
    let mut early_blobs: Vec<ObjectId> = Vec::new();

    // `revs->pending`, in the order `setup_revisions` filled it. The order is
    // load-bearing twice over, so it is kept rather than sorted: `--source` hands
    // a shared ancestor the name of the *first* pending tip to reach it, and
    // `sort_in_topological_order` seeds its queue from this same list.
    let mut tips: Vec<ObjectId> = Vec::new();
    // The `UNINTERESTING` half of the same list: `^rev`, the excluded end of a
    // range, a `...` merge base, anything under an odd number of `--not`s.
    let mut hidden: Vec<ObjectId> = Vec::new();

    for p in &cmdline {
        let is_commit = p.kind == gix::object::Kind::Commit;
        if p.negated {
            if is_commit {
                hidden.push(p.commit);
            }
            // `get_tags_and_duplicates` skips a cmdline entry whose *flags* are
            // UNINTERESTING (fast-export.c:1065-1066), so a negative ref labels
            // nothing, contributes no tag block and gets no trailing `reset`.
            continue;
        }
        if is_commit {
            tips.push(p.commit);
        }
        // `repo_dwim_ref(e->name)` failing is the other `continue` there: a raw
        // object id, or a `^main` whose recorded name still has the caret.
        let Some((name, target)) = &p.dwim else {
            continue;
        };
        let target_kind = repo.find_object(*target)?.kind;
        if target_kind == gix::object::Kind::Tag {
            // `get_commit()` (fast-export.c:1040-1045): every tag of a nested
            // chain is filed under the one ref name, outermost first, so the
            // backwards walk below writes the innermost tag first.
            let mut tag = *target;
            loop {
                let object = repo.find_object(tag)?;
                if object.kind != gix::object::Kind::Tag {
                    break;
                }
                tag_refs.push((name.clone(), tag));
                tag = object.try_into_tag()?.target_id()?.detach();
            }
        } else if target_kind != gix::object::Kind::Commit {
            // `get_commit()` answers NULL for anything but a commit or a tag
            // (fast-export.c:1050-1051).
            eprintln!(
                "warning: {}: unexpected object of type {target_kind}, skipping.",
                p.pending_name
            );
            continue;
        }
        match p.kind {
            gix::object::Kind::Commit => {}
            // `case OBJ_BLOB: export_blob(&commit->object.oid); continue;`
            // (fast-export.c:1090-1093): the blob a tag chain ends in is written
            // right away, ahead of every commit.
            gix::object::Kind::Blob => {
                early_blobs.push(p.commit);
                continue;
            }
            // `default: /* OBJ_TAG (nested tags) is already handled */`
            // (fast-export.c:1094-1098).
            other => {
                eprintln!("warning: tag points to object of unexpected type {other}, skipping.");
                continue;
            }
        }
        if target_kind != gix::object::Kind::Tag {
            commit_refs.push((name.clone(), p.commit));
        }
        sources.entry(p.commit).or_insert_with(|| name.clone());
    }

    // Whatever `get_tags_and_duplicates` left unclaimed is filled in by
    // `prepare_revision_walk`, which labels a pending commit with the *pending*
    // name — the argument as typed, minus any `^` (revision.c:437-442). That is
    // the only reason `fast-export <oid>` prints `commit <oid>` rather than an
    // empty refname, and why `--not ^main` prints `commit main` and not
    // `commit refs/heads/main`.
    for p in cmdline.iter().filter(|p| p.kind == gix::object::Kind::Commit) {
        sources
            .entry(p.commit)
            .or_insert_with(|| p.pending_name.clone());
    }

    // `--reflog` contributes tips with no name at all: git adds every object a
    // reflog mentions to the pending list under an empty name, so a commit
    // reached that way prints under an empty refname instead of inheriting a
    // branch's. Claiming the source here rather than leaving the entry vacant is
    // what stops the propagation walk below from labelling it.
    if use_reflog {
        let mut reflog_tips: Vec<ObjectId> = Vec::new();
        collect_reflog_tips(&repo, &mut reflog_tips)?;
        if reflog_negated {
            hidden.extend(reflog_tips);
        } else {
            for id in &reflog_tips {
                sources.entry(*id).or_default();
            }
            tips.extend(reflog_tips);
        }
    }

    // git dedupes pending objects through the `SEEN` flag: the first mention of
    // an object wins and the order of the rest is left alone.
    //
    // Both walks below apply that same rule to their own seeds, so this is not what keeps a
    // repeated ref out of the output. It has to happen *here* because of the ordering: git
    // deduplicates while filling `revs->commits` and only then calls `prio_queue_reverse` on it,
    // whereas the `Order::Topo` seed below is this list reversed. Deduplicating after the reversal
    // — which is all the walk itself can do — would keep each commit's *last* mention instead of
    // its first, and the seed order is what breaks ties between commits sharing a commit date.
    dedup_first_wins(&mut tips);
    dedup_first_wins(&mut hidden);

    // ---- The two checks that need the whole negative set. ----
    // git raises the `--ancestry-path` fatal from `limit_list`, once every
    // pseudo-option has contributed its bottoms, so `--not --all` satisfies it.
    if ancestry_path && hidden.is_empty() {
        return Ok(fatal("--ancestry-path given but there are no bottom commits"));
    }
    if boundary && !hidden.is_empty() {
        bail!("--boundary with negative revisions is not supported");
    }

    // A commit named on both sides — `--all`/`--branches`/`--tags`/`--remotes`
    // re-adding a ref that `^feature` already excluded, or a repeated
    // `fast-export main ^main` — stays uninteresting: git's `UNINTERESTING` is a
    // flag on the *object*, not on the pending entry that mentioned it. Both
    // walks below enforce that themselves, so `tips` is left as git's pending
    // list is (`gix-traverse`'s `Simple` drops such a commit with the rest of the
    // hidden frontier, and `topo`'s seeding skips it), and the ref bookkeeping
    // above is deliberately left untouched too: `get_tags_and_duplicates` skips
    // on the *entry's* flags (`e->flags & UNINTERESTING`), not the object's, so
    // the `--all` entry for a hidden ref is still recorded and still gets its
    // trailing `reset <ref>\nfrom <null>`.

    // ---- Source propagation over the commit-date walk git uses for it. ----
    if !tips.is_empty() {
        let mut platform = repo
            .rev_walk(tips.clone())
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
            ));
        if first_parent {
            platform = platform.first_parent_only();
        }
        if !hidden.is_empty() {
            platform = platform.with_hidden(hidden.clone());
        }
        for info in platform.all()? {
            let info = info?;
            let Some(src) = sources.get(&info.id).cloned() else {
                continue;
            };
            // `add_parents_to_list` assigns `revs->sources` inside the loop it breaks out of
            // under `first_parent_only`, so a merge's later parents inherit nothing there — and
            // `Info::parent_ids` reports the full parent list regardless of the walk mode.
            let followed = if first_parent { 1 } else { info.parent_ids.len() };
            for parent in info.parent_ids.iter().take(followed) {
                sources.entry(*parent).or_insert_with(|| src.clone());
            }
        }
    }

    // ---- Emission order: `rev-list [--topo-order|--date-order] --reverse`. ----
    let mut order_list: Vec<gix::traverse::commit::Info> = Vec::new();
    if !tips.is_empty() && first_parent {
        // `--first-parent` is the one mode where the two halves of git's walk
        // disagree, so it gets git's own two-step rather than one traversal.
        //
        // `limit_list()` (revision.c:1438-1515) is the half `first_parent_only`
        // reaches: it drains a `prio_queue` ordered by
        // `compare_commits_by_commit_date` — newest first, insertion order
        // breaking ties — and the `process_parents()` it calls for each commit
        // `break`s after the first parent under that flag (revision.c:1211).
        // What comes out is *which* commits are in `revs->commits`, in commit
        // date order.
        //
        // That list is then handed to [`sort_in_topological_order`], which
        // follows **every** parent link there is. A traversal that limits and
        // orders in one pass cannot express the pair, and ordering a
        // first-parent selection as if the second parents were absent is what
        // puts a merge ahead of the side branch it merges.
        let mut platform = repo
            .rev_walk(tips.clone())
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
            ))
            .first_parent_only();
        if !hidden.is_empty() {
            platform = platform.with_hidden(hidden.clone());
        }
        let mut limited: Vec<gix::traverse::commit::Info> = Vec::new();
        for info in platform.all()? {
            let info = info?;
            limited.push(gix::traverse::commit::Info {
                id: info.id,
                parent_ids: info.parent_ids.clone(),
                commit_time: info.commit_time,
            });
        }
        order_list = sort_in_topological_order(limited, order);
    } else if !tips.is_empty() {
        // git seeds `sort_in_topological_order` from the pending list and then
        // calls `prio_queue_reverse` on it, so that tips sharing a commit date
        // come back out in pending order. gix's topo queue keeps the seed order
        // and pops from the back without that reversal, so the reversal is
        // applied to the seed instead. Only ties are affected: once the commit
        // dates differ the queue's own sort decides and the seed order stops
        // mattering. `--date-order` uses a comparison queue, which git leaves
        // un-reversed.
        let seed: Vec<ObjectId> = match order {
            Order::Topo => tips.iter().rev().copied().collect(),
            Order::Date => tips.clone(),
        };
        let topo = gix::traverse::commit::topo::Builder::from_iters(
            GraftedCommits { repo: &repo, grafts: repo.commit_grafts().clone() },
            seed,
            Some(hidden.clone()),
        )
        .sorting(match order {
            Order::Topo => gix::traverse::commit::topo::Sorting::TopoOrder,
            Order::Date => gix::traverse::commit::topo::Sorting::DateOrder,
        })
        .parents(gix::traverse::commit::Parents::All)
        .build()?;
        for info in topo {
            order_list.push(info?);
        }
    }

    // ---- `--ancestry-path`: git's `limit_to_ancestry`, applied where
    // `limit_list` applies it — to the walked list, ahead of the path limit and
    // of every output-time filter. Only commits that reach a bottom commit
    // through the walked history survive; the rest are marked UNINTERESTING and
    // drop out, which is what leaves a merge's other side out of the stream.
    //
    // `collect_bottom_commits` reads the BOTTOM flag, and
    // `handle_revision_arg_1` sets it on every negative revision
    // (`flags = flags & UNINTERESTING ? flags | BOTTOM : flags & ~BOTTOM`) —
    // `^rev`, the left side of a range, a `...` merge base and a `--not` alike —
    // so the bottom list is exactly the hidden set the fatal above checked for.
    // Bottoms are themselves UNINTERESTING and so never in the list.
    if ancestry_path {
        let parents_of: HashMap<ObjectId, Vec<ObjectId>> = order_list
            .iter()
            .map(|i| (i.id, i.parent_ids.iter().copied().collect()))
            .collect();
        let ids: Vec<ObjectId> = order_list.iter().map(|i| i.id).collect();
        let kept: std::collections::HashSet<ObjectId> =
            super::rev_list::limit_to_ancestry(&hidden, &ids, &parents_of)
                .into_iter()
                .collect();
        order_list.retain(|i| kept.contains(&i.id));
    }

    // ---- Path limiting: git's default history simplification with parent
    // rewriting (`revs.prune_data` + `revs.rewrite_parents`). ----
    // A commit is shown iff its pathspec-restricted diff against the parent it
    // follows is non-empty (git's `try_to_simplify_commit`). Each shown commit's
    // parents, and every ref that pointed at a pruned commit, are then rewritten
    // to the nearest shown ancestor by following first parents through the pruned
    // (TREESAME) run — exactly `rewrite_one`.
    let specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
    let filtering = !pathspecs.is_empty();
    let mut simpl: HashMap<ObjectId, Simpl> = HashMap::new();
    let mut emit_parents: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    if filtering {
        for info in &order_list {
            let real: Vec<ObjectId> = info.parent_ids.iter().copied().collect();
            let tree = commit_tree_id(&repo, info.id)?;
            let (treesame, followed) = if real.is_empty() {
                // A root is TREESAME (pruned) when it carries no matching path.
                (!diff_matches(&repo, None, tree, &specs)?, Vec::new())
            } else {
                let considered = if first_parent { &real[..1] } else { &real[..] };
                let mut ts = false;
                let mut followed = real.clone();
                for p in considered {
                    let pt = commit_tree_id(&repo, *p)?;
                    if !diff_matches(&repo, Some(pt), tree, &specs)? {
                        ts = true;
                        followed = vec![*p];
                        break;
                    }
                }
                (ts, followed)
            };
            simpl.insert(info.id, Simpl { treesame, followed });
        }
        // Keep only shown (non-TREESAME) commits.
        order_list.retain(|i| simpl.get(&i.id).is_none_or(|s| !s.treesame));
        // A shown commit keeps all its real parents (only the first under
        // `--first-parent`); rewrite each to the nearest shown ancestor and drop
        // duplicates (git's `remove_duplicate_parents`).
        for info in &order_list {
            let take = if first_parent { 1 } else { info.parent_ids.len() };
            let mut ep: Vec<ObjectId> = Vec::new();
            for p in info.parent_ids.iter().take(take) {
                if let Some(rp) = rewrite_one(*p, &simpl) {
                    if !ep.contains(&rp) {
                        ep.push(rp);
                    }
                }
            }
            emit_parents.insert(info.id, ep);
        }
    }
    let pcount = |i: &gix::traverse::commit::Info| -> usize {
        if filtering {
            emit_parents.get(&i.id).map_or(0, Vec::len)
        } else {
            i.parent_ids.len()
        }
    };

    // git applies `commit_ignore` (`--no-merges`/`--merges`), then `--skip`, then
    // `--max-count`, all in rev-list order — before fast-export reverses. Under a
    // pathspec the parent count is the rewritten one, matching git's post-prune view.
    if no_merges {
        order_list.retain(|i| pcount(i) <= 1);
    }
    if only_merges {
        order_list.retain(|i| pcount(i) > 1);
    }
    if skip > 0 {
        order_list.drain(..skip.min(order_list.len()));
    }
    if let Some(n) = max_count {
        order_list.truncate(n);
    }
    order_list.reverse();

    let mut st = State {
        out: Vec::new(),
        marks: HashMap::new(),
        decorated: Vec::new(),
        last_mark: 0,
        counter: 0,
        labels: std::collections::HashSet::new(),
        anon: Anon { seeds, ..Anon::default() },
    };

    // Seed the mark table from `--import-marks`: pre-marked objects are skipped by
    // the blob/commit/tag emitters, and `last_mark` continues past the highest
    // imported id so new objects never collide. Imported marks are re-dumped by
    // `--export-marks`, as git's do.
    st.last_mark = imported_max;
    for (mark, id) in &imported_marks {
        st.marks.insert(*id, *mark);
        // `insert_object_entry()` decorates each imported mark the same way, and
        // every one of them names a commit.
        st.decorated.push((*id, *mark, true));
    }

    if opts.use_done {
        st.out.extend_from_slice(b"feature done\n");
    }

    for id in early_blobs {
        // `export_blob()` returns at once under `--no-data` (fast-export.c:305-306).
        if !opts.no_data {
            emit_blob(&repo, id, &opts, &mut st)?;
        }
    }

    for info in &order_list {
        let override_parents = emit_parents.get(&info.id).map(Vec::as_slice);
        if let Some(f) = emit_commit(&repo, info, &opts, &sources, &mut st, filtering.then_some(&specs), override_parents)?
        {
            return Ok(die_midstream(&st.out, &f));
        }
    }

    // ---- Trailing `reset`/`tag` block. ----
    // A cmdline ref that never appeared as a commit label still has to be
    // pointed somewhere, so git emits a `reset` for it: at the mark of the
    // commit it names, or at the null oid when that commit was not exported.
    // The list is sorted by ref name and walked backwards. `get_tags_and_duplicates()`
    // files each name after `--refspec` has rewritten it (fast-export.c:1074-1081,
    // 1111), so it is the rewritten name that `string_list_sort_u()` orders and
    // deduplicates (fast-export.c:1119).
    let mut trailing: Vec<(BString, ObjectId)> = commit_refs
        .into_iter()
        .filter(|(name, _)| !st.labels.contains(name))
        .collect();
    trailing.sort_by_cached_key(|(name, commit_id)| (apply_refspec(&opts.refspecs, name.as_bstr()), *commit_id));
    trailing.dedup_by_key(|(name, _)| apply_refspec(&opts.refspecs, name.as_bstr()));
    for (name, commit_id) in trailing.iter().rev() {
        let printed = st.anon_refname(&opts, name.as_bstr());
        // Under a pathspec the ref's own commit may have been pruned; git points
        // the ref at the nearest shown ancestor (the same `rewrite_one` used for
        // parents), and only at the null oid when no ancestor survives.
        let target = if filtering {
            rewrite_one(*commit_id, &simpl)
        } else {
            Some(*commit_id)
        };
        let mark = target.and_then(|id| st.marks.get(&id).copied());
        st.out.extend_from_slice(b"reset ");
        st.out.extend_from_slice(&printed);
        match mark {
            Some(mark) => {
                st.out
                    .extend_from_slice(format!("\nfrom :{mark}\n\n").as_bytes());
                // `handle_tags_and_duplicates` counts a re-pointed ref as an
                // exported object; the null-oid arm below `continue`s past the
                // same `show_progress()` call, so only this one ticks.
                st.tick(&opts);
            }
            // The commit was excluded from this export. git's default reading is
            // "the user wants the branch exported but every commit in its history
            // deleted", so it points the ref at the null oid, which fast-import
            // takes as a branch deletion. `--reference-excluded-parents` says the
            // opposite — the excluded commits are assumed to be in the importing
            // repository already — so the ref is set to that commit's raw object
            // id instead. git prints it unanonymized here (unlike the `from` in a
            // commit stanza), and skips `show_progress()` on both arms.
            None => {
                let target = match target {
                    // `rewrite_commit()` returned NULL: the ref's history was
                    // filtered away entirely, which is a deletion either way.
                    Some(id) if opts.reference_excluded_parents => id.to_hex().to_string(),
                    _ => NULL_OID.to_string(),
                };
                st.out
                    .extend_from_slice(format!("\nfrom {target}\n\n").as_bytes());
            }
        }
    }

    // Unlike `extra_refs`, which `get_tags_and_duplicates` ends with a
    // `string_list_sort_u`, `tag_refs` is never sorted or deduplicated
    // (fast-export.c:1043 appends, 1119 sorts only the other list). It is walked
    // back to front in *insertion* order, so a tag reached by two selectors —
    // `--all --tags` on the same `refs/tags/v1` — has its whole block emitted
    // twice, and `--tags --all` emits the two selectors' tags in their own
    // command-line order rather than by name.
    for (name, tag_id) in tag_refs.iter().rev() {
        if let Some(f) = emit_tag(&repo, name.as_bstr(), *tag_id, &opts, &mut st, &simpl)? {
            return Ok(die_midstream(&st.out, &f));
        }
    }

    // `handle_deletes()`: a refspec with an empty source is a deletion (`--refspec=:<ref>`, as
    // in a push), written as a reset to the null id of its destination - which is the C
    // `printf("reset %s\nfrom %s\n\n", refspec->dst, null_oid)`, so a refspec with no colon at
    // all has a NULL destination and prints as `(null)`.
    for spec in &opts.refspecs {
        let raw: &[u8] = spec;
        let raw = raw.strip_prefix(b"+").unwrap_or(raw);
        let (src, dst): (&[u8], &[u8]) = match raw.iter().position(|b| *b == b':') {
            Some(colon) => (&raw[..colon], &raw[colon + 1..]),
            None => (raw, b"(null)"),
        };
        if src.is_empty() {
            st.out.extend_from_slice(b"reset ");
            st.out.extend_from_slice(dst);
            st.out.extend_from_slice(
                format!("\nfrom {}\n\n", ObjectId::null(repo.object_hash())).as_bytes(),
            );
        }
    }

    // `if (export_filename && lastimportid != last_idnum) export_marks(...)`
    // (fast-export.c:1433-1434): the file is written, empty if no commit was
    // marked, whenever this run handed out any mark at all, and before the `done`
    // trailer, so a file that cannot be opened dies without it.
    if let Some(path) = &opts.export_marks {
        if st.last_mark != imported_max {
            if let Err(e) = std::fs::write(path, export_marks(&st.decorated)) {
                return Ok(die_midstream(
                    &st.out,
                    &Fatal(format!(
                        "unable to open marks file {path} for writing.: {}",
                        crate::external::strerror(&e)
                    )),
                ));
            }
        }
    }

    if opts.use_done {
        st.out.extend_from_slice(b"done\n");
    }

    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&st.out)?;
    stdout.flush()?;

    Ok(ExitCode::SUCCESS)
}

/// git's `export_marks()` (builtin/fast-export.c:1185-1210): walk the `idnums`
/// decoration table in **slot** order and print every commit it holds.
///
/// ```c
/// for (i = 0; i < idnums.size; i++) {
///         if (deco->base && deco->base->type == 1) {
///                 mark = ptr_to_mark(deco->decoration);
///                 fprintf(f, ":%"PRIu32" %s\n", mark, oid_to_hex(&deco->base->oid));
///         }
///         deco++;
/// }
/// ```
///
/// The order is neither insertion order nor sorted: it is the layout of an open
/// hash table keyed on `oidhash(&obj->oid) % size` with linear probing
/// (decorate.c:10-31), grown to `(size + 1000) * 3 / 2` whenever `nr + 1` passes
/// two thirds of it. Blobs are decorated too and occupy slots even though the
/// file never names them, so the whole insertion sequence has to be replayed to
/// land the commits where git lands them.
///
/// `oidhash()` is the first four bytes of the id read as a native `unsigned int`
/// (hash.h:444-453), which on every platform this builds for is little-endian.
fn export_marks(decorated: &[(ObjectId, u32, bool)]) -> String {
    // `struct decoration_entry` — `None` is git's null `base`.
    let mut size = 0usize;
    let mut table: Vec<Option<(ObjectId, u32, bool)>> = Vec::new();
    let mut nr = 0usize;

    let slot = |id: &ObjectId, size: usize| -> usize {
        let bytes = id.as_bytes();
        let mut head = [0u8; 4];
        head.copy_from_slice(&bytes[..4]);
        u32::from_le_bytes(head) as usize % size
    };
    let insert = |table: &mut Vec<Option<(ObjectId, u32, bool)>>,
                  nr: &mut usize,
                  size: usize,
                  entry: (ObjectId, u32, bool)| {
        let mut j = slot(&entry.0, size);
        loop {
            match &table[j] {
                Some(existing) if existing.0 == entry.0 => {
                    table[j] = Some(entry);
                    return;
                }
                Some(_) => {
                    j += 1;
                    if j >= size {
                        j = 0;
                    }
                }
                None => break,
            }
        }
        table[j] = Some(entry);
        *nr += 1;
    };

    for entry in decorated {
        // `if ((n->nr + 1) > n->size * 2 / 3) grow_decoration(n);`
        if nr + 1 > size * 2 / 3 {
            let old = std::mem::take(&mut table);
            size = (size + 1000) * 3 / 2;
            table = vec![None; size];
            nr = 0;
            for slot in old.into_iter().flatten() {
                insert(&mut table, &mut nr, size, slot);
            }
        }
        insert(&mut table, &mut nr, size, *entry);
    }

    let mut out = String::new();
    for entry in table.into_iter().flatten() {
        if entry.2 {
            out.push_str(&format!(":{} {}\n", entry.1, entry.0));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Revision selection
// ---------------------------------------------------------------------------

/// Every argument `setup_revisions` accepted, in command-line order.
///
/// git keeps two parallel lists — `revs->cmdline` (what the user named) and
/// `revs->pending` (the objects those names resolved to) — and fills both as it
/// sweeps argv. Order and duplication are both load-bearing downstream, so this
/// is a list rather than the sets the selection used to be reduced to.
#[derive(Default)]
struct Selection {
    args: Vec<CmdArg>,
}

/// One accepted argument: either a pseudo-option standing for a whole ref
/// subset, or a revision that resolved to an object.
enum CmdArg {
    /// `--all`, `--branches`, `--tags`, `--remotes`, and whether the `--not`
    /// state in force at that point made the whole pass negative.
    Refs(RefKind, bool),
    Rev(Pending),
}

/// Which `handle_refs` pass a [`CmdArg::Refs`] stands for (revision.c:2808-2841).
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    All,
    Branches,
    Tags,
    Remotes,
}

/// A `revs->cmdline` entry paired with the `revs->pending` entry beside it.
#[derive(Clone)]
struct Pending {
    /// `repo_dwim_ref(e->name)`: the full ref name the argument named, plus the
    /// object that ref points at, unpeeled. `None` when the argument named no
    /// ref — a raw object id, a `HEAD~1`, or the `^main` of `--not ^main`, whose
    /// `e->name` still carries the `^` that stops it dwimming
    /// (`add_rev_cmdline(revs, object, arg_, …)`, revision.c:2234).
    dwim: Option<(BString, ObjectId)>,
    /// `add_pending_object`'s name, which is `arg` — the argument with a leading
    /// `^` already consumed. `handle_commit` labels a commit with it when the
    /// dwim above found nothing (revision.c:437-442), which is why
    /// `fast-export --not ^main` prints `commit main` and `fast-export <oid>`
    /// prints `commit <oid>`.
    pending_name: BString,
    /// The object the argument peels to through any tags. Usually a commit; a
    /// tag of a blob or a tree, or a blob or tree named directly, leaves that
    /// object here instead, and [`Pending::kind`] says which.
    commit: ObjectId,
    /// The type of [`Pending::commit`]. The walk takes only commits:
    /// `handle_commit()` (revision.c) drops a blob or a tree when
    /// `revs->blob_objects` / `tree_objects` are off, as they are here.
    kind: gix::object::Kind,
    /// `e->flags & UNINTERESTING`.
    negated: bool,
}

/// Resolve one positional revision argument, in git's `handle_revision_arg` shape.
///
/// `negated` is the `--not` state in force here. git carries it in `flags` and
/// **XOR**s the argument's own contribution into it, so every shape below flips
/// when `--not` is on: `^X` becomes positive, `A..B` hides B and shows A, and
/// `A...B` shows its merge bases and hides both endpoints.
///
/// `Err(None)` is `handle_revision_arg()`'s non-zero return: the argument is
/// neither a revision nor a path, which the caller turns into git's
/// `ambiguous argument` fatal. `Err(Some(message))` is a `die()` raised *inside*
/// `handle_revision_arg_1()` — `add_parents_only()`'s `get_reference()` is one —
/// which never falls back to a pathspec and is reported verbatim.
fn add_rev_token(
    repo: &gix::Repository,
    tok: &str,
    negated: bool,
    sel: &mut Selection,
) -> std::result::Result<(), Option<String>> {
    if tok.is_empty() {
        return Err(None);
    }
    // `handle_revision_arg_1()` keeps the operand it was called with in `arg_`
    // and only ever moves `arg`. `add_rev_cmdline(revs, object, arg_, …)` at the
    // end of the function therefore records the operand **as typed**, mark and
    // all, while `add_pending_object_with_path(revs, object, arg, …)` records
    // the truncated one — which is why `git fast-export main^!` prints
    // `commit main` and not `commit refs/heads/main`: `main^!` does not dwim to
    // a ref, so the pending name is what labels the commit.
    let cmdline = tok;
    // `handle_revision_arg_1()`'s three-mark block. It belongs between the range
    // rule and the single-name rule, but a marked operand is never also a range
    // — `<a>..<b>^!`'s right endpoint does not resolve, so `handle_dotdot()` has
    // already declined it — so testing it first is the same pass. The C is
    // quoted on [`crate::objname::parents_only`]; what it decides here is which
    // name is resolved at all, because `get_oid_1()` has no case for `^@`, `^!`
    // or `^-<n>`.
    let tok: &str = match crate::objname::parents_only(tok) {
        crate::objname::ParentsOnly::Absent => tok,
        // `if (strtol_i(…) || exclude_parent < 1) { ret = -1; goto out; }`:
        // `add_parents_only()` is never reached and `handle_revision_arg()`
        // returns non-zero, which is this function's `Err(None)`.
        crate::objname::ParentsOnly::BadParent => return Err(None),
        crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
            // `^@` keeps `flags`; `^!` and `^-<n>` use `flags ^ (UNINTERESTING |
            // BOTTOM)`, so `--not` flips all three.
            let sense = if replaces { negated } else { !negated };
            // `add_rev_cmdline(revs, it, arg_, …)` records the base *with* its
            // `^`, while `add_pending_object(revs, it, arg)` names it without.
            //
            // The dwim is built by hand rather than through [`pending`] because
            // of what `get_tags_and_duplicates()` branches on: `e->item->type`,
            // the object the *cmdline entry* holds. For every other operand that
            // object is whatever the name resolved to, so the ref's own target
            // stands in for it; here the entry holds the parent while the ref
            // still points at the base. Reading the ref's target instead turns
            // `fast-export v1^@` into `tag … tags unexported object`, where
            // stock 2.55.0 simply labels the parents `refs/tags/v1`.
            let mut queue = |name: &str, parent, uninteresting| {
                sel.args.push(CmdArg::Rev(Pending {
                    dwim: dwim_ref(repo, base).map(|(full, _)| (full, parent)),
                    pending_name: BString::from(name),
                    commit: parent,
                    kind: gix::object::Kind::Commit,
                    negated: uninteresting,
                }));
            };
            match crate::objname::add_parents_only(repo, base, sense, nth, &mut queue) {
                // `get_reference()`'s `die(_("bad object %s"), name)`, naming
                // the base rather than the operand — the mark and any leading
                // `^` are already off by the time `get_reference()` sees it.
                crate::objname::Parents::BadObject => {
                    let name = crate::objname::uninteresting_mark(base).0;
                    return Err(Some(format!("fatal: bad object {name}\n")));
                }
                crate::objname::Parents::None => tok,
                // `^@` returns from `handle_revision_arg_1()` on success, so the
                // named commit itself is never pended.
                crate::objname::Parents::Queued if replaces => return Ok(()),
                crate::objname::Parents::Queued => base,
            }
        }
    };
    if let Some(rest) = tok.strip_prefix('^') {
        // revision.c:2210-2213 sets `local_flags = UNINTERESTING | BOTTOM` for a
        // leading `^`, and 2229/2234 file the object under `flags ^ local_flags`.
        // Under `--not` the two cancel and `^X` is *positive*: this is the XOR,
        // not an OR, and it is what `fast-export --not ^main base` relies on.
        let id = peeled_of(repo, rest).ok_or(None)?;
        sel.args
            .push(CmdArg::Rev(pending(repo, cmdline, rest, id, !negated)));
        return Ok(());
    }
    if let Some((l, r)) = tok.split_once("...") {
        let (l, r) = (default_head(l), default_head(r));
        // `handle_dotdot_1()` resolves both endpoints *before* either is looked
        // up, and joins the two `repo_get_oid_with_context()` calls with `||` —
        // so the warning set belongs to the token, not to the endpoint
        // resolutions below, which stop at the first absent object and would
        // leave the right endpoint unwarned.
        warn_range_once(repo, tok);
        let named = (
            crate::objname::resolve_quiet(repo, l).ok_or(None)?,
            crate::objname::resolve_quiet(repo, r).ok_or(None)?,
        );
        let (lc, rc) = (peeled(repo, named.0).ok_or(None)?, peeled(repo, named.1).ok_or(None)?);
        // ```c
        // a = lookup_commit_reference(revs->repo, &a_obj->oid);
        // b = lookup_commit_reference(revs->repo, &b_obj->oid);
        // if (!a || !b)
        //         return dotdot_missing(full_name, revs, symmetric);
        // ```
        //
        // (revision.c:2092-2095.) Both lookups run, and each that peels to
        // something else reports the id as named with the peeled type
        // (commit.c:61-66) before `dotdot_missing()` dies naming the token.
        let mut missing = false;
        for (id, peeled_id) in [(named.0, lc), (named.1, rc)] {
            let kind = kind_of(repo, peeled_id);
            if kind != gix::object::Kind::Commit {
                eprintln!("error: object {id} is a {kind}, not a commit");
                missing = true;
            }
        }
        if missing {
            return Err(Some(format!("fatal: Invalid symmetric difference expression {tok}\n")));
        }
        // `handle_dotdot_1` (revision.c:2087-2107): the merge bases go in under
        // `flags_exclude` (`flags ^ (UNINTERESTING | BOTTOM)`) and both endpoints
        // under `flags`, in that order — so plain `A...B` is
        // `A B --not $(git merge-base --all A B)` and `--not A...B` is its
        // mirror image.
        for base in repo.merge_bases_many(lc, &[rc]).map_err(|_| None)? {
            let id = base.detach();
            // `add_rev_cmdline_list` names a merge base by its own hex id.
            let hex = id.to_hex().to_string();
            sel.args
                .push(CmdArg::Rev(pending(repo, &hex, &hex, id, !negated)));
        }
        sel.args
            .push(CmdArg::Rev(pending(repo, l, l, lc, negated)));
        sel.args
            .push(CmdArg::Rev(pending(repo, r, r, rc, negated)));
        return Ok(());
    }
    if let Some((l, r)) = tok.split_once("..") {
        // `b_flags = flags; a_flags = flags_exclude` (revision.c:2083-2086).
        let (l, r) = (default_head(l), default_head(r));
        warn_range_once(repo, tok);
        let lc = peeled_of_quiet(repo, l).ok_or(None)?;
        let rc = peeled_of_quiet(repo, r).ok_or(None)?;
        sel.args
            .push(CmdArg::Rev(pending(repo, l, l, lc, !negated)));
        sel.args
            .push(CmdArg::Rev(pending(repo, r, r, rc, negated)));
        return Ok(());
    }
    let id = peeled_of(repo, tok).ok_or(None)?;
    sel.args
        .push(CmdArg::Rev(pending(repo, cmdline, tok, id, negated)));
    Ok(())
}

/// `handle_dotdot_1()`'s share of `get_oid_basic()`'s ambiguity warning for a
/// range operand, plus the guard that keeps the resolution which follows from
/// adding a second one.
///
/// The two things have to happen together. git resolves a range's endpoints in
/// one `||`-joined pair:
///
/// ```c
/// if (repo_get_oid_with_context(revs->repo, a_name, oc_flags, &a_oid, a_oc) ||
///     repo_get_oid_with_context(revs->repo, b_name, oc_flags, &b_oid, b_oc))
///         return -1;
/// a_obj = parse_object(revs->repo, &a_oid);
/// b_obj = parse_object(revs->repo, &b_oid);
/// ```
///
/// — so *both* endpoints are resolved, and both warn, before either object is
/// looked up. [`peeled_of`] cannot reproduce that on its own: it fails on the
/// left endpoint the moment that endpoint's object is missing, which for a
/// full-length hex is exactly the case that warns, and the right endpoint then
/// never resolves and never warns.
/// [`crate::objname::warn_dotdot_endpoints`] carries the `||`'s own
/// short-circuit — a left endpoint that does not resolve *at all* still stops
/// the right one.
///
/// The endpoint resolutions that follow must therefore be quiet — see
/// [`peeled_of_quiet`]. `AmbiguityWarnings` cannot do that job: its switch is
/// `warn_on_object_refname_ambiguity`, which git reads only in
/// `get_oid_basic()`'s full-hex branch, so it leaves the plain-name warning on
/// and the count doubles for `fast-export dup..main`.
fn warn_range_once(repo: &gix::Repository, tok: &str) {
    crate::objname::warn_dotdot_endpoints(repo, tok);
}

/// Build one [`Pending`], dwimming the name git's `add_rev_cmdline` records.
fn pending(
    repo: &gix::Repository,
    cmdline_name: &str,
    pending_name: &str,
    commit: ObjectId,
    negated: bool,
) -> Pending {
    Pending {
        dwim: dwim_ref(repo, cmdline_name),
        pending_name: BString::from(pending_name),
        commit,
        kind: kind_of(repo, commit),
        negated,
    }
}

/// Drop repeated ids, keeping the first occurrence and the surrounding order.
///
/// git gets this from the `SEEN` flag it sets while draining `revs->pending`:
/// the first mention of an object is the one that counts, and the pending order
/// the tie-breaks depend on survives.
fn dedup_first_wins(ids: &mut Vec<ObjectId>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
}

/// git's `sort_in_topological_order()` (commit.c:945-1054), the sort every
/// `fast-export` stream comes out of.
///
/// `cmd_fast_export()` sets `revs.topo_order = 1` (builtin/fast-export.c:1377),
/// and with no commit-graph to supply generation numbers `setup_revisions()`
/// turns that into `revs->limited = 1`:
///
/// ```c
/// if (revs->topo_order && !generation_numbers_enabled(the_repository))
///         revs->limited = 1;
/// ```
///
/// (revision.c:3157-3158) — so `prepare_revision_walk()` takes the
/// `limit_list()` + `sort_in_topological_order()` branch and never
/// `init_topo_walk()` (revision.c:4011-4017).
///
/// The function is reproduced here because of what it does **not** contain:
/// there is no `first_parent_only` test anywhere in it. `limit_list()` already
/// chose the members of the list; this only orders them, and it counts
/// in-degrees and enqueues parents over the *whole* parent list:
///
/// ```c
/// for (next = orig; next; next = next->next) {
///         struct commit_list *parents = next->item->parents;
///         while (parents) {
///                 struct commit *parent = parents->item;
///                 int *pi = indegree_slab_at(&indegree, parent);
///                 if (*pi)
///                         (*pi)++;
///                 parents = parents->next;
///         }
/// }
/// ```
///
/// `if (*pi)` is what keeps it to the list: the slab is 0 for every commit
/// `limit_list()` left out, and the emission loop skips those the same way.
///
/// The queue is git's `prio_queue`, which is a **LIFO stack** while
/// `compare == NULL` (prio-queue.c:49 and 86) — that is `REV_SORT_IN_GRAPH_ORDER`,
/// i.e. plain `--topo-order`. The seed is therefore reversed
/// (`prio_queue_reverse`) so the tips come back out in list order, exactly the
/// comment git leaves there. `--date-order` installs
/// `compare_commits_by_commit_date` instead (commit.c:930-940), making it a
/// newest-first heap with insertion order breaking ties (prio-queue.c:4-11), and
/// is left un-reversed.
/// The commit-graft table applied where `parse_commit_buffer()` applies it.
///
/// git registers `.git/shallow` through `register_shallow()` and `info/grafts`
/// through `read_graft_line()`, and `parse_commit_buffer()` (commit.c:554-590)
/// then hands *every* walker the substituted parent list — which is why a
/// shallow clone's boundary commit simply has no parents and nothing ever goes
/// looking for the commit the clone did not fetch.
///
/// gix keeps that table in `gix_revwalk::Graph`, which the simple walk reaches
/// through `Simple::grafts()`; the topological walk takes a bare
/// `gix_object::Find` and has no table of its own. Rewriting the parent headers
/// on the way out of the object database gives that walk the same view, without
/// a skip predicate — which could only ever *drop* a parent, and so cannot
/// express a graft line that names different ones.
struct GraftedCommits<'a> {
    repo: &'a gix::Repository,
    grafts: std::sync::Arc<gix::revwalk::graft::Table>,
}

impl gix::objs::Find for GraftedCommits<'_> {
    fn try_find<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> std::result::Result<Option<gix::objs::Data<'a>>, gix::objs::find::Error> {
        let Some(parents) = self.grafts.parents_of(id).map(<[_]>::to_vec) else {
            return gix::objs::Find::try_find(self.repo, id, buffer);
        };
        let mut original = Vec::new();
        let Some(found) = gix::objs::Find::try_find(self.repo, id, &mut original)? else {
            return Ok(None);
        };
        let (kind, hash_kind) = (found.kind, found.object_hash);
        buffer.clear();
        if kind != gix::object::Kind::Commit {
            buffer.extend_from_slice(found.data);
            return Ok(Some(gix::objs::Data::new(buffer, kind, hash_kind)));
        }
        // A commit header opens with its `tree` line and every `parent` line,
        // and the graft replaces exactly that run — `author` onward is copied
        // through untouched.
        let data = found.data;
        let mut pos = 0usize;
        while pos < data.len() {
            let end = data[pos..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(data.len(), |n| pos + n + 1);
            let line = &data[pos..end];
            if line.starts_with(b"parent ") {
                pos = end;
            } else if line.starts_with(b"tree ") {
                buffer.extend_from_slice(line);
                pos = end;
            } else {
                break;
            }
        }
        for p in &parents {
            buffer.extend_from_slice(b"parent ");
            buffer.extend_from_slice(p.to_hex().to_string().as_bytes());
            buffer.push(b'\n');
        }
        buffer.extend_from_slice(&data[pos..]);
        Ok(Some(gix::objs::Data::new(buffer, gix::object::Kind::Commit, hash_kind)))
    }
}

pub(super) fn sort_in_topological_order(
    list: Vec<gix::traverse::commit::Info>,
    order: Order,
) -> Vec<gix::traverse::commit::Info> {
    if list.is_empty() {
        return list;
    }
    let info_of: HashMap<ObjectId, &gix::traverse::commit::Info> =
        list.iter().map(|i| (i.id, i)).collect();

    // "Mark them and clear the indegree", then "update the indegree". A commit
    // outside the list has no slab entry at all, which is git's implicit 0.
    let mut indegree: HashMap<ObjectId, usize> = list.iter().map(|i| (i.id, 1)).collect();
    for info in &list {
        for parent in info.parent_ids.iter() {
            if let Some(pi) = indegree.get_mut(parent) {
                if *pi != 0 {
                    *pi += 1;
                }
            }
        }
    }

    // "find the tips": the list members nothing else in the list reaches.
    let mut queue = TopoQueue::new(order);
    for info in &list {
        if indegree.get(&info.id) == Some(&1) {
            queue.put(info);
        }
    }
    queue.reverse_if_lifo();

    let mut out: Vec<gix::traverse::commit::Info> = Vec::with_capacity(list.len());
    while let Some(commit) = queue.get() {
        for parent in commit.parent_ids.iter() {
            let Some(pi) = indegree.get_mut(parent) else {
                continue;
            };
            if *pi == 0 {
                continue;
            }
            *pi -= 1;
            // "parents are only enqueued for emission when all their children
            // have been emitted thereby guaranteeing topological order."
            if *pi == 1 {
                queue.put(info_of[parent]);
            }
        }
        indegree.insert(commit.id, 0);
        out.push(commit.clone());
    }
    out
}

/// git's `prio_queue` (prio-queue.c) in the two shapes
/// [`sort_in_topological_order`] uses it: a LIFO stack for
/// `REV_SORT_IN_GRAPH_ORDER` and a newest-commit-date-first heap for
/// `REV_SORT_BY_COMMIT_DATE`.
enum TopoQueue<'a> {
    /// `queue.compare = NULL`, which `prio_queue_put`/`prio_queue_get` then
    /// treat as a plain stack — append at the end, take from the end.
    Lifo(Vec<&'a gix::traverse::commit::Info>),
    /// `queue.compare = compare_commits_by_commit_date`, with `inserted`
    /// standing in for the entry `ctr` git's `compare()` falls back to.
    ByDate { heap: BinaryHeap<Newest<'a>>, inserted: u64 },
}

impl<'a> TopoQueue<'a> {
    fn new(order: Order) -> Self {
        match order {
            Order::Topo => TopoQueue::Lifo(Vec::new()),
            Order::Date => TopoQueue::ByDate { heap: BinaryHeap::new(), inserted: 0 },
        }
    }

    fn put(&mut self, info: &'a gix::traverse::commit::Info) {
        match self {
            TopoQueue::Lifo(entries) => entries.push(info),
            TopoQueue::ByDate { heap, inserted } => {
                heap.push(Newest { info, ctr: *inserted });
                *inserted += 1;
            }
        }
    }

    /// `prio_queue_reverse()`, which git calls only for
    /// `REV_SORT_IN_GRAPH_ORDER` — and `BUG()`s on any queue with a `compare`,
    /// which is why the other shape has nothing to do here.
    fn reverse_if_lifo(&mut self) {
        if let TopoQueue::Lifo(entries) = self {
            entries.reverse();
        }
    }

    fn get(&mut self) -> Option<&'a gix::traverse::commit::Info> {
        match self {
            // `return queue->array[--queue->nr].data; /* LIFO */`
            TopoQueue::Lifo(entries) => entries.pop(),
            TopoQueue::ByDate { heap, .. } => heap.pop().map(|e| e.info),
        }
    }
}

/// One heap entry, ordered so that `BinaryHeap`'s *maximum* is the element
/// `prio_queue_get` would return.
///
/// `compare_commits_by_commit_date` (commit.c:930-940) returns -1 for the newer
/// commit and git's `prio_queue` pops its minimum, so the newest date wins; when
/// the comparison is 0 the entry with the smaller insertion counter wins
/// (prio-queue.c:4-11). Both are inverted here because the heap pops the
/// greatest.
struct Newest<'a> {
    info: &'a gix::traverse::commit::Info,
    ctr: u64,
}

impl Ord for Newest<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let (a, b) = (self.info.commit_time.unwrap_or(0), other.info.commit_time.unwrap_or(0));
        a.cmp(&b).then_with(|| other.ctr.cmp(&self.ctr))
    }
}

impl PartialOrd for Newest<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Newest<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Newest<'_> {}

/// An omitted range endpoint means `HEAD`, as in `..main` or `main..`.
fn default_head(s: &str) -> &str {
    if s.is_empty() { "HEAD" } else { s }
}

// ---------------------------------------------------------------------------
// Flag-value parsers (matched byte-for-byte in behaviour to git's)
// ---------------------------------------------------------------------------

/// git's parse-options `OPTION_INTEGER` value parser, used by `--progress`:
/// an optional sign, a base-0 magnitude (`0x…` hex, leading-`0` octal, else
/// decimal), an optional single `k`/`m`/`g` (1024) suffix, and a result that
/// fits a signed C `int`. Returns `None` for anything git rejects with a usage
/// error (empty, non-numeric, bad suffix, trailing junk, out of range).
fn parse_progress_int(s: &str) -> Option<i64> {
    // `strtoimax` skips leading `isspace` before the sign.
    let s = s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let b = s.as_bytes();
    let (neg, mut i) = match b.first() {
        Some(b'+') => (false, 1),
        Some(b'-') => (true, 1),
        _ => (false, 0),
    };
    let radix: u32 = if b[i..].starts_with(b"0x") || b[i..].starts_with(b"0X") {
        i += 2;
        16
    } else if b.get(i) == Some(&b'0') {
        8
    } else {
        10
    };
    let start = i;
    // Checked throughout so an absurdly long value overflows to `None` (a usage
    // error, as git's own range check would give) rather than panicking.
    let mut val: i128 = 0;
    while let Some(d) = b.get(i).and_then(|c| (*c as char).to_digit(radix)) {
        val = val.checked_mul(radix as i128)?.checked_add(d as i128)?;
        i += 1;
    }
    if i == start {
        return None; // no digits consumed
    }
    if let Some(&c) = b.get(i) {
        let mult: i128 = match c {
            b'k' | b'K' => 1024,
            b'm' | b'M' => 1024 * 1024,
            b'g' | b'G' => 1024 * 1024 * 1024,
            _ => return None,
        };
        val = val.checked_mul(mult)?;
        i += 1;
    }
    if i != b.len() {
        return None; // junk after the suffix
    }
    let result = if neg { -val } else { val };
    if result < i32::MIN as i128 || result > i32::MAX as i128 {
        return None;
    }
    Some(result as i64)
}

/// git's `git_parse_signed` as used by rev-list's `--max-count`/`--skip`: an
/// optional sign and base-10 digits, whitespace-trimmed, with nothing else. No
/// hex, no suffix — `0x10` and `3abc` both fail, and git then dies "not an
/// integer".
fn parse_signed_int(s: &str) -> Option<i64> {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
        .parse::<i64>()
        .ok()
}

/// git's `parse_opt_reencode_mode`: `abort`, else a `git_parse_maybe_bool` value
/// (`yes`/`true`/`on`/any non-zero int → yes; `no`/`false`/`off`/`0`/empty → no).
fn parse_reencode(s: &str) -> Option<ReencodeMode> {
    if s.eq_ignore_ascii_case("abort") {
        return Some(ReencodeMode::Abort);
    }
    match s.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(ReencodeMode::Yes),
        "false" | "no" | "off" | "" => Some(ReencodeMode::No),
        // The integer fallback uses base-0 like git_parse_int; only the truth of
        // the value matters, and no fixture commit carries an encoding header, so
        // the resulting mode never changes the emitted stream.
        _ => match parse_progress_int(s) {
            Some(0) => Some(ReencodeMode::No),
            Some(_) => Some(ReencodeMode::Yes),
            None => None,
        },
    }
}

// ---------------------------------------------------------------------------
// Rename/copy/break detection options (`-M`/`-C`/`-B` and long forms)
// ---------------------------------------------------------------------------

/// The outcome of classifying one argument against the diffcore rename family.
enum RenameOpt {
    /// Not a rename/copy/break-detection option — fall through to the main parser.
    Other,
    /// A well-formed member, recorded in the caller's [`diffcore_rename::Options`].
    Ok,
    /// A malformed score: git's `error: <msg>` on stderr, exit 129.
    Usage(&'static str),
}

/// git's `diff_scoreopt_parse` reachable through `fast-export`'s `setup_revisions`.
///
/// The rename/copy/break-detection options are diff options, so git parses them
/// here rather than in `fast-export`'s own option table. A malformed score is
/// git's own message and exit code; a well-formed one lands in `out`, which
/// [`detect_renames`] then hands to `diffcore_rename`.
fn classify_rename_opt(s: &str, out: &mut diffcore_rename::Options) -> RenameOpt {
    // Value-less members: always accepted, never carry a score.
    match s {
        "--find-copies-harder" => {
            out.find_copies_harder = true;
            return RenameOpt::Ok;
        }
        "--no-renames" => {
            out.detect_rename = 0;
            return RenameOpt::Ok;
        }
        "--rename-empty" => {
            out.rename_empty = true;
            return RenameOpt::Ok;
        }
        "--no-rename-empty" => {
            out.rename_empty = false;
            return RenameOpt::Ok;
        }
        // `-D`/`--irreversible-delete` only shortens the *patch* of a deletion, which
        // `fast-export` never prints.
        "--irreversible-delete" | "-D" => return RenameOpt::Ok,
        _ => {}
    }

    // Score-bearing members. Each resolves to a command letter (`M`/`C`/`B`, the
    // last taking an `<n>/<m>` form) and the value slice after the option name.
    let (cmd, val) = if let Some(v) = s.strip_prefix("-M") {
        (b'M', v)
    } else if let Some(v) = s.strip_prefix("-C") {
        (b'C', v)
    } else if let Some(v) = s.strip_prefix("-B") {
        (b'B', v)
    } else if let Some(v) = long_score(s, "--find-renames") {
        (b'M', v)
    } else if let Some(v) = long_score(s, "--find-copies") {
        (b'C', v)
    } else if let Some(v) = long_score(s, "--break-rewrites") {
        (b'B', v)
    } else {
        return RenameOpt::Other;
    };

    if valid_score(val, cmd == b'B') {
        // `-C` twice is `--find-copies-harder` (diff.c's `DIFF_DETECT_COPY` already
        // set), the same rule `diff-pairs` reproduces.
        let (score, _) = diffcore_rename::parse_rename_score(val);
        match cmd {
            b'M' => {
                out.rename_score = score;
                out.detect_rename = diffcore_rename::DETECT_RENAME;
            }
            b'C' => {
                out.rename_score = score;
                if out.detect_rename == diffcore_rename::DETECT_COPY {
                    out.find_copies_harder = true;
                } else {
                    out.detect_rename = diffcore_rename::DETECT_COPY;
                }
            }
            // `-B` splits a rewrite into a delete plus an add before rename detection
            // runs; `diffcore_break()` is not driven from here.
            _ => {}
        }
        RenameOpt::Ok
    } else {
        RenameOpt::Usage(match cmd {
            b'M' => "invalid argument to find-renames",
            b'C' => "invalid argument to find-copies",
            _ => "break-rewrites expects <n>/<m> form",
        })
    }
}

/// The value slice of a long rename option: `Some("")` for the bare `--name`,
/// `Some(v)` for `--name=v`, `None` when `s` is not that option at all.
fn long_score<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    if s == name {
        return Some("");
    }
    s.strip_prefix(name).and_then(|rest| rest.strip_prefix('='))
}

/// git's `diff_scoreopt_parse` leftover check: run `parse_rename_score` over the
/// value and require nothing left, except that a break score may be followed by a
/// second `/`-separated score. Empty (the bare option) is always well-formed.
fn valid_score(val: &str, is_break: bool) -> bool {
    let b = val.as_bytes();
    let mut i = 0;
    consume_rename_score(b, &mut i);
    if !is_break {
        return i == b.len();
    }
    if i == b.len() {
        return true;
    }
    if b[i] != b'/' {
        return false;
    }
    i += 1;
    consume_rename_score(b, &mut i);
    i == b.len()
}

/// git's `parse_rename_score`, reduced to how far it advances: it consumes digits
/// and at most one `.`, stopping (and swallowing) a trailing `%`, and stops at the
/// first other byte. Only the consumed length matters here since this port does
/// not act on the score itself.
fn consume_rename_score(b: &[u8], i: &mut usize) {
    let mut dot = false;
    while *i < b.len() {
        match b[*i] {
            b'.' if !dot => dot = true,
            b'%' => {
                *i += 1;
                break;
            }
            c if c.is_ascii_digit() => {}
            _ => break,
        }
        *i += 1;
    }
}

// ---------------------------------------------------------------------------
// Pathspec classification and path-limited history simplification
// ---------------------------------------------------------------------------

/// A commit's place in git's default history simplification: `treesame` is set
/// when it introduces no change under the pathspec (so it is pruned from the
/// output), and `followed` is the single parent it is TREESAME to, empty for a
/// pruned root.
struct Simpl {
    treesame: bool,
    followed: Vec<ObjectId>,
}

/// [`crate::setup::verify_filename`], reported and turned into git's exit code.
///
/// `first` is git's `diagnose_misspelt_rev`, set only for the argument that failed
/// revision resolution; the ones trailing it were already known to be paths, so
/// they get the plainer wording.
fn verify_filename(arg: &str, first: bool) -> Option<ExitCode> {
    let msg = crate::setup::verify_filename(arg, first)?;
    eprintln!("fatal: {msg}");
    Some(ExitCode::from(128))
}

/// The id of a commit's tree, for the pathspec-restricted TREESAME comparisons.
fn commit_tree_id(repo: &gix::Repository, id: ObjectId) -> Result<ObjectId> {
    Ok(repo.find_object(id)?.peel_to_tree()?.id)
}

/// Whether the diff turning `old` (empty when `None`) into `new` touches any
/// pathspec — the negation of git's TREESAME. Uses the same recursive walk as
/// the emission diff so the two never disagree.
fn diff_matches(
    repo: &gix::Repository,
    old: Option<ObjectId>,
    new: ObjectId,
    specs: &super::log::PathspecMatcher,
) -> Result<bool> {
    let changes = collect(repo, old, Some(new), false)?;
    Ok(changes.iter().any(|c| specs.matches(c.path.as_bstr())))
}

/// git's `rewrite_one`: replace a parent (or a ref target) with the nearest
/// shown ancestor by following first parents through the pruned (TREESAME) run.
/// `None` means the run reached a pruned root, so the link is dropped entirely.
fn rewrite_one(mut id: ObjectId, simpl: &HashMap<ObjectId, Simpl>) -> Option<ObjectId> {
    // The parent chain strictly shrinks, so `simpl.len() + 1` steps always
    // terminate; the bound is belt-and-braces against a malformed graph.
    for _ in 0..=simpl.len() {
        match simpl.get(&id) {
            // Outside the walked set (e.g. a boundary): treat as shown.
            None => return Some(id),
            Some(s) if !s.treesame => return Some(id),
            Some(s) => {
                let p = s.followed.first()?;
                id = *p
            },
        }
    }
    Some(id)
}

/// Resolve a revision to the id of the commit it names, peeling tags.
///
/// `handle_revision_arg_1()` reaches `repo_get_oid_with_context()` once for each
/// name it takes off the command line — the single operand, or each endpoint of
/// a range — so this is where [`crate::objname::resolve`] belongs and where
/// `get_oid_basic()`'s `warning: refname … is ambiguous.` is emitted. Resolving
/// through it rather than `rev_parse_single()` also keeps git's ordering: a
/// full-length hex is decoded without asking the object database, so an id whose
/// object is missing gets past this and fails at the `parse_object()` below,
/// which is what `get_reference()`'s `bad object` diagnostic reports on.
fn peeled_of(repo: &gix::Repository, spec: &str) -> Option<ObjectId> {
    peeled(repo, crate::objname::resolve(repo, spec)?)
}

/// [`peeled_of`] for a range endpoint, which [`warn_range_once`] has already
/// warned about as part of the token — git resolves each endpoint once.
fn peeled_of_quiet(repo: &gix::Repository, spec: &str) -> Option<ObjectId> {
    peeled(repo, crate::objname::resolve_quiet(repo, spec)?)
}

/// `id` peeled through any tags. `handle_revision_arg()` pends whatever object
/// a name resolves to, so a blob or a tree (or a tag of one) is accepted here;
/// the walk and `get_tags_and_duplicates()` are what drop it later.
fn peeled(repo: &gix::Repository, id: ObjectId) -> Option<ObjectId> {
    Some(repo.find_object(id).ok()?.peel_tags_to_end().ok()?.id)
}

/// The type of an object already found to exist.
fn kind_of(repo: &gix::Repository, id: ObjectId) -> gix::object::Kind {
    repo.find_header(id).map_or(gix::object::Kind::Commit, |h| h.kind())
}

/// git's `repo_dwim_ref`: the fully-resolved ref name a spec names, if any.
///
/// Symrefs are followed to their final target, which is why `HEAD` on an attached
/// worktree labels commits `refs/heads/<branch>` rather than `HEAD`.
fn dwim_ref(repo: &gix::Repository, spec: &str) -> Option<(BString, ObjectId)> {
    let mut reference = repo.try_find_reference(spec).ok().flatten()?;
    while let Some(Ok(next)) = reference.follow() {
        reference = next;
    }
    let name = reference.name().as_bstr().to_owned();
    let target = match reference.target() {
        gix::refs::TargetRef::Object(id) => id.to_owned(),
        gix::refs::TargetRef::Symbolic(_) => return None,
    };
    Some((name, target))
}

/// git's `add_reflogs_to_pending()` (revision.c:1735-1747): every object a
/// reflog ever pointed at becomes an unnamed tip.
///
/// The walk is over the reflogs themselves, not over the references —
/// `refs_for_each_reflog()` of the current worktree's store, then of every other
/// worktree's (`add_other_reflogs_to_pending()`, revision.c:1716-1733), with
/// names spelled through `strbuf_worktree_ref()` — which
/// [`crate::refstore::reflog_names`] lists for either ref storage format.
/// `handle_one_reflog_ent()` (revision.c:1688-1699) takes both ids of an entry;
/// `handle_one_reflog_commit()` (revision.c:1670-1686) skips the null id and
/// warns once per reflog about one that names no object.
fn collect_reflog_tips(repo: &gix::Repository, tips: &mut Vec<ObjectId>) -> Result<()> {
    for name in crate::refstore::reflog_names(repo, true)? {
        let name = name.to_string();
        let mut warned_bad_reflog = false;
        crate::refstore::for_each_reflog_entry(repo, &name, false, |entry| {
            for id in [entry.old_oid, entry.new_oid] {
                if id.is_null() {
                    continue;
                }
                match repo.find_object(id) {
                    Ok(object) => {
                        if let Ok(commit) = object.peel_to_commit() {
                            tips.push(commit.id);
                        }
                    }
                    Err(_) if !warned_bad_reflog => {
                        eprintln!("warning: reflog of '{name}' references pruned commits");
                        warned_bad_reflog = true;
                    }
                    Err(_) => {}
                }
            }
            std::ops::ControlFlow::Continue(())
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Anonymization (`--anonymize`)
// ---------------------------------------------------------------------------

/// git's anonymization tables: one generated token per distinct input, handed out
/// in the order the stream first mentions it.
#[derive(Default)]
struct Anon {
    /// `anonymized_seeds`, the table `--anonymize-map=<from>[:<to>]` fills.
    ///
    /// ```c
    /// /* First check if it's a token the user configured manually... */
    /// if (anonymized_seeds.cmpfn)
    ///         ret = hashmap_get_entry(&anonymized_seeds, &key, hash, &key);
    /// ```
    ///
    /// (`builtin/fast-export.c:161-164`.) It is consulted by every
    /// `anonymize_str()` caller — path and ref components, idents, object ids and
    /// tag messages — ahead of that caller's own table, and a hit is *not* copied
    /// into it, so a seeded token never advances the `<prefix><n>` counter that
    /// numbers the generated ones.
    seeds: HashMap<BString, BString>,
    refs: HashMap<BString, BString>,
    paths: HashMap<BString, BString>,
    idents: HashMap<BString, BString>,
    oids: HashMap<ObjectId, BString>,
    tag_messages: HashMap<BString, BString>,
    blob_counter: u32,
    message_counter: u32,
}

impl Anon {
    /// git's `anonymize_refname`: the `refs/heads/`-style prefix survives, every
    /// remaining component becomes `ref<n>` from one shared counter.
    fn refname(&mut self, name: &BStr) -> BString {
        const PREFIXES: [&[u8]; 4] = [
            b"refs/heads/".as_slice(),
            b"refs/tags/".as_slice(),
            b"refs/remotes/".as_slice(),
            b"refs/".as_slice(),
        ];
        let raw: &[u8] = name;
        let mut out = BString::default();
        let mut rest = raw;
        for p in PREFIXES {
            if let Some(r) = raw.strip_prefix(p) {
                out.extend_from_slice(p);
                rest = r;
                break;
            }
        }
        Self::map_components(&self.seeds, &mut self.refs, rest, "ref", &mut out);
        out
    }

    /// git's `anonymize_path`: each `/`-separated component is mapped on its own,
    /// so shared directories keep sharing a generated name.
    fn path(&mut self, path: &BStr) -> BString {
        let mut out = BString::default();
        Self::map_components(&self.seeds, &mut self.paths, path, "path", &mut out);
        out
    }

    /// git's `anonymize_path`: rewrite every `/`-separated component through
    /// `table`, minting `<prefix><n>` for components never seen before. `n` is the
    /// table size, so tokens are handed out in first-mention order across the whole
    /// stream.
    ///
    /// ```c
    /// while (*path) {
    ///         const char *end_of_component = strchrnul(path, '/');
    ///         size_t len = end_of_component - path;
    ///         const char *c = anonymize_str(map, generate, path, len);
    ///         strbuf_addstr(out, c);
    ///         path = end_of_component;
    ///         if (*path)
    ///                 strbuf_addch(out, *path++);
    /// }
    /// ```
    ///
    /// The loop tests the *remaining* string, not a component count, so it mints
    /// nothing at all for an empty input and nothing after a trailing `/`. Both
    /// matter: `--reflog` labels a commit it reached through no ref with an empty
    /// refname, and anonymizing it has to leave it empty rather than invent a
    /// `ref0` that the stream then carries.
    fn map_components(
        seeds: &HashMap<BString, BString>,
        table: &mut HashMap<BString, BString>,
        mut path: &[u8],
        prefix: &str,
        out: &mut BString,
    ) {
        while !path.is_empty() {
            let end = path.iter().position(|b| *b == b'/').unwrap_or(path.len());
            let key = BString::from(path[..end].to_vec());
            match seeds.get(&key) {
                Some(seeded) => out.extend_from_slice(seeded),
                None => {
                    if !table.contains_key(&key) {
                        let value = BString::from(format!("{prefix}{}", table.len()));
                        table.insert(key.clone(), value);
                    }
                    out.extend_from_slice(&table[&key]);
                }
            }
            path = &path[end..];
            if let Some((separator, rest)) = path.split_first() {
                out.push(*separator);
                path = rest;
            }
        }
    }

    /// `<name> <<email>>` becomes `User <n> <user<n>@example.com>`; the timestamp
    /// is left alone, as git does.
    fn ident(&mut self, ident: &[u8]) -> BString {
        let key = BString::from(ident.to_vec());
        if let Some(seeded) = self.seeds.get(&key) {
            return seeded.clone();
        }
        let next = self.idents.len();
        self.idents
            .entry(key)
            .or_insert_with(|| BString::from(format!("User {next} <user{next}@example.com>")))
            .clone()
    }

    /// git's `anonymize_oid`: each distinct object id is replaced with a decimal
    /// counter, zero-padded to the hash's hex width, handed out from 1 in
    /// first-mention order. Used for `--no-data` blob refs and gitlink entries,
    /// where the stream names an object by hash rather than by mark.
    fn oid(&mut self, id: ObjectId) -> BString {
        // `anonymize_oid()` seeds its lookup with the *hex* of the id, so that is
        // the token `--anonymize-map` has to match.
        if let Some(seeded) = self.seeds.get(id.to_hex().to_string().as_bytes().as_bstr()) {
            return seeded.clone();
        }
        let width = id.kind().len_in_hex();
        let next = self.oids.len() + 1;
        self.oids
            .entry(id)
            .or_insert_with(|| BString::from(format!("{next:0width$}")))
            .clone()
    }

    fn blob(&mut self) -> Vec<u8> {
        let n = self.blob_counter;
        self.blob_counter += 1;
        format!("anonymous blob {n}").into_bytes()
    }

    fn message(&mut self) -> Vec<u8> {
        let n = self.message_counter;
        self.message_counter += 1;
        format!("subject {n}\n\nbody\n").into_bytes()
    }

    /// git's tag-message anonymization goes through `anonymize_str(&tags, …)`
    /// (fast-export.c:937-940), so it is keyed on the original message rather
    /// than being a bare counter like a commit message or a blob: two tags
    /// carrying the same text — or one tag emitted twice because two selectors
    /// named it — get the *same* generated string.
    fn tag_message(&mut self, original: &[u8]) -> Vec<u8> {
        let key = BString::from(original.to_vec());
        if let Some(seeded) = self.seeds.get(&key) {
            return seeded.clone().into();
        }
        let next = self.tag_messages.len();
        self.tag_messages
            .entry(key)
            .or_insert_with(|| BString::from(format!("tag message {next}")))
            .clone()
            .into()
    }
}

/// Mutable stream state shared by the blob/commit/tag emitters.
struct State {
    out: Vec<u8>,
    /// Mark assigned to every already-exported blob, commit and (with
    /// `--mark-tags`) tag object.
    marks: HashMap<ObjectId, u32>,
    /// Every object handed to `add_decoration()`, in that order, with the mark it
    /// was given and whether it is a commit — everything [`export_marks`] needs to
    /// rebuild git's decoration table and walk it in slot order.
    decorated: Vec<(ObjectId, u32, bool)>,
    last_mark: u32,
    /// git's `show_progress` counter: one tick per exported blob and commit.
    counter: u64,
    /// Every ref name that has appeared as a `commit`/`reset` label, before
    /// anonymization. A cmdline ref missing from this set needs a trailing
    /// `reset` so the importer still updates it.
    labels: std::collections::HashSet<BString>,
    anon: Anon,
}

impl State {
    /// git's `mark_next_object`.
    fn next_mark(&mut self, id: ObjectId) -> u32 {
        self.last_mark += 1;
        self.marks.insert(id, self.last_mark);
        // `add_decoration(&idnums, object, mark)` — the object's *type* is what
        // `export_marks()` filters on, and its position in the table is what decides
        // the order the file comes out in.
        self.decorated.push((id, self.last_mark, false));
        self.last_mark
    }

    /// The last mark handed out belongs to a commit, so `export_marks()` will
    /// print it — git reads `deco->base->type == 1` off the object itself.
    fn mark_is_commit(&mut self) {
        if let Some(last) = self.decorated.last_mut() {
            last.2 = true;
        }
    }

    /// git's `show_progress`, called after each exported blob and commit.
    ///
    /// git guards on `progress` being non-zero, then tests `counter % progress`.
    /// The value is a C `int`, so a negative `--progress` is legal and, because
    /// `counter % -1 == 0` for every counter, prints a line after every object —
    /// reproduced here with a signed remainder.
    fn tick(&mut self, opts: &Opts) {
        self.counter += 1;
        if let Some(n) = opts.progress {
            if n != 0 && (self.counter as i64) % n == 0 {
                self.out
                    .extend_from_slice(format!("progress {} objects\n", self.counter).as_bytes());
            }
        }
    }

    /// The ref name as it should appear in the stream: `--refspec` renaming first
    /// (git applies it while collecting refs), then `--anonymize` token mapping.
    fn anon_refname(&mut self, opts: &Opts, name: &BStr) -> BString {
        let mapped = apply_refspec(&opts.refspecs, name);
        if opts.anonymize {
            self.anon.refname(mapped.as_bstr())
        } else {
            mapped
        }
    }

    /// The `author`/`committer`/`tagger` line as it should appear in the stream.
    fn anon_ident_line(&mut self, opts: &Opts, line: &[u8]) -> Vec<u8> {
        if !opts.anonymize {
            return line.to_vec();
        }
        // `<keyword> <name> <<email>> <timestamp> <tz>`
        let Some(kw_end) = line.iter().position(|b| *b == b' ') else {
            return line.to_vec();
        };
        let Some(gt) = line.iter().rposition(|b| *b == b'>') else {
            return line.to_vec();
        };
        let mut out = line[..=kw_end].to_vec();
        out.extend_from_slice(&self.anon.ident(&line[kw_end + 1..=gt]));
        out.extend_from_slice(&line[gt + 1..]);
        out
    }
}

/// git's `apply_refspec`: map a ref name through the first matching `--refspec`,
/// or return it unchanged when none matches (`query_refspecs` returning non-zero).
///
/// Supports the two forms git's refspec grammar produces here: an exact
/// `<src>:<dst>` and a single-`*` wildcard `<pre>*<suf>:<pre2>*<suf2>`, each with
/// an optional leading `+` (force flag, inert for output). The captured middle of
/// a wildcard source is substituted into the destination's `*`.
fn apply_refspec(specs: &[BString], name: &BStr) -> BString {
    let nb: &[u8] = name;
    for spec in specs {
        let raw: &[u8] = spec;
        let raw = raw.strip_prefix(b"+").unwrap_or(raw);
        let Some(colon) = raw.iter().position(|b| *b == b':') else {
            continue;
        };
        let (src, dst) = (&raw[..colon], &raw[colon + 1..]);
        match (
            src.iter().position(|b| *b == b'*'),
            dst.iter().position(|b| *b == b'*'),
        ) {
            (Some(si), Some(di)) => {
                let (spre, ssuf) = (&src[..si], &src[si + 1..]);
                if nb.len() >= spre.len() + ssuf.len()
                    && nb.starts_with(spre)
                    && nb.ends_with(ssuf)
                {
                    let mid = &nb[spre.len()..nb.len() - ssuf.len()];
                    let mut out = BString::from(dst[..di].to_vec());
                    out.extend_from_slice(mid);
                    out.extend_from_slice(&dst[di + 1..]);
                    return out;
                }
            }
            _ => {
                if src == nb {
                    return BString::from(dst.to_vec());
                }
            }
        }
    }
    name.to_owned()
}

/// Emit one commit: its new blobs first, then the `commit` stanza.
///
/// `specs` is empty unless a pathspec is in force; when set, only changes
/// matching it are exported. `override_parents`, present under path limiting,
/// supplies the rewritten parent list (nearest shown ancestors) that git diffs
/// and links against in place of the commit's literal parents.
fn emit_commit(
    repo: &gix::Repository,
    info: &gix::traverse::commit::Info,
    opts: &Opts,
    sources: &HashMap<ObjectId, BString>,
    st: &mut State,
    specs: Option<&super::log::PathspecMatcher>,
    override_parents: Option<&[ObjectId]>,
) -> Result<Option<Fatal>> {
    let id = info.id;
    // Already exported — typically seeded by `--import-marks`. git's `handle_commit`
    // returns at `get_object_mark` before emitting anything, so this commit's blobs,
    // stanza and mark are all skipped and its ref is left to the trailing `reset`.
    if st.marks.contains_key(&id) {
        return Ok(None);
    }
    let data = repo.find_object(id)?.data.clone();
    let (headers, message) = split_object(&data);
    let tree = header_value(headers, b"tree")
        .ok_or_else(|| anyhow!("commit {id} has no tree header"))?;
    let tree = ObjectId::from_hex(tree).map_err(|e| anyhow!("commit {id}: bad tree id: {e}"))?;
    let author = header_line(headers, b"author")
        .ok_or_else(|| anyhow!("commit {id} has no author header"))?;
    let committer = header_line(headers, b"committer")
        .ok_or_else(|| anyhow!("commit {id} has no committer header"))?;
    let parents: Vec<ObjectId> = match override_parents {
        Some(ps) => ps.to_vec(),
        None => info.parent_ids.iter().copied().collect(),
    };

    // `handle_commit` (fast-export.c:716-730) reads the `encoding` header from the
    // lines after `committer`, then the `gpgsig`/`gpgsig-sha256` signatures from
    // the lines after that, so both are looked up as it does. What to do with them
    // is decided below, in the order git writes the stanza.
    let (encoding, signatures) = commit_encoding_and_signatures(headers);

    // git's `handle_commit` picks the diff base from one condition:
    //
    //     if (commit->parents &&
    //         (get_object_mark(&commit->parents->item->object) != 0 ||
    //          reference_excluded_commits) &&
    //         !full_tree)
    //             diff_tree_oid(<first parent's tree>, <this tree>, ...);
    //     else
    //             diff_root_tree_oid(<this tree>, ...);
    //
    // so an *unmarked* first parent normally forces the root diff — the importer
    // has never seen that commit, and a delta against it would not apply. Under
    // `--reference-excluded-parents` the stanza names that parent by raw object
    // id instead of dropping it, which means the importer *does* resolve it, so
    // the same option flips this choice back to the incremental diff. Emitting a
    // full tree there would repeat every path the excluded parent already has.
    let base = if opts.full_tree {
        None
    } else {
        match parents.first() {
            Some(p) if st.marks.contains_key(p) || opts.reference_excluded_parents => {
                Some(repo.find_object(*p)?.peel_to_tree()?.id)
            }
            _ => None,
        }
    };
    let mut changes = collect(repo, base, Some(tree), opts.rename.find_copies_harder)?;
    // Under a pathspec, `show_filemodify` only emits — and only exports blobs for
    // — changes matching it, exactly as git's diff is pathspec-limited.
    if let Some(specs) = specs {
        changes.retain(|c| specs.matches(c.path.as_bstr()));
    }

    // git exports every referenced blob before the commit that first names it,
    // walking the diff queue in order.
    if !opts.no_data {
        for c in &changes {
            if let Some(new) = c.new {
                if new.mode.kind() != EntryKind::Commit {
                    emit_blob(repo, new.id, opts, st)?;
                }
            }
        }
    }

    // A commit reached only through `--reflog` has no name; git prints an empty one.
    let source = sources.get(&id).cloned().unwrap_or_default();
    st.labels.insert(source.clone());
    let refname = st.anon_refname(opts, source.as_bstr());

    let mark = st.next_mark(id);
    st.mark_is_commit();

    // `printf("data %u\n%s", strlen(message), message)`: the body is a C string,
    // so it ends at its first NUL.
    let message = message.split(|b| *b == 0).next().unwrap_or_default();
    // fast-export.c:772-790: an anonymized stream replaces the message outright;
    // otherwise a commit that declares its own encoding is re-encoded to UTF-8
    // (`reencode_string()`, which hands back NULL when iconv cannot convert it and
    // so leaves the message and its `encoding` header as they were), kept, or
    // refused before anything of its stanza is printed.
    let reencoded: Option<Vec<u8>> = if opts.anonymize {
        Some(st.anon.message())
    } else if let Some(encoding) = encoding {
        match opts.reencode {
            ReencodeMode::Yes => super::mailinfo::reencode(message, &encoding.to_str_lossy(), "UTF-8"),
            ReencodeMode::No => None,
            ReencodeMode::Abort => {
                let encoding = encoding.to_str_lossy();
                return Ok(Some(Fatal(format!(
                    "encountered commit-specific encoding {encoding} in commit {id}; \
                     use --reencode=[yes|no] to handle it"
                ))));
            }
        }
    } else {
        None
    };

    if parents.is_empty() {
        st.out.extend_from_slice(b"reset ");
        st.out.extend_from_slice(&refname);
        st.out.push(b'\n');
    }
    st.out.extend_from_slice(b"commit ");
    st.out.extend_from_slice(&refname);
    st.out
        .extend_from_slice(format!("\nmark :{mark}\n").as_bytes());
    if opts.show_original_ids {
        st.out
            .extend_from_slice(format!("original-oid {id}\n").as_bytes());
    }
    // The stanza prints `author` then `committer`, but `handle_commit` anonymizes
    // them the other way round:
    //
    //     anonymize_ident_line(&committer, &committer_end);
    //     anonymize_ident_line(&author, &author_end);
    //
    // and the generated tokens are handed out in call order, so on a commit whose
    // two identities differ the committer is `User 0` and the author `User 1`.
    let committer = st.anon_ident_line(opts, committer);
    let author = st.anon_ident_line(opts, author);
    st.out.extend_from_slice(&author);
    st.out.push(b'\n');
    st.out.extend_from_slice(&committer);
    st.out.push(b'\n');
    // fast-export.c:802-832: the signatures come after the idents, so an `abort`
    // dies with the stanza's head already written.
    if !signatures.is_empty() {
        match opts.signed_commits {
            SignedMode::WarnVerbatim | SignedMode::Verbatim => {
                if opts.signed_commits == SignedMode::WarnVerbatim {
                    eprintln!(
                        "warning: exporting {} signature(s) for commit {id}",
                        signatures.len()
                    );
                }
                // `print_signature()` (fast-export.c:651-661).
                for (signature, hash) in &signatures {
                    st.out.extend_from_slice(
                        format!(
                            "gpgsig {hash} {}\ndata {}\n",
                            signature_format(signature),
                            signature.len()
                        )
                        .as_bytes(),
                    );
                    st.out.extend_from_slice(signature);
                    st.out.push(b'\n');
                }
            }
            SignedMode::WarnStrip => {
                eprintln!("warning: stripping signature(s) from commit {id}");
            }
            SignedMode::Strip => {}
            SignedMode::Abort => {
                return Ok(Some(Fatal(format!(
                    "encountered signed commit {id}; use --signed-commits=<mode> to handle it"
                ))));
            }
        }
    }
    if let (None, Some(encoding)) = (&reencoded, encoding) {
        st.out.extend_from_slice(b"encoding ");
        st.out.extend_from_slice(encoding);
        st.out.push(b'\n');
    }
    let message: &[u8] = reencoded.as_deref().unwrap_or(message);
    st.out
        .extend_from_slice(format!("data {}\n", message.len()).as_bytes());
    st.out.extend_from_slice(message);

    // Parents that were not exported are skipped entirely, unless
    // `--reference-excluded-parents` asks git to name them by raw object id; the
    // first *printed* parent is `from`, the rest are `merge`.
    let mut printed = 0usize;
    for p in &parents {
        let reference: BString = match st.marks.get(p).copied() {
            Some(pmark) => BString::from(format!(":{pmark}")),
            // `printf("%s\n", anonymize ? anonymize_oid(...) : oid_to_hex(...))`:
            // a raw id would leak real history through an anonymized stream, so
            // git hands it to the same sequential-fake-id table `--no-data` blobs
            // and gitlinks use.
            None if opts.reference_excluded_parents => {
                if opts.anonymize {
                    st.anon.oid(*p)
                } else {
                    BString::from(p.to_hex().to_string())
                }
            }
            None => continue,
        };
        st.out
            .extend_from_slice(if printed == 0 { b"from " } else { b"merge " });
        st.out.extend_from_slice(&reference);
        st.out.push(b'\n');
        printed += 1;
    }

    if opts.full_tree {
        st.out.extend_from_slice(b"deleteall\n");
    }
    // `show_filemodify` reorders the whole diff queue before rendering it
    // (`QSORT(q->queue, q->nr, depth_first)`, fast-export.c:445) — after the blob
    // export above, which is why the mark numbers still follow tree order.
    // `diffcore_std()` runs before `show_filemodify` sees the queue, so
    // `-M`/`-C` turn add/delete pairs into the `R`/`C` stanzas below.
    detect_renames(repo, &mut changes, opts);
    changes.sort_by(depth_first);
    // `struct string_list *changed` — the paths already written in this commit, which
    // is what stops a rename from being declared against a source the same commit
    // has already rewritten.
    let mut changed: std::collections::BTreeSet<BString> = Default::default();
    for c in &changes {
        render_change(c, opts, st, &mut changed)?;
    }
    st.out.push(b'\n');
    st.tick(opts);
    Ok(None)
}

/// git's `export_blob`: a `blob` stanza, once per distinct object.
fn emit_blob(repo: &gix::Repository, id: ObjectId, opts: &Opts, st: &mut State) -> Result<()> {
    if st.marks.contains_key(&id) {
        return Ok(());
    }
    let data = if opts.anonymize {
        st.anon.blob()
    } else {
        repo.find_object(id)?.data.clone()
    };
    let mark = st.next_mark(id);
    st.out
        .extend_from_slice(format!("blob\nmark :{mark}\n").as_bytes());
    if opts.show_original_ids {
        st.out
            .extend_from_slice(format!("original-oid {id}\n").as_bytes());
    }
    st.out
        .extend_from_slice(format!("data {}\n", data.len()).as_bytes());
    st.out.extend_from_slice(&data);
    st.out.push(b'\n');
    st.tick(opts);
    Ok(())
}

/// git's `handle_tag`: the `tag` stanza for an annotated tag.
fn emit_tag(
    repo: &gix::Repository,
    full_name: &BStr,
    tag_id: ObjectId,
    opts: &Opts,
    st: &mut State,
    simpl: &HashMap<ObjectId, Simpl>,
) -> Result<Option<Fatal>> {
    use gix::object::Kind;

    // `handle_tag` has no "already exported" guard of any kind: unlike
    // `export_blob` and `handle_commit`, it never consults `get_object_mark` on
    // the tag itself. A tag reached twice is written twice, and under
    // `--mark-tags` `mark_next_object` (fast-export.c:1015) hands the second copy
    // a *fresh* mark — verified against stock with a marks file naming the tag
    // object, which git re-marks and re-emits regardless. `export_marks` only
    // dumps commit marks, so a tag mark cannot come back through
    // `--import-marks` in the first place.
    let data = repo.find_object(tag_id)?.data.clone();
    let (headers, mut message) = split_object(&data);
    let tagged_of = |headers: &[u8], id: ObjectId| -> Result<ObjectId> {
        let hex = header_value(headers, b"object")
            .ok_or_else(|| anyhow!("tag {id} has no object header"))?;
        ObjectId::from_hex(hex).map_err(|e| anyhow!("tag {id}: {e}"))
    };
    let tagged = tagged_of(headers, tag_id)?;
    let tagged_kind = repo.find_header(tagged)?.kind();

    // ```c
    // tagged = tag->tagged;
    // while (tagged->type == OBJ_TAG) {
    //         tagged = ((struct tag *)tagged)->tagged;
    // }
    // if (tagged->type == OBJ_TREE) {
    //         warning(_("omitting tag %s,\nsince tags of trees (or tags "
    //                   "of tags of trees, etc.) are not supported."), …);
    //         return;
    // }
    // ```
    //
    // (fast-export.c:899-908.) A tag of a tag is followed to whatever the chain
    // ends in; only a tree at the end drops the tag.
    let (mut innermost, mut innermost_kind) = (tagged, tagged_kind);
    while innermost_kind == Kind::Tag {
        let inner = repo.find_object(innermost)?.data.clone();
        innermost = tagged_of(split_object(&inner).0, innermost)?;
        innermost_kind = repo.find_header(innermost)?.kind();
    }
    if innermost_kind == Kind::Tree {
        eprintln!(
            "warning: omitting tag {tag_id},\n\
             since tags of trees (or tags of tags of trees, etc.) are not supported."
        );
        return Ok(None);
    }

    // `message_size = strlen(message)` (fast-export.c:914-918): the message is a
    // C string, so it ends at its first NUL, and an object without a blank line
    // has none at all.
    let has_message = find_sub(&data, b"\n\n").is_some();
    message = message.split(|b| *b == 0).next().unwrap_or_default();

    // fast-export.c:919-942: the tagger, the name and the message are anonymized
    // before anything else is decided about the tag, so a tag dropped below has
    // still taken its numbers from those tables.
    let tagger: Option<Vec<u8>> = match header_line(headers, b"tagger") {
        Some(line) => Some(st.anon_ident_line(opts, line)),
        None if opts.fake_missing_tagger => Some(FAKE_TAGGER.as_bytes().to_vec()),
        None => None,
    };
    let printed_name = st.anon_refname(opts, full_name);
    let anonymized: Vec<u8>;
    if opts.anonymize && has_message {
        anonymized = st.anon.tag_message(message);
        message = &anonymized;
    }

    // fast-export.c:944-974: `parse_signed_buffer()` finds the last line that
    // opens a signature block of any format, in the message as it now stands.
    let sig_offset = super::verify_tag::parse_signed_buffer(message);
    if sig_offset < message.len() {
        match opts.signed_tags {
            SignedMode::Abort => {
                return Ok(Some(Fatal(format!(
                    "encountered signed tag {tag_id}; use --signed-tags=<mode> to handle it"
                ))));
            }
            SignedMode::WarnVerbatim => eprintln!("warning: exporting signed tag {tag_id}"),
            SignedMode::Verbatim => {}
            SignedMode::WarnStrip => {
                eprintln!("warning: stripping signature from tag {tag_id}");
                message = &message[..sig_offset];
            }
            SignedMode::Strip => message = &message[..sig_offset],
        }
    }

    // `tagged_mark = get_object_mark(tagged)` (fast-export.c:977-978): the mark
    // of the object this tag names directly — a commit, a blob, or, for a
    // nested tag, the inner tag, which only has one under `--mark-tags`.
    let tagged_mark = match st.marks.get(&tagged).copied() {
        Some(mark) => Some(mark),
        None => match opts.filtered_tag {
            FilteredTagMode::Abort => {
                return Ok(Some(Fatal(format!(
                    "tag {tag_id} tags unexported object; \
                     use --tag-of-filtered-object=<mode> to handle it"
                ))));
            }
            FilteredTagMode::Drop => return Ok(None),
            FilteredTagMode::Rewrite if tagged_kind == Kind::Tag && !opts.mark_tags => {
                return Ok(Some(Fatal(
                    "cannot export nested tags unless --mark-tags is specified.".to_string(),
                )));
            }
            // fast-export.c:992-1000: `rewrite_commit()` moves to the nearest
            // ancestor the path limit kept; when the history was filtered away
            // entirely the tag becomes a deletion of its ref.
            FilteredTagMode::Rewrite if tagged_kind == Kind::Commit => match rewrite_one(tagged, simpl) {
                Some(p) => st.marks.get(&p).copied(),
                None => {
                    st.out.extend_from_slice(b"reset ");
                    st.out.extend_from_slice(&printed_name);
                    st.out.extend_from_slice(
                        format!("\nfrom {}\n\n", ObjectId::null(repo.object_hash())).as_bytes(),
                    );
                    return Ok(None);
                }
            },
            // `tagged->type is either OBJ_BLOB or OBJ_TAG`: the mark is looked up
            // again and is still absent, so the tag names the object by id.
            FilteredTagMode::Rewrite => None,
        },
    };

    // ```c
    // if (tagged->type == OBJ_TAG) {
    //         printf("reset %s\nfrom %s\n\n",
    //                name, oid_to_hex(null_oid(the_hash_algo)));
    // }
    // ```
    //
    // (fast-export.c:1008-1011.) The inner tag was just written under this same
    // name, so the ref is cleared before the outer tag is written over it.
    if tagged_kind == Kind::Tag {
        st.out.extend_from_slice(b"reset ");
        st.out.extend_from_slice(&printed_name);
        st.out.extend_from_slice(
            format!("\nfrom {}\n\n", ObjectId::null(repo.object_hash())).as_bytes(),
        );
    }
    let full: &[u8] = &printed_name;
    let short = full.strip_prefix(&b"refs/tags/"[..]).unwrap_or(full).to_vec();
    st.out.extend_from_slice(b"tag ");
    st.out.extend_from_slice(&short);
    st.out.push(b'\n');
    if opts.mark_tags {
        let tmark = st.next_mark(tag_id);
        st.out
            .extend_from_slice(format!("mark :{tmark}\n").as_bytes());
    }
    match tagged_mark {
        Some(mark) => st.out.extend_from_slice(format!("from :{mark}\n").as_bytes()),
        None => st.out.extend_from_slice(format!("from {tagged}\n").as_bytes()),
    }
    if opts.show_original_ids {
        st.out
            .extend_from_slice(format!("original-oid {tag_id}\n").as_bytes());
    }
    if let Some(tagger) = tagger {
        st.out.extend_from_slice(&tagger);
        st.out.push(b'\n');
    }
    st.out
        .extend_from_slice(format!("data {}\n", message.len()).as_bytes());
    st.out.extend_from_slice(message);
    st.out.push(b'\n');
    Ok(None)
}

// ---------------------------------------------------------------------------
// Raw object parsing
// ---------------------------------------------------------------------------

/// Split a commit or tag object into its header block (each line still carrying
/// its terminating newline) and the message that follows the blank line.
fn split_object(data: &[u8]) -> (&[u8], &[u8]) {
    match find_sub(data, b"\n\n") {
        Some(i) => (&data[..i + 1], &data[i + 2..]),
        None => (data, &[]),
    }
}

/// The complete `"<name> <value>"` header line, without its newline.
///
/// Continuation lines (those starting with a space, as `gpgsig` uses) are skipped
/// so they can never be mistaken for a header of their own.
fn header_line<'a>(headers: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    for line in headers.split(|b| *b == b'\n') {
        if line.first() == Some(&b' ') {
            continue;
        }
        if line.len() > name.len() && line.starts_with(name) && line[name.len()] == b' ' {
            return Some(line);
        }
    }
    None
}

/// Just the value part of a header line.
fn header_value<'a>(headers: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    header_line(headers, name).map(|line| &line[name.len() + 1..])
}

/// The `encoding` header and the signatures `handle_commit` reads from a commit's
/// header block (fast-export.c:716-730).
///
/// The cursor starts at the end of the `committer` line. `find_commit_header()`
/// takes the first `encoding` among the header lines after it, and when there is
/// one the cursor moves to the end of that line; `append_signatures_for_header()`
/// (fast-export.c:663-681) then collects every `gpgsig` after the cursor, followed
/// by every `gpgsig-sha256`, each with its continuation lines joined by `\n` and
/// their leading space dropped (`find_commit_multiline_header()`,
/// fast-export.c:627-650). The second element of each pair is the hash name
/// `print_signature()` writes.
fn commit_encoding_and_signatures(headers: &[u8]) -> (Option<&[u8]>, Vec<(BString, &'static str)>) {
    let lines: Vec<&[u8]> = headers.split(|b| *b == b'\n').collect();
    let is_header = |line: &[u8], key: &[u8]| {
        line.len() > key.len() && line.starts_with(key) && line[key.len()] == b' '
    };
    // `find_header_mem()` stops at the blank line that ends the header block, and
    // `headers` ends in a newline, so the split always yields that empty line last.
    let block_end = |from: usize| lines[from..].iter().position(|l| l.is_empty()).map_or(lines.len(), |p| from + p);
    let Some(author) = lines.iter().position(|l| is_header(l, b"author")) else {
        return (None, Vec::new());
    };
    let Some(committer) = lines[author + 1..].iter().position(|l| is_header(l, b"committer")) else {
        return (None, Vec::new());
    };
    let mut cursor = author + 1 + committer + 1;
    let mut encoding = None;
    if let Some(e) = lines[cursor..block_end(cursor)].iter().position(|l| is_header(l, b"encoding")) {
        encoding = Some(&lines[cursor + e][b"encoding ".len()..]);
        cursor += e + 1;
    }
    let mut signatures = Vec::new();
    for (key, hash) in [(&b"gpgsig"[..], "sha1"), (&b"gpgsig-sha256"[..], "sha256")] {
        let end = block_end(cursor);
        let mut k = cursor;
        while k < end {
            let line = lines[k];
            k += 1;
            if !is_header(line, key) {
                continue;
            }
            let mut value = BString::from(&line[key.len() + 1..]);
            while k < end && lines[k].first() == Some(&b' ') {
                value.push(b'\n');
                value.extend_from_slice(&lines[k][1..]);
                k += 1;
            }
            signatures.push((value, hash));
        }
    }
    (encoding, signatures)
}

/// `get_signature_format()` (gpg-interface.c:147-151): the `gpg_format[]` name
/// the armor header selects, or `unknown`.
fn signature_format(signature: &[u8]) -> &'static str {
    use crate::gitsig::SigFormat;
    match crate::gitsig::format_by_sig(signature) {
        Some(SigFormat::OpenPgp) => "openpgp",
        Some(SigFormat::X509) => "x509",
        Some(SigFormat::Ssh) => "ssh",
        None => "unknown",
    }
}

/// Index of the first occurrence of `needle` in `haystack`.
fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------------------
// Tree diff (recursive, git's emission order)
// ---------------------------------------------------------------------------

/// One side of a change: the entry as it exists in that tree.
#[derive(Clone, Copy)]
struct Side {
    mode: EntryMode,
    id: ObjectId,
}

struct Change {
    /// The pre-image, when the path had one — what `q->queue[i]->one` holds.
    old: Option<Side>,
    new: Option<Side>,
    path: BString,
    /// Set on a pair `diffcore_rename()` matched: `(status, source path)`, i.e.
    /// `R`/`C` and `ospec->path`.
    rename: Option<(u8, BString)>,
}

/// A tree entry, materialised so the borrow on the tree buffer ends before we recurse.
struct Entry {
    mode: EntryMode,
    name: BString,
    id: ObjectId,
}

fn read_entries(repo: &gix::Repository, id: Option<ObjectId>) -> Result<Vec<Entry>> {
    let Some(id) = id else { return Ok(Vec::new()) };
    let tree = repo.find_tree(id)?;
    Ok(tree
        .decode()?
        .entries
        .iter()
        .map(|e| Entry {
            mode: e.mode,
            name: BString::from(e.filename.to_vec()),
            id: e.oid.to_owned(),
        })
        .collect())
}

/// git's `tree-entry-comparison`: names compare byte-wise with an implicit `/`
/// appended to tree entries.
fn entry_cmp(a: &Entry, b: &Entry) -> Ordering {
    let common = a.name.len().min(b.name.len());
    match a.name[..common].cmp(&b.name[..common]) {
        Ordering::Equal => {
            let ac = a.name.get(common).copied().or(a.mode.is_tree().then_some(b'/'));
            let bc = b.name.get(common).copied().or(b.mode.is_tree().then_some(b'/'));
            ac.cmp(&bc)
        }
        other => other,
    }
}

/// Every change turning `old` into `new`, recursively, in git's emission order.
///
/// Trees themselves are never reported: `fast-export` always sets
/// `diffopt.flags.recursive`, so only leaves reach the `M`/`D` renderer.
fn collect(
    repo: &gix::Repository,
    old: Option<ObjectId>,
    new: Option<ObjectId>,
    find_copies_harder: bool,
) -> Result<Vec<Change>> {
    let mut out = Vec::new();
    walk(repo, old, new, BStr::new(""), find_copies_harder, &mut out)?;
    Ok(out)
}

fn walk(
    repo: &gix::Repository,
    old: Option<ObjectId>,
    new: Option<ObjectId>,
    prefix: &BStr,
    harder: bool,
    out: &mut Vec<Change>,
) -> Result<()> {
    let lhs = read_entries(repo, old)?;
    let rhs = read_entries(repo, new)?;
    let (mut i, mut j) = (0usize, 0usize);

    while i < lhs.len() || j < rhs.len() {
        let order = match (lhs.get(i), rhs.get(j)) {
            (Some(a), Some(b)) => entry_cmp(a, b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => unreachable!("loop condition guarantees one side has an entry"),
        };
        match order {
            Ordering::Equal => {
                let (a, b) = (&lhs[i], &rhs[j]);
                i += 1;
                j += 1;
                // `ll_diff_tree_paths()` drops an entry both sides hold unchanged unless
                // `flags.find_copies_harder` is set (tree-diff.c:517-533): then it is
                // emitted as an unmodified pair, which is what lets `diffcore_rename()`
                // take an untouched file as a copy source.
                if a.mode == b.mode && a.id == b.id && !harder {
                    continue;
                }
                let path = join(prefix, a.name.as_bstr());
                if a.mode.is_tree() {
                    walk(repo, Some(a.id), Some(b.id), path.as_bstr(), harder, out)?;
                } else {
                    out.push(Change {
                        old: Some(side(a)),
                        new: Some(side(b)),
                        path,
                        rename: None,
                    });
                }
            }
            Ordering::Less => {
                let a = &lhs[i];
                i += 1;
                let path = join(prefix, a.name.as_bstr());
                if a.mode.is_tree() {
                    walk(repo, Some(a.id), None, path.as_bstr(), harder, out)?;
                } else {
                    out.push(Change {
                        old: Some(side(a)),
                        new: None,
                        path,
                        rename: None,
                    });
                }
            }
            Ordering::Greater => {
                let b = &rhs[j];
                j += 1;
                let path = join(prefix, b.name.as_bstr());
                if b.mode.is_tree() {
                    walk(repo, None, Some(b.id), path.as_bstr(), harder, out)?;
                } else {
                    out.push(Change {
                        old: None,
                        new: Some(side(b)),
                        path,
                        rename: None,
                    });
                }
            }
        }
    }
    Ok(())
}

fn side(e: &Entry) -> Side {
    Side {
        mode: e.mode,
        id: e.id,
    }
}

fn join(prefix: &BStr, name: &BStr) -> BString {
    let mut p = BString::from(prefix.to_vec());
    if !p.is_empty() {
        p.push(b'/');
    }
    p.extend_from_slice(name);
    p
}

/// git's `depth_first` (fast-export.c:353-381), the comparator `show_filemodify`
/// sorts its diff queue with.
///
/// Names compare byte-wise over their *common* length, and a tie there puts the
/// **longer** name first — "strcmp will sort 'd' before 'd/e', we want 'd/e'
/// before 'd'", so that everything below a directory is emitted before the entry
/// that replaces the directory itself. The rule is length-based, not `/`-aware,
/// so it separates prefix-related siblings too: `C2`, `C3/x` and `C.a` all come
/// out ahead of plain `C`.
///
/// git's third leg breaks a remaining tie by moving `R`ename pairs last:
///
/// ```c
/// /* Both are renames, or both are not renames; sort by path */
/// if (!!DIFF_PAIR_RENAME(a) == !!DIFF_PAIR_RENAME(b))
///         return 0;
/// return DIFF_PAIR_RENAME(a) ? 1 : -1;
/// ```
///
/// A tree diff yields at most one pair per path, so equal names can only arise
/// once diffcore-rename has paired an add with a delete — which is exactly when
/// the leg matters, and what makes a stable `sort_by` agree with git's unstable
/// `qsort` everywhere else.
fn depth_first(a: &Change, b: &Change) -> Ordering {
    let (x, y) = (a.path.as_slice(), b.path.as_slice());
    let common = x.len().min(y.len());
    match x[..common].cmp(&y[..common]) {
        Ordering::Equal => match y.len().cmp(&x.len()) {
            Ordering::Equal => a.rename.is_some().cmp(&b.rename.is_some()),
            other => other,
        },
        other => other,
    }
}

/// `diffcore_rename()` over one commit's change list — the pass `diffcore_std()`
/// runs before `show_filemodify` (builtin/fast-export.c) is handed the queue.
///
/// A matched pair keeps its destination entry and records the source path and the
/// status letter on it; the source's own deletion entry drops out, exactly as it
/// does from git's queue.
fn detect_renames(repo: &gix::Repository, changes: &mut Vec<Change>, opts: &Opts) {
    if opts.rename.detect_rename == 0 || changes.is_empty() {
        return;
    }
    let mut q = diffcore_rename::Queue::default();
    for c in changes.iter() {
        let spec = |side: &Option<Side>| match side {
            Some(side) => {
                let mut spec = diffcore_rename::FileSpec::absent(c.path.clone());
                spec.mode = side.mode.value() as u32;
                spec.oid = side.id;
                spec.oid_valid = true;
                spec
            }
            None => diffcore_rename::FileSpec::absent(c.path.clone()),
        };
        let one = q.add_spec(spec(&c.old));
        let two = q.add_spec(spec(&c.new));
        q.add_pair(one, two);
    }
    let mut content = diffcore_rename::OdbContent { repo };
    let mut rename = opts.rename;
    rename.hash_kind = repo.object_hash();
    diffcore_rename::diffcore_rename(&mut q, &rename, &mut content);
    // `diff_resolve_rename_copy()` is what turns a paired-up queue into status
    // letters; `show_filemodify` switches on `q->queue[i]->status`.
    diffcore_rename::resolve_rename_copy(&mut q);

    // The arena was filled two specs per change, in order, so a spec index still
    // names the `Side` it came from — which keeps the `EntryMode` git's mode word
    // cannot round-trip through.
    let side_at = |k: usize| -> Option<Side> {
        let c = changes.get(k / 2)?;
        match k % 2 {
            0 => c.old,
            _ => c.new,
        }
    };
    let mut out: Vec<Change> = Vec::with_capacity(q.pairs.len());
    for pair in &q.pairs {
        let renamed = matches!(pair.status, b'R' | b'C');
        out.push(Change {
            old: side_at(pair.one),
            new: side_at(pair.two),
            path: q.specs[pair.two].path.clone(),
            rename: renamed.then(|| (pair.status, q.specs[pair.one].path.clone())),
        });
    }
    *changes = out;
}

/// git's `show_filemodify`: `D <path>` for a removal, `R`/`C <old> <new>` for a
/// pair diffcore-rename matched, and `M <mode> <ref> <path>` otherwise, where
/// `<ref>` is a mark for exported blobs and a raw hash for gitlinks and
/// `--no-data`.
fn render_change(
    c: &Change,
    opts: &Opts,
    st: &mut State,
    changed: &mut std::collections::BTreeSet<BString>,
) -> Result<()> {
    let path = if opts.anonymize {
        st.anon.path(c.path.as_bstr())
    } else {
        c.path.clone()
    };
    match c.new {
        None => {
            st.out.extend_from_slice(b"D ");
            print_path(&mut st.out, path.as_bstr());
            st.out.push(b'\n');
            changed.insert(c.path.clone());
        }
        Some(new) => {
            // ```c
            // if (!string_list_has_string(changed, ospec->path)) {
            //         printf("%c ", q->queue[i]->status);
            //         print_path(ospec->path);
            //         putchar(' ');
            //         print_path(spec->path);
            //         string_list_insert(changed, spec->path);
            //         putchar('\n');
            //
            //         if (oideq(&ospec->oid, &spec->oid) && ospec->mode == spec->mode)
            //                 break;
            // }
            // /* fallthrough */
            // ```
            //
            // (builtin/fast-export.c:459-480.) A rename whose source this commit has
            // already rewritten cannot be trusted — the diff was taken against the old
            // contents — so it falls through and is written as a plain `M`. A pair whose
            // two sides are identical needs nothing more than the `R`/`C` line.
            if let Some((status, source)) = &c.rename {
                if !changed.contains(source) {
                    let source_path = if opts.anonymize {
                        st.anon.path(source.as_bstr())
                    } else {
                        source.clone()
                    };
                    st.out.push(*status);
                    st.out.push(b' ');
                    print_path(&mut st.out, source_path.as_bstr());
                    st.out.push(b' ');
                    print_path(&mut st.out, path.as_bstr());
                    st.out.push(b'\n');
                    changed.insert(c.path.clone());
                    if c.old.is_some_and(|old| old.id == new.id && old.mode == new.mode) {
                        return Ok(());
                    }
                }
            }
            let mode = new.mode.value();
            let reference: Vec<u8> = if opts.no_data || new.mode.kind() == EntryKind::Commit {
                // git names the object by hash here; `--anonymize` substitutes its
                // generated sequential id (`anonymize_oid`).
                if opts.anonymize {
                    st.anon.oid(new.id).to_vec()
                } else {
                    new.id.to_hex().to_string().into_bytes()
                }
            } else {
                let mark = st
                    .marks
                    .get(&new.id)
                    .ok_or_else(|| anyhow!("blob {} was not exported", new.id))?;
                format!(":{mark}").into_bytes()
            };
            st.out.extend_from_slice(format!("M {mode:06o} ").as_bytes());
            st.out.extend_from_slice(&reference);
            st.out.push(b' ');
            print_path(&mut st.out, path.as_bstr());
            st.out.push(b'\n');
            changed.insert(c.path.clone());
        }
    }
    Ok(())
}

/// git's `print_path`: C-style quoting when a byte needs escaping, plain double
/// quotes when the only special character is a space, bare otherwise.
fn print_path(out: &mut Vec<u8>, path: &BStr) {
    if crate::quote::needs_c_quote(path) {
        out.extend_from_slice(&crate::quote::quoted_name_bytes(path));
    } else if path.contains(&b' ') {
        out.push(b'"');
        out.extend_from_slice(path);
        out.push(b'"');
    } else {
        out.extend_from_slice(path);
    }
}
