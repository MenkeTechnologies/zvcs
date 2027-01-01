//! `git restore` — restore worktree (and/or `--staged` index) files from a source.
//!
//! Backed natively by the vendored gitoxide crates so tools on PATH observe the
//! same staged index. Supported invocation forms (matching stock `git restore`):
//!
//!   * `git restore <pathspec>...`                    worktree ← index (default)
//!   * `git restore --source=<tree> <pathspec>...`    worktree ← <tree>
//!   * `git restore --staged <pathspec>...`           index    ← HEAD (unstage)
//!   * `git restore --staged --source=<tree> ...`     index    ← <tree>
//!   * `git restore --staged --worktree [-s <tree>]`  both     ← HEAD (or <tree>)
//!   * `git restore --ours/--theirs <pathspec>...`    worktree ← unmerged stage 2/3
//!   * `git restore --merge [--conflict=<style>] ...` worktree ← recreated conflict
//!   * `git restore --overlay ...`                    keep target files absent in source
//!   * `git restore --pathspec-from-file=<f> ...`     read pathspecs from a file/stdin
//!   * `git restore --recurse-submodules <pathspec>`  also restore matched submodule worktrees
//!
//! `--staged`/`--worktree` are git's `opts->checkout_index`/`checkout_worktree`,
//! which start as *tri-state* defaults (`-1` off / `-2` on) and collapse to 0/1
//! only after the whole command line has been read: naming either flag in either
//! sense turns the other off, so `git restore --no-worktree <path>` leaves both
//! targets off and is refused with `neither '--staged' or '--worktree' is
//! specified` rather than silently doing nothing.
//!
//! The default restore source is the index for `--worktree`, and `HEAD` when
//! `--staged` is given (either alone or combined). Restore is no-overlay by
//! default: a path present in the target but not the source is removed; with
//! `--overlay` such files are kept. `--ours`/`--theirs` pick the stage-2/stage-3
//! blob of an unmerged path; `--merge`/`--conflict` recreate the 3-way conflict
//! (with markers) in the worktree. With `--recurse-submodules`, any matched,
//! active submodule whose gitlink appears in the restore source has its worktree
//! reset to the recorded commit (local modifications overwritten, submodule HEAD
//! detached), matching git-restore(1). `-p`/`--patch` runs the interactive hunk
//! selector ([`super::add_patch`]) against whichever of the index / worktree the
//! `--staged` / `--worktree` flags select.
//!
//! Every worktree file this verb writes goes through the repository's smudge
//! pipeline (`convert_to_working_tree()`, entry.c:280-330), so `text`/`eol`,
//! `ident`, `working-tree-encoding` and external filter drivers apply exactly as
//! they do for stock git. The attributes come from the *whole* index — git's
//! `state.istate = &the_index` (builtin/checkout.c:382), not the pathspec-matched
//! subset being written — under `GIT_ATTR_CHECKOUT`'s "index first, worktree file
//! as the fallback" rule; see
//! [`crate::worktree::checkout_subset_with_attributes`].

use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU8;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BStr, BString};
use gix::diff::blob::{Algorithm, InternedInput};
use gix::hash::ObjectId;
use gix::index::entry::{Flags, Mode, Stat};
use gix::merge::blob::builtin_driver::text::{Conflict, ConflictStyle, Labels, Options};
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::Target;

use super::{Arg, LongOpt};

/// `cmd_restore()`'s short options, the same table read a character at a time:
/// `-S`, `-W`, `-2`, `-3`, `-m`, `-q` and `-p` take no value, while
/// `-s`/`--source` and the `OPT_DIFF_UNIFIED` `-U` require one.
const SHORT_OPTS: crate::parseopt::Shorts<'static> =
    crate::parseopt::Shorts { flags: "SW23mqph", values: "sU", optargs: "", number: false };

/// `cmd_restore()`'s option table (builtin/checkout.c:2187), in the order
/// `parse_options_concat()` builds it: `restore_options[]`, then
/// `add_common_options()`, then `add_checkout_path_options()`.
///
/// `--ours`/`--theirs` are `PARSE_OPT_NONEG` `OPT_SET_INT_F`s and `--unified` /
/// `--inter-hunk-context` are `PARSE_OPT_NONEG` too, so none of the four has a
/// `--no-` spelling. `--auto-advance` belongs to `checkout_options[]` alone and is
/// deliberately absent here, exactly as `git restore` rejects it.
const LONG_OPTS: &[LongOpt] = &[
    // restore_options[] (builtin/checkout.c:2187)
    LongOpt { name: "source",                      neg: true,  arg: Arg::Required },
    LongOpt { name: "staged",                      neg: true,  arg: Arg::None },
    LongOpt { name: "worktree",                    neg: true,  arg: Arg::None },
    LongOpt { name: "ignore-unmerged",             neg: true,  arg: Arg::None },
    LongOpt { name: "overlay",                     neg: true,  arg: Arg::None },
    // add_common_options() (builtin/checkout.c:1767)
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "recurse-submodules",          neg: true,  arg: Arg::Optional },
    LongOpt { name: "progress",                    neg: true,  arg: Arg::None },
    LongOpt { name: "merge",                       neg: true,  arg: Arg::None },
    LongOpt { name: "conflict",                    neg: true,  arg: Arg::Required },
    // add_checkout_path_options() (builtin/checkout.c:1811)
    LongOpt { name: "ours",                        neg: false, arg: Arg::None },
    LongOpt { name: "theirs",                      neg: false, arg: Arg::None },
    LongOpt { name: "patch",                       neg: true,  arg: Arg::None },
    LongOpt { name: "unified",                     neg: false, arg: Arg::Required },
    LongOpt { name: "inter-hunk-context",          neg: false, arg: Arg::Required },
    LongOpt { name: "ignore-skip-worktree-bits",   neg: true,  arg: Arg::None },
    LongOpt { name: "pathspec-from-file",          neg: true,  arg: Arg::Required },
    LongOpt { name: "pathspec-file-nul",           neg: true,  arg: Arg::None },
];
/// `usage_with_options()` over `builtin/checkout.c`'s `restore` option table.
const USAGE: &str = r"usage: git restore [<options>] [--source=<branch>] <file>...

    -s, --[no-]source <tree-ish>
                          which tree-ish to checkout from
    -S, --[no-]staged     restore the index
    -W, --[no-]worktree   restore the working tree (default)
    --[no-]ignore-unmerged
                          ignore unmerged entries
    --[no-]overlay        use overlay mode
    -q, --[no-]quiet      suppress progress reporting
    --[no-]recurse-submodules[=<checkout>]
                          control recursive updating of submodules
    --[no-]progress       force progress reporting
    -m, --[no-]merge      perform a 3-way merge with the new branch
    --[no-]conflict <style>
                          conflict style (merge, diff3, or zdiff3)
    -2, --ours            checkout our version for unmerged files
    -3, --theirs          checkout their version for unmerged files
    -p, --[no-]patch      select hunks interactively
    -U, --unified <n>     generate diffs with <n> lines context
    --inter-hunk-context <n>
                          show context between diff hunks up to the specified number of lines
    --[no-]ignore-skip-worktree-bits
                          do not limit pathspecs to sparse entries only
    --[no-]pathspec-from-file <file>
                          read pathspec from file
    --[no-]pathspec-file-nul
                          with --pathspec-from-file, pathspec elements are separated with NUL character

";

/// True if `path` matches any of the (repo-root-relative, slash-separated)
/// pathspecs. A spec matches its own exact path, or any path under it as a
/// directory prefix. `match_all` (a `.` or empty spec) matches everything.
fn path_matches(path: &BStr, match_all: bool, specs: &super::log::PathspecMatcher) -> bool {
    match_all || specs.matches(path.as_ref())
}

/// The stages of one unmerged `path` whose index entries get `CE_MATCHED`.
///
/// git matches *per entry*, and an unmerged path is two or three consecutive
/// entries sharing one `ps_matched` array. `do_match_pathspec()` skips a
/// wildcard-free item that has already matched exactly:
///
/// ```c
/// if (seen && seen[i] == MATCHED_EXACTLY &&
///     ps->items[i].nowildcard_len == ps->items[i].len)
///         continue;
/// ```
///
/// (dir.c:552-554.) That holds for exclusions as well, which
/// `match_pathspec_with_flags()` consults only once an entry matched positively
/// (dir.c:584-596). So the lowest stage spends a literal item naming the path: with
/// `del` the later stages match only through some other item (a leading directory,
/// a glob, `.`), and with `. ':!f'` the exclusion is spent on `f`'s first stage and
/// its later stages match after all. gix's `MatchKind::Verbatim` is that
/// `MATCHED_EXACTLY`. Each item is asked on its own, because git consults every
/// item that is not spent; with no positive item, the implicit whole-tree item
/// matches recursively and is never spent.
fn matched_stages(
    repo: &gix::Repository,
    pathspecs: &[String],
    path: &BStr,
    stages: &[u32],
) -> Result<Vec<u32>> {
    use gix::pathspec::search::MatchKind;
    let index = repo.index_or_empty()?;
    let mut items = Vec::new();
    for raw in pathspecs {
        let ps = repo.pathspec(
            true,
            std::iter::once(BStr::new(raw.as_bytes())),
            false,
            &index,
            gix::worktree::stack::state::attributes::Source::IdMapping,
        )?;
        items.push((super::ls_files::is_exclude_pathspec(raw), ps));
    }
    let any_positive = items.iter().any(|(exclude, _)| !exclude);
    let mut spent = vec![false; items.len()];
    let mut out = Vec::new();
    for &stage in stages {
        let mut hit = |want_exclude: bool, spent: &mut Vec<bool>| {
            let mut any = false;
            for (i, (exclude, ps)) in items.iter_mut().enumerate() {
                if *exclude != want_exclude || spent[i] {
                    continue;
                }
                if let Some(m) = ps.pattern_matching_relative_path(path, Some(false)) {
                    if m.is_excluded() == want_exclude {
                        any = true;
                        spent[i] |= m.kind == MatchKind::Verbatim;
                    }
                }
            }
            any
        };
        let positive = hit(false, &mut spent) || !any_positive;
        if positive && !hit(true, &mut spent) {
            out.push(stage);
        }
    }
    Ok(out)
}

/// Which unmerged stage a conflict-resolution flag selects.
#[derive(Copy, Clone, PartialEq)]
enum Pick {
    Ours,
    Theirs,
}

/// Resolve a (possibly subdirectory-relative) pathspec to a repo-root-relative,
/// slash-separated path. Returns `Ok(None)` when the spec designates the whole
/// tree (a `.`/empty at the worktree root), `Ok(Some(path))` for a concrete
/// path, and `Err(())` when the spec escapes the worktree.
fn resolve_spec(prefix: &[String], wd: &Path, raw: &str) -> Result<Option<String>, ()> {
    // Absolute pathspec: resolve lexically against the worktree root.
    if raw.starts_with('/') {
        let wds = wd.to_string_lossy();
        if raw == wds {
            return Ok(None);
        }
        return match raw.strip_prefix(&*wds).and_then(|r| r.strip_prefix('/')) {
            Some("") => Ok(None),
            Some(rest) => Ok(Some(rest.trim_end_matches('/').to_string())),
            None => Err(()),
        };
    }
    let mut comps: Vec<&str> = prefix.iter().map(String::as_str).collect();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if comps.pop().is_none() {
                    return Err(());
                }
            }
            other => comps.push(other),
        }
    }
    if comps.is_empty() {
        Ok(None)
    } else {
        Ok(Some(comps.join("/")))
    }
}

/// Perform a 3-way text merge of the three unmerged stages and return the
/// merged bytes (with conflict markers, using git's `ours`/`base`/`theirs`
/// labels). A missing stage is treated as empty content.
fn three_way_merge(
    repo: &gix::Repository,
    base: Option<ObjectId>,
    ours: Option<ObjectId>,
    theirs: Option<ObjectId>,
    style: ConflictStyle,
) -> Result<Vec<u8>> {
    let load = |o: Option<ObjectId>| -> Result<Vec<u8>> {
        Ok(match o {
            Some(id) => repo.find_object(id)?.detach().data,
            None => Vec::new(),
        })
    };
    let base_b = load(base)?;
    let our_b = load(ours)?;
    let their_b = load(theirs)?;

    let mut input = InternedInput::new(our_b.as_slice(), their_b.as_slice());
    let mut out = Vec::new();
    let opts = Options {
        diff_algorithm: Algorithm::Myers,
        conflict: Conflict::Keep {
            style,
            marker_size: NonZeroU8::new(7).expect("7 != 0"),
        },
        // `merge-ll.c`'s level, which is what every caller but `merge-file` uses.
        ..Options::default()
    };
    // The free 3-way text merge is re-exported as the value `builtin_driver::text`
    // (a function that shares its name with the `text` module), so it is invoked
    // by its full path rather than a `text::merge` alias.
    gix::merge::blob::builtin_driver::text(
        &mut out,
        &mut input,
        Labels {
            ancestor: Some(BStr::new("base")),
            current: Some(BStr::new("ours")),
            other: Some(BStr::new("theirs")),
        },
        our_b.as_slice(),
        base_b.as_slice(),
        their_b.as_slice(),
        opts,
    );
    Ok(out)
}

/// Reset a submodule's worktree to `commit`, overwriting local modifications,
/// and detach its `HEAD` there — the behavior `git restore --recurse-submodules`
/// applies to each matched active submodule (git-restore(1), `submodule_move_head`
/// in git's `builtin/checkout.c`).
///
/// The recorded commit is peeled to its tree, unpacked into an index, and checked
/// out over the existing worktree with overwrite; files tracked before but absent
/// in the target tree are deleted, the submodule index is rewritten with fresh
/// stats, and `HEAD` is repointed to the detached commit.
pub(super) fn restore_submodule_worktree(
    sm_repo: &gix::Repository,
    commit: ObjectId,
    should_interrupt: &AtomicBool,
) -> Result<()> {
    let sm_workdir = match sm_repo.workdir() {
        Some(w) => w.to_owned(),
        // A bare submodule checkout has no worktree to restore.
        None => return Ok(()),
    };
    let tree_id = sm_repo.find_object(commit)?.peel_to_tree()?.id;

    // Target index (all target-tree entries) — the write target and deletion set.
    let mut target_index = sm_repo.index_from_tree(&tree_id)?;
    let new_paths: HashSet<BString> = {
        let b = target_index.path_backing();
        target_index.entries().iter().map(|e| e.path_in(b).to_owned()).collect()
    };

    // Files tracked in the submodule's current index but gone from the target.
    let old_paths: Vec<BString> = match sm_repo.open_index() {
        Ok(idx) => {
            let b = idx.path_backing();
            idx.entries().iter().map(|e| e.path_in(b).to_owned()).collect()
        }
        Err(_) => Vec::new(),
    };

    // Check out the full target index over the existing worktree (a separate copy
    // is passed since `checkout` takes the index's path backing out).
    let mut subset = target_index.clone();
    // `GIT_ATTR_CHECKOUT`: the index first, the worktree file as the fallback
    // (attr.c:784-787). The whole target index is checked out here, so its
    // `.gitattributes` entries are already all present.
    let mut opts = sm_repo
        .checkout_options(gix::worktree::stack::state::attributes::Source::IdMappingThenWorktree)?;
    opts.destination_is_initially_empty = false;
    opts.overwrite_existing = true;
    let odb = sm_repo.objects.clone().into_arc()?;
    let discard_files = gix::progress::Discard;
    let discard_bytes = gix::progress::Discard;
    crate::worktree::checkout_subset(
        &mut subset,
        sm_workdir.as_path(),
        odb,
        &discard_files,
        &discard_bytes,
        should_interrupt,
        opts,
    )?;

    // Remove files that the target tree no longer tracks.
    for p in &old_paths {
        if !new_paths.contains(p) {
            if let Some(full) = sm_repo.workdir_path(BStr::new(p)) {
                let _ = std::fs::remove_file(full);
            }
        }
    }

    // Copy the fresh checkout stats into the target index before persisting it.
    let mut fresh: HashMap<BString, Stat> = HashMap::with_capacity(subset.entries().len());
    {
        let b = subset.path_backing();
        for e in subset.entries() {
            fresh.insert(e.path_in(b).to_owned(), e.stat);
        }
    }
    {
        let b = target_index.path_backing().to_owned();
        for e in target_index.entries_mut() {
            if let Some(stat) = fresh.get(&e.path_in(&b).to_owned()) {
                e.stat = *stat;
            }
        }
    }
    // `unpack_trees()` leaves a repaired cache-tree behind (unpack-trees.c:2088-2092).
    super::write_tree::rebuild_cache_tree(sm_repo, &mut target_index);
    // The *submodule's* index, so the submodule repository's settings decide the
    // trailer — which is what git gets too, since it moves a submodule HEAD by
    // running the plumbing inside the submodule and the command-line `-c`
    // overrides reach that child through the environment.
    crate::index_racy::write(sm_repo, &mut target_index)?;

    // Detach the submodule HEAD at the restored commit (git detaches here).
    //
    // `submodule_move_head()` (submodule.c:1990) ends in
    // `update_ref(NULL, "HEAD", new_head, NULL, 0, UPDATE_REFS_DIE_ON_ERR)`:
    // the reflog message is `NULL`, so the entry git appends carries an *empty*
    // message, and it is appended even when the submodule was already at that
    // commit — the old id it records is the one `HEAD` resolved to, not the
    // symref it replaced. That entry comes out of the transaction itself: a
    // `HEAD` holding `ref: refs/heads/<name>` is git's `REF_ISSYMREF`, which the
    // unchanged-value shortcut in `lock_ref_for_update()` excludes
    // (refs/files-backend.c:2807-2808, v2.55.0) and gix-ref now excludes with it,
    // so no line is appended here by hand — doing so would write it twice.
    sm_repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: true,
                message: Default::default(),
            },
            expected: PreviousValue::Any,
            new: Target::Object(commit),
        },
        name: "HEAD".try_into().map_err(|e| anyhow!("invalid ref name HEAD: {e}"))?,
        deref: false,
    })?;
    Ok(())
}

pub fn restore(args: &[String]) -> Result<ExitCode> {
    // --- Argument parsing ---------------------------------------------------
    // git's `opts->checkout_index` / `opts->checkout_worktree`, which start at
    // `-1` ("default off") and `-2` ("default on") for `restore` and resolve to
    // 0/1 only after the whole command line has been read:
    //
    // ```c
    // if (opts->checkout_index >= 0 || opts->checkout_worktree >= 0) {
    //         if (opts->checkout_index < 0)    opts->checkout_index = 0;
    //         if (opts->checkout_worktree < 0) opts->checkout_worktree = 0;
    // } else {
    //         if (opts->checkout_index < 0)    opts->checkout_index = -opts->checkout_index - 1;
    //         if (opts->checkout_worktree < 0) opts->checkout_worktree = -opts->checkout_worktree - 1;
    // }
    // ```
    // (builtin/checkout.c:1933-1943.) Naming *either* flag in *either* sense
    // switches the other one off, which is why `--no-worktree` alone leaves both
    // targets off and is refused rather than silently doing nothing. A plain
    // `bool` pair cannot express that: it cannot tell "not mentioned" from
    // "explicitly off".
    let mut staged: Option<bool> = None;
    let mut worktree: Option<bool> = None;
    let mut source: Option<String> = None;
    let mut pathspecs: Vec<String> = Vec::new();
    let mut after_dashdash = false;

    let mut overlay = false;
    let mut pick: Option<Pick> = None;
    let mut merge_flag = false;
    let mut conflict_style: Option<ConflictStyle> = None;
    let mut ignore_unmerged = false;
    let mut quiet = false;
    let mut pathspec_from_file: Option<String> = None;
    let mut pathspec_file_nul = false;
    let mut ignore_skip_worktree = false;
    // `--[no-]recurse-submodules`; `None` falls back to `submodule.recurse`,
    // which `git_default_submodule_config()` (submodule-config.c:317) makes the
    // default for every worktree-updating command.
    let mut recurse_submodules: Option<bool> = None;

    // Parse a `--conflict` style value; git errors with exit 129 on unknown.
    let parse_conflict = |v: &str| -> Option<ConflictStyle> {
        match v {
            "merge" => Some(ConflictStyle::Merge),
            "diff3" => Some(ConflictStyle::Diff3),
            "zdiff3" => Some(ConflictStyle::ZealousDiff3),
            _ => None,
        }
    };

    // `-U`/`--unified` and `--inter-hunk-context`: the interactive hunk selector's
    // options, parsed and diagnosed by the same code `git reset` and `git checkout`
    // use. `--[no-]auto-advance` is *not* among them — `OPT_ADD_AUTO_ADVANCE` sits in
    // `checkout_options[]` alone (builtin/checkout.c:2100), not in the
    // `add_checkout_path_options()` block `cmd_restore()` concatenates, so stock
    // answers `git restore --auto-advance` with `unknown option`.
    let mut patch_opts = super::reset::PatchDiffOpts::without_auto_advance();
    let mut patch_mode = false;

    // `parse_short_opt()`'s character loop (parse-options.c:426-461), which is
    // what makes `git restore -SW <path>` the same as `-S -W <path>`. It used
    // to be written out again below, over a hand-written list that did not
    // know `-U` takes a value, so `git restore -2U 3 -p` refused ``switch
    // `U'``.
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];

    let mut i = 0;
    while i < args.len() {
        // A value still owed to `-U`/`--inter-hunk-context` is taken verbatim,
        // even past `--`, exactly as parse-options takes it — and precisely because
        // it is a value, it is never resolved as an option name.
        if patch_opts.awaiting_value() {
            match patch_opts.take_arg(&args[i]) {
                Err(code) => return Ok(code),
                Ok(true) => {
                    i += 1;
                    continue;
                }
                Ok(false) => {}
            }
        }
        if after_dashdash {
            pathspecs.push(args[i].clone());
            i += 1;
            continue;
        }
        // Respell a unique abbreviation as the name it resolves to, ahead of both
        // the shared value-option handler and the match below, so `--ignore-unm`
        // reaches the same arm as `--ignore-unmerged`.
        let canonical;
        if let Some(code) = super::long_takes_no_value(&args[i], LONG_OPTS) {
            return Ok(code);
        }
        let a = match super::canonical_long(&args[i], LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(&args[i], &first, &second, USAGE))
            }
        };
        match patch_opts.take_arg(a) {
            Err(code) => return Ok(code),
            Ok(true) => {
                i += 1;
                continue;
            }
            Ok(false) => {}
        }
        match a {
            // `cmd_restore()` passes no `PARSE_OPT_KEEP_DASHDASH` (only a command
            // taking both refs and paths does, builtin/checkout.c:1911-1912) and no
            // `PARSE_OPT_KEEP_UNKNOWN_OPT`, so `--end-of-options` ends the options
            // and is dropped exactly as `--` is (parse-options.c:1113-1124): what
            // follows is pathspec, a later `--` included.
            "--" | "--end-of-options" => after_dashdash = true,
            // parse_options_step()'s `internal_help`: the block on stdout at
            // exit 0, with no `error:` line — a help request is not a rejection.
            // `--help-all` reaches the same renderer with USAGE_FULL, which this
            // table renders identically: it has no `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => return Ok(super::show_usage(USAGE)),
            "--staged" | "-S" => staged = Some(true),
            // Every `--no-<x>` below is parse-options' unset for that entry:
            // an `OPT_BOOL` writes 0, an `OPT_STRING`/`OPT_FILENAME` writes NULL,
            // and `parse_opt_conflict()` (builtin/checkout.c:1750) sets
            // `conflict_style = -1`. None of them is a gap in this port; they are
            // the other half of options it already implements.
            "--no-staged" => staged = Some(false),
            "--worktree" | "-W" => worktree = Some(true),
            "--no-worktree" => worktree = Some(false),
            "-s" | "--source" => {
                i += 1;
                match args.get(i) {
                    Some(v) => source = Some(v.clone()),
                    None => {
                        // git: short flags are "switch `s'", long are "option `source'".
                        if a == "-s" {
                            eprintln!("error: switch `s' requires a value");
                        } else {
                            eprintln!("error: option `source' requires a value");
                        }
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            "--overlay" => overlay = true,
            "--no-overlay" => overlay = false,
            "--ours" | "-2" => pick = Some(Pick::Ours),
            "--theirs" | "-3" => pick = Some(Pick::Theirs),
            "-m" | "--merge" => merge_flag = true,
            "--no-merge" => merge_flag = false,
            "--conflict" => {
                i += 1;
                match args.get(i) {
                    Some(v) => match parse_conflict(v) {
                        Some(s) => conflict_style = Some(s),
                        None => {
                            eprintln!("error: unknown conflict style '{v}'");
                            return Ok(ExitCode::from(129));
                        }
                    },
                    None => {
                        eprintln!("error: option `conflict' requires a value");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            "--ignore-unmerged" => ignore_unmerged = true,
            "--no-ignore-unmerged" => ignore_unmerged = false,
            "--pathspec-file-nul" => pathspec_file_nul = true,
            "--no-pathspec-file-nul" => pathspec_file_nul = false,
            // accepted and ignored: measured against stock, an earlier --pathspec-from-file survives it.
            "--no-pathspec-from-file" => {}
            "--no-source" => source = None,
            "--no-conflict" => conflict_style = None,
            "--pathspec-from-file" => {
                i += 1;
                match args.get(i) {
                    // `OPT_PATHSPEC_FROM_FILE` is an `OPT_FILENAME` (parse-options.c:223-233).
                    Some(v) => {
                        crate::parseopt::opt_filename(&mut pathspec_from_file, v, crate::parseopt::discovered_prefix)?;
                    }
                    None => {
                        eprintln!("error: option `pathspec-from-file' requires a value");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `--quiet` only silences the `--ignore-unmerged` warnings (builtin/checkout.c:669);
            // progress has nothing to report for a path restore.
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "--progress" | "--no-progress" => {}
            // ```c
            // if (!opts->ignore_skipworktree && ce_skip_worktree(ce))
            //         return;
            // ```
            //
            // (`mark_ce_for_checkout_overlay()`/`_no_overlay()`, builtin/checkout.c:392,
            // 426.) Without it a path the sparse-checkout definition keeps out of the
            // worktree cannot be matched at all; with it the entry matches, is written, and
            // stops being a skip-worktree entry.
            "--ignore-skip-worktree-bits" => ignore_skip_worktree = true,
            "--no-ignore-skip-worktree-bits" => ignore_skip_worktree = false,
            "-p" | "--patch" => patch_mode = true,
            "--no-patch" => patch_mode = false,
            "--recurse-submodules" => recurse_submodules = Some(true),
            "--no-recurse-submodules" => recurse_submodules = Some(false),
            // `option_parse_recurse_submodules_worktree_updater()`
            // (submodule.c:2093): the optional value is `git_parse_maybe_bool`
            // and anything else is fatal during the parse, before the repository
            // is even opened.
            s if s.starts_with("--recurse-submodules=") => {
                let v = &s["--recurse-submodules=".len()..];
                match crate::optint::maybe_bool(v) {
                    Some(b) => recurse_submodules = Some(b),
                    None => {
                        eprintln!("fatal: bad recurse-submodules argument: {v}");
                        return Ok(ExitCode::from(128));
                    }
                }
            }
            s if s.starts_with("--source=") => source = Some(s["--source=".len()..].to_string()),
            s if s.starts_with("--conflict=") => {
                let v = &s["--conflict=".len()..];
                match parse_conflict(v) {
                    Some(style) => conflict_style = Some(style),
                    None => {
                        eprintln!("error: unknown conflict style '{v}'");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            s if s.starts_with("--pathspec-from-file=") => {
                let v = &s["--pathspec-from-file=".len()..];
                crate::parseopt::opt_filename(&mut pathspec_from_file, v, crate::parseopt::discovered_prefix)?;
            }
            s if s.starts_with("-s") && s.len() > 2 => source = Some(s[2..].to_string()),
            // `PARSE_OPT_UNKNOWN` (parse-options.c:1210-1224): the `error:` line and
            // then the whole usage block, both on stderr, exit 129. That block is
            // what separates this from a bad option *value*, which returns
            // `PARSE_OPT_ERROR` and exits 129 with the one line alone — which is why
            // the value refusals above print no block. A short option is named by
            // its letter (`unknown switch \`Z'`), a long one by its body.
            s if s.starts_with("--") => {
                eprintln!("error: unknown option `{}'", &s[2..]);
                eprint!("{USAGE}");
                return Ok(ExitCode::from(129));
            }
            s if s.starts_with('-') && s != "-" => {
                eprintln!("error: unknown switch `{}'", &s[1..2]);
                eprint!("{USAGE}");
                return Ok(ExitCode::from(129));
            }
            // A non-option argument is handed back unchanged by the resolver.
            _ => pathspecs.push(a.to_string()),
        }
        i += 1;
    }

    let merge_active = merge_flag || conflict_style.is_some();
    let conflict_mode = pick.is_some() || merge_active;

    // `if (opts->overlay_mode == 1 && opts->patch_mode) die(_("options '%s' and '%s' cannot be
    // used together"), "-p", "--overlay");` (builtin/checkout.c:1931) is the first combination
    // check, ahead of everything below.
    if patch_mode && overlay {
        eprintln!("fatal: options '-p' and '--overlay' cannot be used together");
        return Ok(ExitCode::from(128));
    }

    // --- Pathspec-from-file -------------------------------------------------
    if pathspec_file_nul && pathspec_from_file.is_none() {
        eprintln!("fatal: the option '--pathspec-file-nul' requires '--pathspec-from-file'");
        return Ok(ExitCode::from(128));
    }
    // `cmd_checkout()`'s `if (opts->pathspec_from_file) { … if (opts->patch_mode) die(…) }`
    // judges the pair before the file is opened.
    if patch_mode && pathspec_from_file.is_some() {
        eprintln!("fatal: options '--pathspec-from-file' and '--patch' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    if let Some(f) = pathspec_from_file.clone() {
        if !pathspecs.is_empty() {
            eprintln!("fatal: '--pathspec-from-file' and pathspec arguments cannot be used together");
            return Ok(ExitCode::from(128));
        }
        // The one port of `parse_pathspec_file()` (pathspec.c:687-721), shared with
        // `checkout`. A private copy here read the file with a bare `std::fs::read`
        // and split on the separator, which diverged from stock four ways: a missing
        // file reported the Rust io error at exit 1 instead of `xfopen()`'s
        // `fatal: could not open '<f>' for reading: …` at 128; a `"`-quoted line was
        // taken literally instead of going through `unquote_c_style()` (and a broken
        // one never reached `fatal: line is badly quoted: …`); an embedded NUL in the
        // newline form was kept rather than ending the record as `strvec_push()`'s C
        // string does; and a blank line became a skipped record rather than the empty
        // pathspec that matches everything.
        pathspecs = super::commit::read_pathspec_file(&f, pathspec_file_nul)?;
    }

    // `if (1 < !!opts->writeout_stage + !!opts->force + !!opts->merge) die(...)`
    // (builtin/checkout.c:2054, checkout_main) runs before every other combination
    // check below; `restore` has no `--force`, so the pair is `--ours`/`--theirs` with
    // `-m`/`--conflict`.
    if pick.is_some() && merge_active {
        eprintln!("fatal: git checkout: --ours/--theirs, --force and --merge are incompatible when\nchecking out of the index.");
        return Ok(ExitCode::from(128));
    }
    // --- Incompatible-flag combinations (git's fatal/exit-128 diagnostics) --
    // `if (opts->ignore_unmerged && opts->merge) die(_("options '%s' and '%s'
    // cannot be used together"), opts->ignore_unmerged_opt, "-m");`
    // (builtin/checkout.c:547). `restore` never sets `ignore_unmerged_opt` to
    // anything but `--ignore-unmerged` — the `--force` spelling belongs to
    // `checkout`, which has no `--ignore-unmerged`.
    if ignore_unmerged && merge_active {
        eprintln!("fatal: options '--ignore-unmerged' and '-m' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // The tri-state resolution quoted above, then
    // `if (!opts->checkout_worktree && !opts->checkout_index)
    //      die(_("neither '%s' or '%s' is specified"), "--staged", "--worktree");`
    // (builtin/checkout.c:554).
    let (staged, worktree) = if staged.is_some() || worktree.is_some() {
        (staged.unwrap_or(false), worktree.unwrap_or(false))
    } else {
        (false, true)
    };
    if !worktree && !staged {
        eprintln!("fatal: neither '--staged' or '--worktree' is specified");
        return Ok(ExitCode::from(128));
    }
    if pick.is_some() && staged {
        eprintln!("fatal: '--ours' or '--theirs' cannot be used with --staged");
        return Ok(ExitCode::from(128));
    }
    if merge_active && staged {
        eprintln!("fatal: '--merge' or '--conflict' cannot be used with --staged");
        return Ok(ExitCode::from(128));
    }
    if conflict_mode && source.is_some() {
        eprintln!("fatal: '--merge', '--ours', or '--theirs' cannot be used when checking out of a tree");
        return Ok(ExitCode::from(128));
    }

    if let Err(code) = patch_opts.finish() {
        return Ok(code);
    }
    if let Some(code) = patch_opts.require_patch(patch_mode) {
        return Ok(code);
    }

    // `-p`: hand the paths to the interactive hunk selector. The patch mode
    // follows git's `checkout_paths()` mapping of the two targets:
    // `--worktree` alone is `ADD_P_WORKTREE`, `--staged` alone is `ADD_P_RESET`
    // (index only), and both together are `ADD_P_CHECKOUT`. `--source` supplies
    // the revision — resolved to a hex oid unless it is literally `HEAD`, since
    // `diff-index` cannot take an `<a>...<b>` range.
    if patch_mode {
        // `git restore --staged` is `--source=HEAD` (builtin/checkout.c:1969-1973), set before
        // `checkout_paths()` asks `!opts->checkout_worktree && !opts->from_treeish`
        // (builtin/checkout.c:558-560), so `restore -p --staged` selects hunks to unstage
        // against `HEAD` rather than refusing.
        let source = source.clone().or_else(|| staged.then(|| "HEAD".to_string()));
        if !worktree && source.is_none() {
            eprintln!("fatal: '--worktree' must be used when '--source' is not specified");
            return Ok(ExitCode::from(128));
        }
        if pathspec_from_file.is_some() {
            eprintln!("fatal: options '--pathspec-from-file' and '--patch' cannot be used together");
            return Ok(ExitCode::from(128));
        }
        if merge_active {
            eprintln!("fatal: options '--merge' and '--patch' cannot be used together");
            return Ok(ExitCode::from(128));
        }
        if ignore_unmerged {
            eprintln!("fatal: '--ignore-unmerged' cannot be used with updating paths");
            return Ok(ExitCode::from(128));
        }
        let repo = crate::setup::discover()?;
        let revision = match source.as_deref() {
            None | Some("HEAD") => source.clone(),
            // `repo_get_oid_mb()` runs before the patch session starts
            // (builtin/checkout.c:2023-2027), so `-s <a>...<b>` is the merge base
            // here too, and a name that does not resolve is the same fatal.
            Some(r) => match super::branch::get_oid_mb(&repo, r) {
                Some(id) => Some(id.to_string()),
                None => crate::git_fatal!("could not resolve '{r}'"),
            },
        };
        let mode = match (staged, worktree) {
            (true, true) => super::add_patch::Mode::Checkout,
            (true, false) => super::add_patch::Mode::Reset,
            _ => super::add_patch::Mode::Worktree,
        };
        return super::add_patch::run(
            &repo,
            mode,
            revision.as_deref(),
            patch_opts.to_interactive(false),
            &pathspecs,
        );
    }

    if pathspecs.is_empty() {
        // `checkout_main()` resolves `from_treeish` — `--source`, or the `HEAD` that `--staged`
        // implies — before it looks at the pathspec (builtin/checkout.c:2023-2035, :2080-2084),
        // so `git restore --staged` on an unborn branch is `could not resolve 'HEAD'`.
        let source_or_head = source.clone().or_else(|| staged.then(|| "HEAD".to_string()));
        if let Some(rev) = source_or_head {
            let repo = crate::setup::discover()?;
            let Some(id) = super::branch::get_oid_mb(&repo, rev.as_str()) else {
                crate::git_fatal!("could not resolve '{rev}'");
            };
            let id = super::checkout::branch_ref_id(&repo, rev.as_str()).unwrap_or(id);
            super::checkout::classify_tree_ish(&repo, id)?.source_tree()?;
        }
        eprintln!("fatal: you must specify path(s) to restore");
        return Ok(ExitCode::from(128));
    }

    // --- Repository + lock --------------------------------------------------
    let repo = crate::setup::discover()?;
    // An explicit flag wins over `submodule.recurse`.
    let recurse_submodules = recurse_submodules
        .unwrap_or_else(|| repo.config_snapshot().boolean("submodule.recurse") == Some(true));
    let workdir = repo
        .workdir()
        .ok_or_else(|| crate::fatal::need_work_tree())?
        .to_owned();
    let cwd = std::env::current_dir()?;
    // Pathspecs given relative to the current directory are resolved against the
    // worktree root using this prefix, so `git restore` works from any subdir.
    let wd_c = workdir.canonicalize().unwrap_or_else(|_| workdir.clone());
    let cwd_c = cwd.canonicalize().unwrap_or_else(|_| cwd.clone());
    let prefix_components: Vec<String> = cwd_c
        .strip_prefix(&wd_c)
        .ok()
        .map(|rel| {
            rel.components()
                .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // Normalize pathspecs: `.`/empty (at root) restores everything; the rest are
    // resolved to repo-root-relative paths. A spec escaping the worktree is fatal.
    // Only a run with no pathspec at all matches everything on its own. A `.` is a
    // pathspec like any other and goes to the engine, which is what lets
    // `git restore . :!<path>` exclude something: short-circuiting on the `.` skipped the
    // exclusion entirely and restored the path it names.
    let match_all = pathspecs.is_empty();
    let mut specs: Vec<(usize, String)> = Vec::new();
    for (si, p) in pathspecs.iter().enumerate() {
        // A magic pathspec (`:!x`, `:(exclude)x`, `:/`, …) is not a path to resolve against
        // the prefix — but it still has to *match* something. `report_path_error()`
        // (dir.c:640-673) walks every element of the parsed set and names each one whose
        // `ps_matched` slot is still clear, with no exemption for magic; only an exclusion
        // escapes, because `do_match_pathspec()` marks an exclude item seen as soon as it
        // subtracts anything. So `git restore --source=X --staged ':(glob)**/*.txt'` with no
        // match is `error: pathspec … did not match any file(s) known to git` and exit 1,
        // exactly as the plain `nomatch*` spelling is, while `:!nosuch` is silent — measured
        // against git 2.55.0. Skipping every `:`-prefixed element here let the whole
        // `--pathspec-from-file` corpus case (whose only spec is `:(glob)**/*.txt`) exit 0.
        if p.starts_with(':') {
            if !super::ls_files::is_exclude_pathspec(p) {
                specs.push((si, p.clone()));
            }
            continue;
        }
        match resolve_spec(&prefix_components, &wd_c, p) {
            Ok(None) => {}
            // The resolved form is only wanted for the two rejections above; the check
            // below matches each element through the pathspec engine from its raw text,
            // which is what applies the repository prefix.
            Ok(Some(_)) => specs.push((si, p.clone())),
            Err(()) => {
                eprintln!("fatal: {p}: '{p}' is outside repository at '{}'", wd_c.display());
                return Ok(ExitCode::from(128));
            }
        }
    }
    // The pathspec set, parsed once by the shared engine — from the RAW specs, not
    // the ones `resolve_spec` already made repo-root-relative: the engine applies
    // the repository prefix itself, and feeding it resolved specs would apply it
    // twice, so a spec given from a subdirectory would match nothing.
    let spec_set = super::log::PathspecMatcher::new(&repo, &pathspecs)?;

    // Serialize the whole read-modify-write through the repo coordinator so a
    // concurrent zvcs writer can't race `index.lock`. Held for the function.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // --- Resolve the restore source ----------------------------------------
    // `source_tree_id == None` means "the current index" (default worktree src).
    //
    // `--staged` without `--source` is `from_treeish = "HEAD"` (builtin/checkout.c:1972-1973),
    // resolved like any other source, so an unborn branch dies `could not resolve 'HEAD'`
    // (builtin/checkout.c:2026-2027).
    let source_or_head = source.clone().or_else(|| staged.then(|| "HEAD".to_string()));
    let source_tree_id: Option<ObjectId> = match &source_or_head {
        // A `--source` that names nothing is git's own fatal, with the name
        // quoted. Propagating the revision parser's error instead put a Rust type
        // name and a path inside `src/ported/` in front of the user, and exited 1
        // where git exits 128.
        //
        // A full-length hex `--source` is the object id itself — `get_oid_basic()`
        // never asks the odb — so an absent one resolves here and is reported by
        // the tree lookup as `unable to read tree`, not as a name that would not
        // resolve.
        Some(rev) => {
            // `if (repo_get_oid_mb(the_repository, opts->from_treeish, &rev))
            //         die(_("could not resolve '%s'"), opts->from_treeish);`
            // (builtin/checkout.c:2026-2027): the merge-base form of the lookup,
            // so `--source=<a>...<b>` restores from the one merge base of the two
            // sides and dies when there is none or more than one.
            let Some(id) = super::branch::get_oid_mb(&repo, rev.as_str()) else {
                crate::git_fatal!("could not resolve '{rev}'");
            };
            // `--source` goes through the same
            // `setup_new_branch_info_and_source_tree()` every ref operand does
            // (builtin/checkout.c:1698), so `refs/heads/<name>` overrides the
            // revision parser's answer for a name that is both a branch and a tag.
            let id = super::checkout::branch_ref_id(&repo, rev.as_str()).unwrap_or(id);
            Some(super::checkout::classify_tree_ish(&repo, id)?.source_tree()?)
        }
        None => None,
    };
    let source_is_index = source_tree_id.is_none();

    // The real worktree index — the write target for `--staged`, and the read
    // source in the default worktree case.
    // `repo_read_index_preload()` (builtin/checkout.c:631) takes a missing file for an empty
    // index (read-cache.c:2232).
    let mut cur = crate::index_open::or_empty(&repo)?;

    // `read_tree_some()` over the collapsed index `checkout_main()` asks for
    // (builtin/checkout.c:636, :1904): what it and the marking pass do to each sparse
    // directory is [`super::checkout_sparse::SparseDirs`]'s, and the blobs below one that the
    // walk never reaches as entries of their own leave the source.
    let sparse_dirs = super::checkout_sparse::SparseDirs::prepare(
        &repo,
        &mut cur,
        &pathspecs.iter().map(String::as_str).collect::<Vec<_>>(),
        source_tree_id,
        overlay,
        ignore_skip_worktree,
        &|p| path_matches(BStr::new(p), match_all, &spec_set),
    )?;

    // ```c
    // if (opts->merge)
    //         unmerge_index(the_repository->index, &opts->pathspec, CE_MATCHED);
    // ```
    //
    // (`checkout_paths()`, builtin/checkout.c:637-638.) `--merge`/`--conflict` on a
    // path whose conflict was already resolved puts the stages back from the index's
    // resolve-undo records, which is what makes the conflict re-appear. It runs
    // before the pathspec is matched, so a path resolved *to removal* — gone from
    // the index entirely — can still be named. `--merge` and `--source` are mutually
    // exclusive (builtin/checkout.c:590-592), so the source index is unaffected.
    if merge_active {
        super::checkout::unmerge_index(&mut cur, |p| path_matches(p, match_all, &spec_set));
    }

    // The source, materialized as an index (a tree is unpacked into one).
    let mut source_index: gix::index::File = match &source_tree_id {
        Some(tid) => repo.index_from_tree(tid)?,
        None => cur.clone(),
    };
    source_index.remove_entries(|_, p, _| sparse_dirs.hides_tree_path(p));

    // path -> (id, mode, flags, stat) for the source; used for staged writes.
    let mut source_map: HashMap<BString, (ObjectId, Mode, Flags, Stat)> = HashMap::new();
    {
        let b = source_index.path_backing();
        for e in source_index.entries() {
            source_map.insert(e.path_in(b).to_owned(), (e.id, e.mode, e.flags, e.stat));
        }
    }

    // Current index: stage blobs per path (index 0..=3) plus the path set.
    let mut stage_blobs: HashMap<BString, [Option<(ObjectId, Mode)>; 4]> = HashMap::new();
    let mut cur_paths: HashSet<BString> = HashSet::new();
    {
        let b = cur.path_backing();
        for e in cur.entries() {
            if e.mode.is_sparse() {
                continue;
            }
            let p = e.path_in(b).to_owned();
            let s = e.stage_raw() as usize;
            stage_blobs.entry(p.clone()).or_insert([None, None, None, None])[s] = Some((e.id, e.mode));
            cur_paths.insert(p);
        }
    }
    let is_unmerged =
        |arr: &[Option<(ObjectId, Mode)>; 4]| arr[1].is_some() || arr[2].is_some() || arr[3].is_some();

    // Unmerged paths after `read_tree_some()`. One the source tree carries and the
    // pathspec selects (`read_tree()` filters by the pathspec, set-wise) has had every
    // stage replaced by the tree's stage-0 entry (`add_index_entry()`,
    // read-cache.c:1273-1283): `overlaid`. Every other one keeps its stages, each
    // `CE_MATCHED` on its own (`matched_stages()`) — except in overlay mode with a
    // source tree, where an entry without `CE_UPDATE` is never matched
    // (`mark_ce_for_checkout_overlay()`, builtin/checkout.c:394). `unmerged` maps
    // each path with at least one matched stage to those stages, in index order.
    let mut overlaid: HashSet<BString> = HashSet::new();
    let mut unmerged: std::collections::BTreeMap<BString, Vec<u32>> = Default::default();
    for (p, arr) in &stage_blobs {
        if !is_unmerged(arr) {
            continue;
        }
        let selected = path_matches(BStr::new(p), match_all, &spec_set);
        if !source_is_index && selected && source_map.contains_key(p) {
            overlaid.insert(p.clone());
            continue;
        }
        if overlay && !source_is_index {
            continue;
        }
        let stages: Vec<u32> = (1..=3u32).filter(|&s| arr[s as usize].is_some()).collect();
        let matched = if match_all {
            stages
        } else {
            matched_stages(&repo, &pathspecs, BStr::new(p), &stages)?
        };
        if !matched.is_empty() {
            unmerged.insert(p.clone(), matched);
        }
    }
    // The stages `checkout_paths()` sees from the first matched entry on: both
    // `check_stage()`/`check_stages()` and `checkout_stage()`/`checkout_merged()` scan
    // forward from that `pos` (builtin/checkout.c:257-345), so a stage before it does
    // not exist for them.
    let visible = |p: &BString| -> [Option<(ObjectId, Mode)>; 4] {
        let mut arr = stage_blobs[p];
        let first = unmerged[p][0] as usize;
        for slot in arr.iter_mut().take(first) {
            *slot = None;
        }
        arr
    };

    // Paths whose entry is still skip-worktree once `read_tree_some()` has run. Both
    // markers return before `ce_path_match()` for such an entry unless
    // `--ignore-skip-worktree-bits` (builtin/checkout.c:392, 426), so it is neither
    // matched nor counted toward `ps_matched`. `update_some()` keeps the old index entry,
    // flags and all, only when the tree names the same blob in the same mode and the
    // entry is not intent-to-add (builtin/checkout.c:214-229); any other tree entry is a
    // fresh `create_ce_flags(0)` one without the bit. So a sparse path the source
    // *changes* is matched, checked out and staged like any other, while one the source
    // leaves as it is stays out of reach.
    let sparse_kept: HashSet<BString> = if ignore_skip_worktree {
        HashSet::new()
    } else {
        let b = cur.path_backing();
        cur.entries()
            .iter()
            .filter(|e| e.stage_raw() == 0 && e.flags.contains(Flags::SKIP_WORKTREE))
            .map(|e| (e, e.path_in(b).to_owned()))
            .filter(|(e, p)| {
                let replaced = !source_is_index
                    && path_matches(BStr::new(p), match_all, &spec_set)
                    && source_map.get(p).is_some_and(|(id, mode, _, _)| {
                        *id != e.id || *mode != e.mode || e.flags.contains(Flags::INTENT_TO_ADD) || sparse_dirs.is_fresh(p)
                    });
                !replaced
            })
            .map(|(_, p)| p)
            .collect()
    };

    // Validate every explicit pathspec matches something git knows about (the
    // union of source and index paths), mirroring git's pathspec error (exit 1).
    if !match_all {
        // Which index entries may fill `ps_matched`. `read_tree_some()` lays the source
        // tree over the index, stamping `CE_UPDATE` on every entry it supplies
        // (`update_some()`, builtin/checkout.c:193). In overlay mode
        // `mark_ce_for_checkout_overlay()` returns before `ce_path_match()` for an entry
        // without `CE_UPDATE` when a source tree was given (builtin/checkout.c:394), so a
        // path present only in the index cannot satisfy a pathspec: `git restore --overlay
        // --staged <added-file>` is `did not match`, exit 1. The no-overlay marker matches
        // every entry first (builtin/checkout.c:428), and without a source tree the index
        // itself is the source.
        let index_only_counts = !(overlay && !source_is_index);
        let offered: Vec<_> = source_map
            .keys()
            .chain(cur_paths.iter().filter(|_| index_only_counts))
            .filter(|p| !sparse_kept.contains(*p))
            .collect();
        // An element that resolved to the top of the tree names every entry offered.
        let mut seen: Vec<bool> = vec![!offered.is_empty(); pathspecs.len()];
        for (si, raw) in &specs {
            // Each spec is checked on its own, as `do_match_pathspec()` records a
            // positive item's `seen[i]` before any exclusion applies (dir.c:548-575).
            let single = super::log::PathspecMatcher::new(&repo, std::slice::from_ref(raw))?;
            seen[*si] = offered.iter().any(|p| path_matches(BStr::new(p), false, &single));
        }
        // `report_path_error()` (dir.c:642-680) names every element that matched
        // nothing, and an exclusion too when no name matched positively; then
        // `checkout_paths()` returns 1 (builtin/checkout.c:642-643).
        let unmatched = crate::pathspec::report_path_error_items(
            &pathspecs,
            |si| seen[si] || sparse_dirs.hit(si),
            !offered.is_empty(),
        );
        for item in &unmatched {
            let raw = item.map_or(".", |si| pathspecs[si].as_str());
            eprintln!("error: pathspec '{raw}' did not match any file(s) known to git");
        }
        if !unmatched.is_empty() {
            return Ok(ExitCode::from(1));
        }
    }

    // "Any unmerged paths?" — `checkout_paths()`, builtin/checkout.c:662-682, run
    // for every mode before anything is written. Each path in `unmerged` is judged
    // once, at its first matched entry, in index order:
    //
    // ```c
    // if (opts->ignore_unmerged) {
    //         if (!opts->quiet)
    //                 warning(_("path '%s' is unmerged"), ce->name);
    // } else if (opts->writeout_stage) {
    //         errs |= check_stage(opts->writeout_stage, ce, pos, opts->overlay_mode);
    // } else if (opts->merge) {
    //         errs |= check_stages((1<<2) | (1<<3), ce, pos);
    // } else {
    //         errs = 1;
    //         error(_("path '%s' is unmerged"), ce->name);
    // }
    // ```
    let mut unmerged_errs = false;
    for p in unmerged.keys() {
        let arr = visible(p);
        if ignore_unmerged {
            if !quiet {
                eprintln!("warning: path '{p}' is unmerged");
            }
        } else if let Some(pick) = pick {
            // `check_stage()` (builtin/checkout.c:257-272): a missing side is only an
            // error in overlay mode; without it `checkout_stage()` unlinks the path.
            let (stage, whose) = match pick {
                Pick::Ours => (2, "our"),
                Pick::Theirs => (3, "their"),
            };
            if overlay && arr[stage].is_none() {
                eprintln!("error: path '{p}' does not have {whose} version");
                unmerged_errs = true;
            }
        } else if merge_active {
            // `check_stages()` (builtin/checkout.c:274-290).
            if arr[2].is_none() || arr[3].is_none() {
                eprintln!("error: path '{p}' does not have all necessary versions");
                unmerged_errs = true;
            }
        } else {
            eprintln!("error: path '{p}' is unmerged");
            unmerged_errs = true;
        }
    }
    if unmerged_errs {
        return Ok(ExitCode::from(1));
    }

    // Conflict-resolution targets for the worktree: the resolved stage-0 blob
    // for each matched unmerged path (or removal when the chosen side deleted it).
    let mut resolved_entries: Vec<(BString, ObjectId, Mode)> = Vec::new();
    let mut resolved_remove: HashSet<BString> = HashSet::new();
    // `checkout_merged()` hands `ll_merge()` `opts->conflict_style`, -1 unless
    // `--conflict` was given (builtin/checkout.c:97, :350), and `ll_xdl_merge()`
    // falls back to `git_xmerge_style`, the `merge.conflictStyle` that
    // `git_xmerge_config()` stored while the configuration was read
    // (merge-ll.c:135-138): so `-m` alone merges in the configured style.
    let merge_style = conflict_style
        .or_else(|| {
            repo.config_snapshot()
                .string("merge.conflictStyle")
                .and_then(|v| crate::merge_apply::conflict_style(&v.to_string()))
        })
        .unwrap_or(ConflictStyle::Merge);
    if conflict_mode {
        for p in unmerged.keys() {
            let arr = visible(p);
            if merge_active {
                let (ours, theirs) = (arr[2], arr[3]);
                if ours.is_none() && theirs.is_none() {
                    resolved_remove.insert(p.clone());
                    continue;
                }
                let mode = ours.or(theirs).map(|(_, m)| m).expect("one side present");
                let merged = three_way_merge(
                    &repo,
                    arr[1].map(|(id, _)| id),
                    ours.map(|(id, _)| id),
                    theirs.map(|(id, _)| id),
                    merge_style,
                )?;
                let id = repo.write_blob(&merged)?.detach();
                resolved_entries.push((p.clone(), id, mode));
            } else {
                let want = match pick {
                    Some(Pick::Ours) => arr[2],
                    _ => arr[3],
                };
                match want {
                    Some((id, mode)) => resolved_entries.push((p.clone(), id, mode)),
                    None => {
                        resolved_remove.insert(p.clone());
                    }
                }
            }
        }
    }

    // --- Classify each matched path relative to source vs. index -----------
    // updates: present in both  → overwrite index entry (staged) / rewrite file
    // inserts: source only      → add to index (staged)
    // removals: index only      → drop from index (staged) / delete file (wt)
    let mut updates: Vec<(BString, ObjectId, Mode, Stat)> = Vec::new();
    let mut inserts: Vec<(BString, ObjectId, Mode, Flags, Stat)> = Vec::new();
    let mut removals: HashSet<BString> = HashSet::new();

    let mut candidates: HashSet<&BString> = HashSet::new();
    candidates.extend(source_map.keys());
    candidates.extend(cur_paths.iter());
    for path in candidates {
        if !path_matches(BStr::new(path), match_all, &spec_set) || sparse_kept.contains(path) {
            continue;
        }
        match (source_map.get(path), cur_paths.contains(path)) {
            (Some((id, mode, _flags, stat)), true) => {
                updates.push((path.clone(), *id, *mode, *stat));
            }
            (Some((id, mode, flags, stat)), false) => {
                inserts.push((path.clone(), *id, *mode, *flags, *stat));
            }
            (None, true) => {
                // ```c
                // if (opts->source_tree && !(ce->ce_flags & CE_UPDATE))
                //         /*
                //          * If a file was not present in the source tree, it must be removed.
                //          */
                //         ce->ce_flags |= CE_REMOVE;
                // ```
                //
                // (`mark_ce_for_checkout_no_overlay()`, builtin/checkout.c.) Only the
                // no-overlay marker removes: `mark_ce_for_checkout_overlay()` leaves an
                // entry the source does not carry exactly where it is, index included.
                if !overlay {
                    removals.insert(path.clone());
                }
            }
            (None, false) => {}
        }
    }

    // --- Apply staged (index) mutations ------------------------------------
    // Every path that goes through one of git's two entry-mutating calls below is
    // collected here, because `checkout_paths()` invalidates exactly those and
    // repairs nothing (see the cache-tree note at the index write).
    let mut invalidated: Vec<BString> = Vec::new();

    // Unmerged entries a no-overlay source tree did not replace — reachable only
    // with `--ignore-unmerged`, the check above refuses them otherwise. Each matched
    // entry gets `CE_REMOVE | CE_WT_REMOVE` (`mark_ce_for_checkout_no_overlay()`,
    // builtin/checkout.c:428-436), but `checkout_worktree()` only hands stage-0
    // entries to `checkout_entry()`, the one place `CE_WT_REMOVE` unlinks
    // (builtin/checkout.c:466-470), so the worktree file stays; in the index only the
    // matched stages go.
    let stage_removals: HashMap<BString, Vec<u32>> = if source_is_index {
        HashMap::new()
    } else {
        unmerged.iter().map(|(p, s)| (p.clone(), s.clone())).collect()
    };

    if staged {
        // Resolve unmerged matched paths: drop all their stage entries so the
        // source (a tree) can re-add a single stage-0 entry below.
        //
        // In git the same thing happens inside `add_index_entry()`: a stage-0 entry
        // "will always replace all non-merged entries" (read-cache.c:1273-1283), and
        // the `cache_tree_invalidate_path()` at read-cache.c:1259-1260 has already run.
        if !overlaid.is_empty() {
            cur.remove_entries(|_, p, e| e.stage_raw() != 0 && overlaid.contains(&p.to_owned()));
            invalidated.extend(overlaid.iter().cloned());
        }
        let mut need_sort = false;
        // Resolved once, up front. `add_index_entry()` keeps the index sorted at
        // every step (read-cache.c), but `dangerously_push_entry()` appends: looking
        // a path up with `entry_index_by_path()`'s binary search *after* an append
        // can report a present path missing, and appending it a second time leaves
        // two stage-0 entries for it in the written index. `updates` is built from a
        // `HashSet` walk, so which path was appended first — and therefore whether
        // the index came out corrupt — varied from run to run. Appending never moves
        // an existing entry, so these positions stay valid for the whole loop.
        let mut positions: HashMap<BString, usize> = HashMap::new();
        {
            let b = cur.path_backing();
            for (i, e) in cur.entries().iter().enumerate() {
                positions.insert(e.path_in(b).to_owned(), i);
            }
        }
        for (path, id, mode, stat) in &updates {
            match positions.get(path).copied().ok_or(()) {
                Ok(idx) => {
                    let e = &mut cur.entries_mut()[idx];
                    // `update_some()` leaves the old entry in place — and so never
                    // reaches `add_index_entry()` — when the tree names the same blob
                    // in the same mode and the entry is not intent-to-add
                    // (builtin/checkout.c:214-229). Only the other case invalidates.
                    // The new entry is `create_ce_flags(0)` (builtin/checkout.c:208), so
                    // skip-worktree, intent-to-add and assume-unchanged do not survive it.
                    // The kept entry keeps its stat data too: zeroing it made the next
                    // `status` re-hash a file nothing had touched.
                    if e.id != *id || e.mode != *mode || e.flags.contains(Flags::INTENT_TO_ADD) || sparse_dirs.is_fresh(path) {
                        invalidated.push(path.clone());
                        e.flags = Flags::empty();
                        e.id = *id;
                        e.mode = *mode;
                        e.stat = *stat;
                        if worktree {
                            e.flags.insert(crate::default_config::stat_cache_flags());
                        }
                    }
                }
                Err(_) => {
                    let flags = if worktree { crate::default_config::stat_cache_flags() } else { Flags::empty() };
                    cur.dangerously_push_entry(*stat, *id, flags, *mode, BStr::new(path));
                    invalidated.push(path.clone());
                    need_sort = true;
                }
            }
        }
        if !removals.is_empty() || !stage_removals.is_empty() {
            cur.remove_entries(|_, p, e| {
                let p = p.to_owned();
                match stage_removals.get(&p) {
                    Some(stages) => stages.contains(&e.stage_raw()),
                    None => removals.contains(&p),
                }
            });
        }
        for (path, id, mode, flags, stat) in &inserts {
            cur.dangerously_push_entry(*stat, *id, *flags, *mode, BStr::new(path));
            invalidated.push(path.clone());
        }
        if !inserts.is_empty() || need_sort {
            cur.sort_entries();
        }
    }
    // `remove_marked_cache_entries(the_repository->index, 1)` runs on both arms of
    // `checkout_paths()` — the worktree one (builtin/checkout.c:490) and the
    // index-only one (:689) — and `invalidate` is 1, so each dropped path takes its
    // ancestors down with it (read-cache.c:611-616). The set is empty unless a
    // `--source` tree was named, which is the only way an entry gets `CE_REMOVE`
    // here (builtin/checkout.c:430-436).
    invalidated.extend(removals.iter().cloned());
    invalidated.extend(stage_removals.keys().cloned());

    // --- Apply worktree checkout -------------------------------------------
    let mut fresh_stats: HashMap<BString, Stat> = HashMap::new();
    let mut sparse_errs = false;
    if worktree {
        let should_interrupt = AtomicBool::new(false);

        // Subset of the source restricted to matched stage-0 entries, plus any
        // conflict-resolved entries; checked out over the existing worktree.
        let mut subset = source_index.clone();
        subset.remove_entries(|_, p, e| {
            e.stage_raw() != 0 || !path_matches(p, match_all, &spec_set) || sparse_kept.contains(&p.to_owned())
        });
        if ignore_skip_worktree {
            for e in subset.entries_mut() {
                e.flags.remove(Flags::SKIP_WORKTREE);
            }
        }
        for (path, id, mode) in &resolved_entries {
            subset.dangerously_push_entry(Stat::default(), *id, Flags::empty(), *mode, BStr::new(path));
        }
        if !resolved_entries.is_empty() {
            subset.sort_entries();
        }

        // No-overlay: delete worktree files present before but absent in source.
        // `--overlay` suppresses these; conflict-resolution deletes (a side that
        // removed the file) are applied regardless of overlay.
        let mut remove: Vec<BString> = resolved_remove.iter().cloned().collect();
        if !overlay {
            remove.extend(removals.iter().filter(|p| !stage_removals.contains_key(*p)).cloned());
        }
        // `checkout_worktree()`'s one pass over the index, writes and removals in
        // path order, attributes read from the whole index (`state.istate =
        // the_repository->index`, builtin/checkout.c:412) — `cur` supplies the
        // `.gitattributes` files the subset dropped.
        super::checkout::die_on_bad_attr_source_for_writes(&repo, &cur, &subset)?;
        super::checkout::checkout_worktree_convert_attrs(&repo, &cur, &subset);
        sparse_dirs.truncate_at_abort(&repo, &mut subset, &mut remove);
        super::checkout::drop_uptodate(&repo, &mut subset, &cur, &|path, _| sparse_dirs.is_fresh(path))?;
        let written =
            super::checkout::checkout_interleaved(&repo, &mut subset, &remove, &cur, &should_interrupt)?;
        fresh_stats.extend(written.into_iter().map(|(path, (_, _, stat))| (path, stat)));
        sparse_errs = sparse_dirs.checkout_worktree(&repo)?;

        // --- Recurse into matched submodules --------------------------------
        // git-restore(1): when the restore location includes the working tree
        // and `--recurse-submodules` is given, every matched *active* submodule
        // has its worktree reset to the commit recorded in the superproject
        // (the restore source), overwriting local modifications and detaching
        // the submodule HEAD. Without the flag submodule worktrees are left
        // untouched. A submodule whose gitlink is absent from the source, is
        // inactive, or is uninitialized (no checked-out repo) is skipped.
        if recurse_submodules {
            if let Some(subs) = repo.submodules()? {
                for sm in subs {
                    let sm_path = sm.path()?;
                    if !path_matches(BStr::new(&sm_path), match_all, &spec_set) {
                        continue;
                    }
                    // Target commit = the gitlink recorded in the restore source.
                    let target = match source_map.get(&sm_path) {
                        Some((id, _, _, _)) => *id,
                        None => continue,
                    };
                    if !sm.is_active().unwrap_or(false) {
                        continue;
                    }
                    let sm_repo = match sm.open()? {
                        Some(r) => r,
                        None => continue,
                    };
                    restore_submodule_worktree(&sm_repo, target, &should_interrupt)?;
                }
            }
        }
    }

    // --- Persist the index --------------------------------------------------
    // Written when the index itself changed (--staged), or when the default
    // worktree restore refreshed stats so a later status stays clean. A pure
    // `--source` worktree restore leaves the index untouched (content now
    // differs from it, which git reflects as an unstaged modification).
    // Conflict-resolution (--ours/--theirs/--merge) leaves the unmerged stages
    // intact: only matched clean stage-0 entries get their stats refreshed.
    let index_write_needed = staged || (worktree && source_is_index);
    if index_write_needed {
        if worktree {
            // Only refresh stage-0 entries; unmerged stages (1..3) left for a
            // conflict-resolution restore must keep their recorded stats intact.
            for (e, p) in cur.entries_mut_with_paths() {
                if e.stage_raw() != 0 {
                    continue;
                }
                if let Some(stat) = fresh_stats.get(&p.to_owned()) {
                    e.stat = *stat;
                    e.flags.insert(crate::default_config::written_entry_flags(e.mode));
                    // `CE_SKIP_WORKTREE` stays on an entry `--ignore-skip-worktree-bits` wrote
                    // out: `checkout_worktree()` hands it to `checkout_entry()`
                    // (builtin/checkout.c:465-470), which refreshes stat data without touching
                    // `ce_flags`, and `write_locked_index()` (:701) stores the bit. Only an entry
                    // `update_some()` replaced (:210-232) arrives without it, and that one was
                    // built fresh above. The `H` a later `ls-files -t` shows is the reader's
                    // `clear_skip_worktree_from_present_files()` (sparse-index.c:680-691), in
                    // memory only.
                }
            }
        }
        // `restore` is **not** an `unpack_trees()` verb, and repairing here wrote a
        // *fully valid* cache-tree where git leaves a partly invalidated one —
        // `restore --staged staged.txt` over the one staged addition brought the index
        // back to `HEAD`'s tree, that tree is already in the odb, so the repair
        // re-validated the root git had just marked `-1` (19 bytes longer than stock's).
        //
        // Path-restricted checkout goes through `checkout_paths()`
        // (builtin/checkout.c:517-719), which stages one entry at a time —
        // `update_some()` ends in `add_index_entry(..., ADD_CACHE_OK_TO_ADD |
        // ADD_CACHE_OK_TO_REPLACE)` (builtin/checkout.c:231-232) and
        // `remove_marked_cache_entries(the_repository->index, 1)` drops the rest
        // (:490, :689) — and then writes with a plain `write_locked_index()` (:701).
        // The `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)` in this
        // file belongs to `merge_working_tree()` (:924-925), the *branch-switching*
        // path, which `restore` never takes.
        //
        // `invalidated` is exactly the set of paths that went through one of those two
        // calls; each takes its ancestors with it (`cache_tree_invalidate_path()`,
        // cache-tree.c:113-157). A pure `--worktree` restore from the index mutates no
        // entry at all — `checkout_entry()` only refreshes stat data
        // (`update_ce_after_write()`, entry.c:270-280) — so the set is empty and the
        // extension is carried over untouched, which is what stock leaves too.
        for path in &invalidated {
            cur.invalidate_path_in_tree(path.as_ref());
        }
        sparse_dirs.update_index(&mut cur);
        super::write_tree::prepare_offset_table(&repo, &mut cur);
        // `do_write_index()` takes `skip_hash` from the settings block for every
        // index it writes (read-cache.c:2830-2831), so a `--staged` restore leaves
        // the same trailer an `add` or an `update-index` would have.
        crate::index_racy::write(&repo, &mut cur)?;
    }

    // `checkout_paths()`'s tail (builtin/checkout.c:472): `errs |=
    // post_checkout_hook(head, head, 0)` — a path restore never moves `HEAD`, so
    // the hook sees the same id twice and the file-checkout flag.
    let head = super::checkout::head_commit_id(&repo);
    let code = super::checkout::run_post_checkout(&repo, head, head, false);
    // `errs` is -1 once `checkout_entry()` failed, whatever the hook returned.
    Ok(if sparse_errs { ExitCode::from(255) } else { code })
}
