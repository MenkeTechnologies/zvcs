//! `git checkout` — the legacy combined verb: switch branches (or detach at a
//! commit) *and* restore paths, backed by the vendored gitoxide crates so tools
//! on PATH see the same `.git`, index, and worktree.
//!
//! Supported invocations (the common forms):
//! ```text
//!   * `git checkout <branch>`                 → switch to an existing local branch
//!   * `git checkout <commit-ish>`             → detach `HEAD` at a commit
//!   * `git checkout -d|--detach <rev>`        → detach even when `<rev>` is a branch
//!   * `git checkout -b <name> [<start>]`      → create branch at `<start>` (default HEAD), switch
//!   * `git checkout -B <name> [<start>]`      → create-or-reset branch at `<start>`, switch
//!   * `git checkout [<tree-ish>] -- <path>…`  → restore paths (index+worktree from `<tree-ish>`; worktree-only from index when no tree-ish)
//!   * `git checkout <path>…`                  → restore paths from the index (bare pathspec form)
//!   * `git checkout <remote-only-name>`         → DWIM (`--guess`, the default):
//!                                                create-and-track a local branch
//!                                                when exactly one remote has it.
//!   * `git checkout -f|--force [<commit-ish>]`  → git's `discard_changes`: the
//!                                                worktree and index are reset to
//!                                                the target tree through
//!                                                `reset_tree()`, throwing away
//!                                                modified, staged, conflicted and
//!                                                deleted tracked files instead of
//!                                                refusing or carrying them
//!   * `git checkout [-f]`                       → no ref moves; only the worktree
//!                                                reconciliation runs
//!   * `git checkout HEAD` / `git checkout @`    → likewise a no-op for every ref:
//!                                                there is no `refs/heads/HEAD` to
//!                                                switch to, so this is NOT a detach
//!   * `git checkout --no-overlay <tree-ish> -- <path>…` → also delete paths that
//!                                                match the pathspec but are absent
//!                                                from `<tree-ish>` (overlay mode,
//!                                                the default, never removes).
//!   * `git checkout --pathspec-from-file <file>` (`--pathspec-file-nul`) → read
//!                                                pathspecs from `<file>` (or stdin
//!                                                for `-`) instead of the argv.
//!   * `-q`/`--quiet` suppress the transition messages
//! ```
//!
//! Every transition message (`Switched to …`, `Already on …`, `Reset branch …`,
//! `HEAD is now at …`, `Previous HEAD position was …`, `Updated N path(s) …`,
//! and the `advice.detachedHead` block) goes to **stderr**, as in stock git —
//! `git checkout` writes nothing to stdout on success.
//!
//! A switch is gated the way `unpack_trees()` gates it: per path the two trees
//! disagree on, `verify_uptodate()` for one being rewritten and
//! `verify_absent()` for one being added, so local work on any other path is
//! carried across and listed afterwards by `show_local_changes()`
//! (`<letter>\t<path>` on stdout). A path both trees share keeps its index entry
//! untouched, staged content included.
//!
//! Deviations (honest, conservative — never corrupting):
//! ```text
//!   * `--ours`/`--theirs` write a conflicted path's stage-2/stage-3 blob into
//!     the worktree (index left conflicted), `--orphan` starts an unborn branch —
//!     all matching stock git.
//!   * Tracking follows `setup_tracking()`: `-t`/`--track` and `--no-track` decide
//!     outright, and otherwise `branch.autoSetupMerge` does — its default (`true`)
//!     configures the upstream whenever the start point is a remote-tracking branch,
//!     which is what `checkout -b feature origin/feature` relies on. `always` adds
//!     local start points, `simple` narrows it to a same-named remote branch, and
//!     `inherit` (or `--track=inherit`) copies the start branch's own upstream —
//!     the same `dwim_branch_start()`/`setup_tracking()` port `branch` and `switch` use.
//!   * A switch ends with `report_tracking()`'s ahead/behind summary, the same block
//!     `status` prints; a branch created by `-b` reports only the upstream it just
//!     configured, as git does.
//!   * A bare `--` introduces no pathspec, so `checkout -B main origin/main --` is a
//!     branch reset rather than a path restore; a path after the separator is still
//!     `Cannot update paths and switch to branch` (exit 128).
//!   * `-m`/`--merge` on a *switch* is git 2.55's autostash path: when the
//!     two-way `unpack_trees()` refuses because local changes stand in the way,
//!     the changes are stashed (`autostash while switching to '<name>'`), the
//!     now-clean switch happens, and the stash is re-applied with a three-way
//!     merge — so they come back **unstaged**, a conflicting re-apply leaves the
//!     snapshot in `refs/stash` with conflict markers labelled `<name>`/`local`,
//!     and the run still exits 0. An *untracked* file in the way is not a local
//!     change `-m` can carry, so that refusal stands. The listing this path
//!     prints is a *second*, headed one (`The following paths have local
//!     changes:`) emitted **after** `update_refs_for_switch()` has announced the
//!     switch, not the one at the tail of `merge_working_tree()`.
//!     `--conflict=<style>` reaches the re-apply through
//!     [`crate::merge_apply::three_way_merge_styled`], the way git reaches it by
//!     pushing `merge.conflictStyle=<style>` as a config parameter around the
//!     `git stash apply`.
//!   * `-m`/`--merge` on *paths* is `checkout_merged()`: each pathspec-matched
//!     conflicted entry is re-merged from its three stages under git's
//!     `base`/`ours`/`theirs` labels — in any of the three conflict styles — and
//!     written back to the worktree, leaving the index stages alone. Without it
//!     a conflicted path is `error: path '<p>' is unmerged` (exit 1, nothing
//!     written); with `-f` it is a warning and the path is left as it is. Naming
//!     a tree to read from alongside `-m`, `--ours` or `--theirs` is upstream's
//!     `fatal: '--merge', '--ours', or '--theirs' cannot be used when checking
//!     out of a tree`.
//!   * `-p`/`--patch` runs the interactive hunk selector ([`super::add_patch`]),
//!     restoring the picked hunks into the index and the worktree.
//!   * `-U`/`--unified <n>`, `--inter-hunk-context <n>` and `--[no-]auto-advance`
//!     configure that hunk selector and nothing else, but are still observable
//!     without `--patch`: their values go through parse-options' `OPT_INTEGER`
//!     validation and `cmd_checkout()` then refuses any non-default one with
//!     `fatal: '--unified' cannot be negative` / `fatal: the option '<x>'
//!     requires '--patch'`, right after the parse and before any ref or pathspec
//!     is resolved. Shared with `git reset` — see [`super::reset::PatchDiffOpts`].
//!   * `--conflict <style>` is validated and implies `-m` (`if (conflict_style)
//!     opts->merge = 1`), and a later `--no-conflict` takes both back. With the
//!     option absent the style is `merge.conflictStyle`'s, which implies nothing
//!     on its own.
//! ```
//!
//! Every file this verb writes goes through the repository's smudge pipeline
//! (`convert_to_working_tree()`, entry.c:280-330), so `text`/`eol`, `ident`,
//! `working-tree-encoding` and external filter drivers apply exactly as they do
//! for stock git — on a branch switch, on `-f`, and on the pathspec forms alike.
//! The attributes are read the way `git_attr_set_direction(GIT_ATTR_CHECKOUT)`
//! reads them (the index first, the worktree file as the fallback) and from the
//! *whole* index rather than the paths being written; see
//! [`crate::worktree::checkout_subset_with_attributes`] for what that costs here.

use anyhow::{anyhow, Result};
// Every `print!`/`println!` below goes through git's stdout buffer; see
// `crate::cstdio` and the `defer()` call in `checkout()`.
use crate::cstdio::{print, println};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU8;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BStr, BString};
use gix::diff::blob::{Algorithm, InternedInput};
use gix::hash::ObjectId;
use gix::index::entry::{Flags, Mode, Stat};
use gix::bstr::ByteSlice;
use gix::prelude::ObjectIdExt;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

/// `usage_with_options()` over `builtin/checkout.c`'s `checkout` option table.
const USAGE: &str = r"usage: git checkout [<options>] <branch>
   or: git checkout [<options>] [<branch>] -- <file>...

    -b <branch>           create and checkout a new branch
    -B <branch>           create/reset and checkout a branch
    -l                    create reflog for new branch
    --[no-]guess          second guess 'git checkout <no-such-branch>' (default)
    --[no-]overlay        use overlay mode (default)
    --[no-]auto-advance   auto advance to the next file when selecting hunks interactively
    -q, --[no-]quiet      suppress progress reporting
    --[no-]recurse-submodules[=<checkout>]
                          control recursive updating of submodules
    --[no-]progress       force progress reporting
    -m, --[no-]merge      perform a 3-way merge with the new branch
    --[no-]conflict <style>
                          conflict style (merge, diff3, or zdiff3)
    -d, --[no-]detach     detach HEAD at named commit
    -t, --[no-]track[=(direct|inherit)]
                          set branch tracking configuration
    -f, --[no-]force      force checkout (throw away local modifications)
    --[no-]orphan <new-branch>
                          new unborn branch
    --[no-]overwrite-ignore
                          update ignored files (default)
    --[no-]ignore-other-worktrees
                          do not check if another worktree is using this branch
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

/// `cmd_checkout`'s option table, which git builds by concatenating four:
/// `checkout_options[]` (builtin/checkout.c:2096-2108), then
/// `add_common_options()` (:1767-1778), `add_common_switch_branch_options()`
/// (:1787-1802) and `add_checkout_path_options()` (:1811-1826). The order is the
/// order the usage block above lists them in, and it decides which two names an
/// `ambiguous option:` sentence reports.
///
/// `-b`, `-B` and `-l` are `OPT_STRING`/`OPT_BOOL` with a NULL `long_name`, so
/// `parse_long_opt()` skips them (parse-options.c:544-545) and they are absent
/// here. The five `PARSE_OPT_NONEG` entries are the two writeout-stage selectors
/// and the two diff-context integers.
/// `checkout_main()`'s short options (builtin/checkout.c's `options[]`): `-b`,
/// `-B` and `-U` require a value, `--track` is `PARSE_OPT_OPTARG` so `-tdirect`
/// is a track mode and `-t direct` is not, and the rest take none.
pub(super) const SHORT_OPTS: crate::parseopt::Shorts<'static> =
    crate::parseopt::Shorts { flags: "23dflmpqh", values: "bBU", optargs: "t", number: false };

pub(super) const LONG_OPTS: &[super::LongOpt] = {
    use super::{Arg, LongOpt};
    &[
        LongOpt { name: "guess", neg: true, arg: Arg::None },
        LongOpt { name: "overlay", neg: true, arg: Arg::None },
        LongOpt { name: "auto-advance", neg: true, arg: Arg::None },
        LongOpt { name: "quiet", neg: true, arg: Arg::None },
        LongOpt { name: "recurse-submodules", neg: true, arg: Arg::Optional },
        LongOpt { name: "progress", neg: true, arg: Arg::None },
        LongOpt { name: "merge", neg: true, arg: Arg::None },
        LongOpt { name: "conflict", neg: true, arg: Arg::Required },
        LongOpt { name: "detach", neg: true, arg: Arg::None },
        LongOpt { name: "track", neg: true, arg: Arg::Optional },
        LongOpt { name: "force", neg: true, arg: Arg::None },
        LongOpt { name: "orphan", neg: true, arg: Arg::Required },
        LongOpt { name: "overwrite-ignore", neg: true, arg: Arg::None },
        LongOpt { name: "ignore-other-worktrees", neg: true, arg: Arg::None },
        // `OPT_SET_INT_F(..., PARSE_OPT_NONEG)`.
        LongOpt { name: "ours", neg: false, arg: Arg::None },
        LongOpt { name: "theirs", neg: false, arg: Arg::None },
        LongOpt { name: "patch", neg: true, arg: Arg::None },
        // `OPT_DIFF_UNIFIED` / `OPT_DIFF_INTERHUNK_CONTEXT` are
        // `OPT_INTEGER_F(..., PARSE_OPT_NONEG)` (parse-options.h:627-628).
        LongOpt { name: "unified", neg: false, arg: Arg::Required },
        LongOpt { name: "inter-hunk-context", neg: false, arg: Arg::Required },
        LongOpt { name: "ignore-skip-worktree-bits", neg: true, arg: Arg::None },
        LongOpt { name: "pathspec-from-file", neg: true, arg: Arg::Required },
        LongOpt { name: "pathspec-file-nul", neg: true, arg: Arg::None },
    ]
};

pub fn checkout(args: &[String]) -> Result<ExitCode> {
    let result = checkout_main(args);
    settle_refreshed_index(&result)?;
    result
}

/// An index still held when a switch writes it is the result of `merge_working_tree()`'s
/// `unpack_trees()` between two identical trees (builtin/checkout.c:916, :927), which moved
/// nothing but still marks it `updated_workdir` (unpack-trees.c:2096) for the
/// `post-index-change` hook of that write.
fn mark_held_switch_result() {
    if crate::held_index::is_held() {
        crate::index_racy::mark_updated_workdir();
        crate::unpack_sparse::check_updates();
    }
}

/// Write the index a successful switch refreshed but never handed to a two-way merge, and drop
/// it when the switch failed — git's `merge_working_tree()` commits its lock only on success.
pub(crate) fn settle_refreshed_index(result: &Result<ExitCode>) -> Result<()> {
    match result {
        Ok(code) if *code == ExitCode::SUCCESS => {
            mark_held_switch_result();
            crate::held_index::flush()
        }
        _ => {
            crate::held_index::discard();
            Ok(())
        }
    }
}

fn checkout_main(args: &[String]) -> Result<ExitCode> {
    // git.c:474-476 demotes this command's `RUN_SETUP` to `RUN_SETUP_GENTLY`
    // for a lone `-h` — "demote to GENTLY to allow 'git cmd -h' outside repo" —
    // and `parse_options()` then answers the request before the builtin has
    // looked at a repository. Answering it only after `discover()` made
    // `git checkout -h` outside one die `fatal: not a git repository` at 128, where
    // stock prints the usage block on stdout at exit 0.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }
    // git writes `show_local_changes()` / `report_tracking()` to stdout and
    // `Switched to branch '<b>'` to stderr (builtin/checkout.c). Off a terminal
    // stdio holds the stdout half until `exit()`, so a caller capturing both
    // sees the stderr line first; see `crate::cstdio`.
    crate::cstdio::defer();
    // Every ref this moves carries a reflog line, and git writes those with an
    // identity it synthesizes from the OS when `user.*` is unset — only a
    // `commit` with nothing determinable is refused. Without this a bare runner,
    // a container or a `sudo` shell cannot switch branches at all, and a
    // recursive submodule walk aborts on the first one it reaches.
    let mut repo = crate::setup::discover()?;
    crate::ensure_reflog_identity(&mut repo);

    // `cmd_checkout()` special-cases the exact command line `git checkout -b
    // <branch>` — argv checked literally, so `-B` and any extra option fall out
    // of it — and gives it `git switch -c`'s behaviour by setting
    // `only_merge_on_switching_branches`. With no start-point that makes
    // `switch_branches()` skip `merge_working_tree()` altogether, which is why
    // this one spelling prints no local-changes listing.
    let only_merge_on_switching_branches = args.len() == 2 && args[0] == "-b";

    // --- Argument classification -------------------------------------------
    // `new_branch` is Some((name, reset_if_exists)) for -b / -B.
    // `-b <name>` and `-B <name>`, kept in the two slots git keeps them in
    // (`opts->new_branch` / `opts->new_branch_force`) so both being set is
    // detectable; folded into `new_branch` once that check has run.
    let mut new_branch_create: Option<String> = None;
    let mut new_branch_force: Option<String> = None;
    let mut detach = false;
    let mut quiet = false;
    // `--[no-]progress` → `opts->show_progress`, -1 until given.
    let mut progress: Option<bool> = None;
    // `-f`/`--force` → git's `opts->discard_changes`.
    let mut force = false;
    // `opts->ignore_skipworktree` (builtin/checkout.c:1821).
    let mut ignore_skipworktree = false;
    // `--ignore-other-worktrees`: `opts->ignore_other_worktrees`, which turns off
    // the `die_if_checked_out()` guard below.
    let mut ignore_other_worktrees = false;
    // `-t`/`--track` vs `--no-track`; `None` leaves the decision to
    // `branch.autoSetupMerge`, which is how `checkout -b x origin/x` gets its upstream.
    let mut track: Option<bool> = None;
    // `--track=inherit`: `BRANCH_TRACK_INHERIT` rather than `BRANCH_TRACK_EXPLICIT`
    // (`parse_opt_tracking_mode()`, parse-options-cb.c:305-318). Meaningful only
    // while `track` is `Some(true)`; the last `--track` spelling wins.
    let mut track_inherit = false;
    let mut orphan: Option<String> = None;
    // Which conflict stage `--ours`/`--theirs` writes out (2 = ours, 3 = theirs);
    // the last of the two flags wins, exactly like git's `opts.writeout_stage`.
    let mut writeout_stage: Option<u8> = None;
    // Storage for the `-` / `@{-N}` rewrite `parse_branchname_arg()` applies to
    // the reference operand. Declared ahead of `pre` so the expanded name can be
    // borrowed into it; see the rewrite itself below the option loop.
    let mut prev_branch_expansion: Option<String> = None;
    let mut pre: Vec<&str> = Vec::new(); // positionals before `--`
    let mut post: Vec<&str> = Vec::new(); // pathspecs after `--`
    let mut has_dashdash = false;
    // `None` = fall back to `checkout.guess` (default on); `Some(b)` = `--[no-]guess`.
    let mut guess_flag: Option<bool> = None;
    // Overlay (default) never removes paths; `--no-overlay` deletes paths that
    // match the pathspec but are absent from the source tree. Tri-state, because
    // git's `opts->overlay_mode` starts at -1 and `checkout_branch()` refuses any
    // explicit setting: `if (opts->overlay_mode != -1) die("'%s' cannot be used
    // with switching branches", "--[no]-overlay")` (builtin/checkout.c:1671).
    let mut overlay_mode: Option<bool> = None;
    // `-l` (`opts->new_branch_log`), refused by `checkout_paths()`:
    // `if (opts->new_branch_log) die("'%s' cannot be used with updating paths", "-l")`
    // (builtin/checkout.c:533). Branch reflogs are always written here, so the
    // flag has no effect beyond that refusal.
    let mut new_branch_log = false;
    let mut pathspec_from_file: Option<String> = None;
    let mut pathspec_file_nul = false;
    // `--recurse-submodules[=<pathspec>]` / `--no-recurse-submodules`. `None` =
    // fall back to `submodule.recurse` config; `Some(b)` = explicit flag. With it on,
    // the unpack moves every submodule it touches through `submodule_move_head()`
    // (see [`super::submodule_move`]).
    let mut recurse_submodules: Option<bool> = None;
    // `-U`/`--unified`, `--inter-hunk-context`, `--[no-]auto-advance`: the
    // interactive-hunk-selector options, shared verbatim with `git reset` and
    // refused after the loop exactly as git refuses them without `--patch`.
    let mut patch_opts = super::reset::PatchDiffOpts::default();
    // `-p`/`--patch`: hand the paths to the interactive hunk selector instead of
    // restoring them wholesale.
    let mut patch_mode = false;
    // `-m`/`--merge` → git's `opts->merge`, and `--conflict=<style>`, which
    // implies it (`if (conflict_style) { opts->merge = 1; … }`).
    let mut merge = false;
    let mut conflict_style: Option<String> = None;

    // `parse_short_opt()`'s character loop (parse-options.c:426-461), so `-qb`
    // is `-q -b`. It runs *after* the `args[0] == "-b"` test above, which
    // `cmd_checkout()` makes on the raw argv: `git checkout -bnb` is one word
    // there and does not get `switch -c`'s behaviour.
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];

    let mut i = 0;
    while i < args.len() {
        let orig = args[i].as_str();
        // Respell the token the way `parse_long_opt()` reads it, so any
        // unambiguous prefix lands on the arm its full spelling lands on. Two
        // positions are exempt because parse-options never looks them up: the
        // argument owed to a `-U`/`--unified`/`--inter-hunk-context`, and
        // everything past `--`.
        let resolved;
        let a: &str = if patch_opts.awaiting_value() || has_dashdash {
            orig
        } else {
            if let Some(code) = super::long_takes_no_value(orig, LONG_OPTS) {
                return Ok(code);
            }
            resolved = match super::canonical_long(orig, LONG_OPTS) {
                super::Long::Name(name) => name,
                super::Long::Ambiguous(first, second) => {
                    return Ok(super::ambiguous_option(orig, &first, &second, USAGE))
                }
            };
            resolved.as_ref()
        };
        // A `-U`/`--unified`/`--inter-hunk-context` value still owed is taken
        // verbatim even past `--`, the way parse-options takes it; outside that,
        // these options are only recognised before `--`.
        if patch_opts.awaiting_value() || !has_dashdash {
            match patch_opts.take_arg(a) {
                Err(code) => return Ok(code),
                Ok(true) => {
                    i += 1;
                    continue;
                }
                Ok(false) => {}
            }
        }
        if has_dashdash {
            post.push(orig);
            i += 1;
            continue;
        }
        // Long options that take a value, in `--opt=value` or `--opt value` form.
        // `--conflict` implies `-m` (`if (conflict_style) opts->merge = 1;`) and
        // names the style the three-way markers are written in.
        if a == "--conflict" || a.starts_with("--conflict=") {
            let val = match a.strip_prefix("--conflict=") {
                Some(v) => v.to_string(),
                None => {
                    i += 1;
                    super::value_at(args, i, a)?.to_string()
                }
            };
            if !matches!(val.as_str(), "merge" | "diff3" | "zdiff3") {
                eprintln!("error: unknown conflict style '{val}'");
                return Ok(ExitCode::from(129));
            }
            conflict_style = Some(val);
            i += 1;
            continue;
        }
        // `--track=(direct|inherit)`: the optional-value form of `-t`/`--track`
        // (`parse_opt_tracking_mode()`, parse-options-cb.c:305-318). `direct` is
        // `BRANCH_TRACK_EXPLICIT`, `inherit` is `BRANCH_TRACK_INHERIT`, which
        // `setup_tracking()` answers by copying the start branch's own upstream.
        // An unknown value is git's 129.
        // `-t<mode>` is the same option: `get_value()` hands a short option the
        // rest of its word with no `=` to strip (parse-options.c:48-50), so
        // `-tdirect` is `--track=direct` and `-t direct` is a bare `--track`
        // followed by a start point. `parse_opt_tracking_mode()` spells its
        // refusal `--track` whichever form was typed — measured against stock
        // 2.55.0: `git checkout -t2` is ``error: option `--track' expects
        // "direct" or "inherit"``.
        if let Some(val) = a.strip_prefix("--track=").or_else(|| match a.starts_with("--") {
            true => None,
            false => a.strip_prefix("-t").filter(|rest| !rest.is_empty()),
        }) {
            match val {
                "direct" => (track, track_inherit) = (Some(true), false),
                "inherit" => (track, track_inherit) = (Some(true), true),
                _ => {
                    eprintln!("error: option `--track' expects \"direct\" or \"inherit\"");
                    return Ok(ExitCode::from(129));
                }
            }
            i += 1;
            continue;
        }
        if a == "--pathspec-from-file" || a.starts_with("--pathspec-from-file=") {
            let val = match a.strip_prefix("--pathspec-from-file=") {
                Some(v) => v.to_string(),
                None => {
                    i += 1;
                    super::value_at(args, i, a)?.to_string()
                }
            };
            // `OPT_PATHSPEC_FROM_FILE` is an `OPT_FILENAME` (parse-options.c:223-233).
            crate::parseopt::opt_filename(&mut pathspec_from_file, &val, crate::parseopt::discovered_prefix)?;
            i += 1;
            continue;
        }
        match a {
            "--" => has_dashdash = true,
            // parse_options_step()'s `internal_help`: the block on stdout at
            // exit 0, with no `error:` line — a help request is not a rejection.
            // `--help-all` reaches the same renderer with USAGE_FULL, which this
            // table renders identically: it has no `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => return Ok(super::show_usage(USAGE)),
            // Tracked apart, because git counts the three *pointers* it fills:
            // `if ((!!opts->new_branch + !!opts->new_branch_force +
            // !!opts->new_orphan_branch) > 1) die("options '-b', '-B', and
            // '--orphan' cannot be used together")` (builtin/checkout.c:1926).
            // Collapsing `-b`/`-B` into one slot loses that count, and `-b x -B y`
            // then silently creates `y`.
            "-b" | "-B" => {
                let name = super::value_at(args, i + 1, a)?.to_string();
                if a == "-B" {
                    new_branch_force = Some(name);
                } else {
                    new_branch_create = Some(name);
                }
                i += 1;
            }
            "--orphan" => {
                orphan = Some(super::value_at(args, i + 1, a)?.to_string());
                i += 1;
            }
            // `OPT_STRING(0, "orphan", …)` (builtin/checkout.c:1795) also takes
            // its value attached, `--orphan=<name>`.
            _ if a.starts_with("--orphan=") => {
                orphan = Some(a["--orphan=".len()..].to_string());
            }
            // `OPT_STRING('b', NULL, …)` / `OPT_STRING('B', NULL, …)`
            // (builtin/checkout.c:2097-2100): `parse_short_opt()` hands the rest of
            // the token to `get_arg()` as the value, so `-bname` is `-b name`.
            _ if a.len() > 2 && (a.starts_with("-b") || a.starts_with("-B")) => {
                let name = a[2..].to_string();
                if a.starts_with("-B") {
                    new_branch_force = Some(name);
                } else {
                    new_branch_create = Some(name);
                }
            }
            // `-d` is git's short form of `--detach` (OPT_BOOL('d', "detach")).
            "-d" | "--detach" => detach = true,
            "--no-detach" => detach = false,
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            // git's `-f` sets `opts->discard_changes`, which routes the switch
            // through `reset_tree()` instead of the 2-way merge: local changes
            // are thrown away rather than carried or refused.
            "-f" | "--force" => force = true,
            "--no-force" => force = false,
            "-t" | "--track" => (track, track_inherit) = (Some(true), false),
            "--no-track" => track = Some(false),
            "--ours" | "-2" => writeout_stage = Some(2),
            "--theirs" | "-3" => writeout_stage = Some(3),
            // `opts->merge`: carry local changes across a switch the two-way
            // `unpack_trees()` would otherwise refuse, by stashing them and
            // merging them back afterwards. With a clean worktree it changes
            // nothing.
            "-m" | "--merge" => merge = true,
            "--no-merge" => merge = false,
            // `--no-conflict` NULLs the style string. It does not clear
            // `opts->merge`, because that was set when `--conflict` was seen and
            // nothing sets it back.
            "--no-conflict" => conflict_style = None,
            // The branch reflog is always written here (`RefLog::AndReference`), so
            // `-l` only survives to be refused alongside a pathspec.
            "-l" => new_branch_log = true,
            "--guess" => guess_flag = Some(true),
            "--no-guess" => guess_flag = Some(false),
            "--overlay" => overlay_mode = Some(true),
            "--no-overlay" => overlay_mode = Some(false),
            "--pathspec-file-nul" => pathspec_file_nul = true,
            // The unset sense of the three value-carrying entries: git NULLs the
            // `OPT_STRING`/`OPT_FILENAME` pointer and clears the `OPT_BOOL`, so
            // each is "as if never given".
            "--no-orphan" => orphan = None,
            // accepted and ignored: measured against stock, an earlier --pathspec-from-file survives it.
            "--no-pathspec-from-file" => {}
            "--no-pathspec-file-nul" => pathspec_file_nul = false,
            "--progress" => progress = Some(true),
            "--no-progress" => progress = Some(false),
            // Accepted no-op: ignored-file overwrite is the default, so toggling it
            // changes nothing.
            "--overwrite-ignore" | "--no-overwrite-ignore" => {}
            "--ignore-other-worktrees" => ignore_other_worktrees = true,
            "--no-ignore-other-worktrees" => ignore_other_worktrees = false,
            "--ignore-skip-worktree-bits" => ignore_skipworktree = true,
            "--no-ignore-skip-worktree-bits" => ignore_skipworktree = false,
            "-p" | "--patch" => patch_mode = true,
            "--no-patch" => patch_mode = false,
            "--recurse-submodules" => recurse_submodules = Some(true),
            "--no-recurse-submodules" => recurse_submodules = Some(false),
            // `--recurse-submodules=<value>` limits which submodules move; this
            // port recurses into all active ones rather than honoring the pathspec.
            // The value is still validated: `option_parse_update_submodules()`
            // (submodule.c) takes only a boolean, and anything else is
            // `bad recurse-submodules argument: <value>` at 128.
            _ if a.starts_with("--recurse-submodules=") => {
                let val = &a["--recurse-submodules=".len()..];
                match crate::optint::maybe_bool(val) {
                    Some(on) => recurse_submodules = Some(on),
                    None => crate::git_fatal!("bad recurse-submodules argument: {val}"),
                }
            }
            // Every name the table carries is dispatched above, so anything left
            // with a dash is unknown to stock git too and gets git's own
            // refusal — the `error:` line and the usage block on stderr, at 129.
            _ if a.starts_with('-') && a.len() > 1 => {
                return Ok(super::unknown_option(a, USAGE))
            }
            _ => pre.push(orig),
        }
        i += 1;
    }

    if let Err(code) = patch_opts.finish() {
        return Ok(code);
    }
    // `parse_branchname_arg()` rewrites the reference operand twice before it is
    // resolved:
    //
    // ```c
    // if (!strcmp(arg, "-"))
    //         arg = "@{-1}";
    // ```
    //
    // (builtin/checkout.c:1320-1321), and then `setup_branch_path()`, reached
    // from `setup_new_branch_info_and_source_tree()` (builtin/checkout.c:1373),
    // runs the result through
    // `strbuf_branchname(&buf, branch->name, INTERPRET_BRANCH_LOCAL)`
    // (builtin/checkout.c:705), whose `interpret_nth_prior_checkout()` turns
    // `@{-N}` into the branch that was left N checkouts ago. Both rewrites are
    // local to the *reference* interpretation, so an operand that expands to
    // nothing still reaches the pathspec fallback as the literal the user typed.
    //
    // Without this `git checkout -` reported `pathspec '-' did not match any
    // file(s)` and `git checkout @{-1}` detached instead of switching, because
    // neither spelling names a `refs/heads/` entry.
    if let Some(first) = pre.first() {
        prev_branch_expansion = expand_prev_branch(&repo, first);
    }
    //
    // The same holds for an `@{-N}` that names a branch since deleted: the
    // `repo_get_oid_mb()` of `@{-1}` fails (builtin/checkout.c:1495-1498), the
    // `--guess` DWIM is asked about `@{-1}` itself, and the pathspec error quotes
    // `argv[0]` — `-` or `@{-1}`, never the name it expanded to.
    if let Some(name) = prev_branch_expansion.as_deref() {
        if super::branch::get_oid_mb(&repo, name).is_some() {
            pre[0] = name;
        }
    }
    // `if (conflict_style) { opts->merge = 1; git_xmerge_config(…); }`, run after
    // the whole command line has been parsed — which is why a `--no-conflict`
    // that NULLs the style again also takes the implied `-m` with it. Without
    // the option the style is whatever `merge.conflictStyle` already said, and
    // that alone implies nothing.
    if conflict_style.is_some() {
        merge = true;
    }
    let conflict_style = conflict_style
        .or_else(|| {
            repo.config_snapshot()
                .string("merge.conflictStyle")
                .map(|v| v.to_string())
        })
        .unwrap_or_else(|| "merge".to_string());
    // git collects the hunk-selector options into `add_p_opt` and refuses them
    // right after parse-options, before any ref or pathspec is resolved — so a
    // `-U 3` alongside an unknown branch reports the option, not the branch
    // (verified against git 2.55.0).
    if let Some(code) = patch_opts.require_patch(patch_mode) {
        return Ok(code);
    }

    // `if ((!!opts->new_branch + !!opts->new_branch_force + !!opts->new_orphan_branch) > 1)
    //     die(_("options '-%c', '-%c', and '%s' cannot be used together"),
    //         cb_option, toupper(cb_option), "--orphan");`
    // (builtin/checkout.c:1926). `cb_option` is 'b' for `checkout`, so the three
    // names are spelled `-b`, `-B` and `--orphan` here.
    if (new_branch_create.is_some() as u8)
        + (new_branch_force.is_some() as u8)
        + (orphan.is_some() as u8)
        > 1
    {
        crate::git_fatal!("options '-b', '-B', and '--orphan' cannot be used together");
    }
    // The three slots collapse into one only once the count above has run, in
    // git's own precedence: `if (new_branch_force) new_branch = new_branch_force;
    // if (new_orphan_branch) new_branch = new_orphan_branch;` (checkout.c:1957-1962).
    let new_branch = match (new_branch_create, new_branch_force) {
        (_, Some(name)) => Some((name, true)),
        (Some(name), None) => Some((name, false)),
        (None, None) => None,
    };

    // `if (opts->overlay_mode == 1 && opts->patch_mode)
    //     die(_("options '%s' and '%s' cannot be used together"), "-p", "--overlay");`
    // (builtin/checkout.c:1931). Only the *set* sense collides: `-p --no-overlay`
    // is a supported combination.
    if overlay_mode == Some(true) && patch_mode {
        crate::git_fatal!("options '-p' and '--overlay' cannot be used together");
    }

    // `-p`: `git checkout -p [<tree-ish>] [--] [<pathspec>...]` selects hunks to
    // restore into BOTH the index and the worktree (git's `ADD_P_CHECKOUT`). The
    // exact patch mode depends on the source: the index when no tree-ish is
    // given, `HEAD` verbatim, and any other tree-ish resolved to its hex oid —
    // `checkout_paths()` does the same substitution because `diff-index` cannot
    // take an `<a>...<b>` range.
    // `if (opts->pathspec_from_file) { … if (opts->patch_mode) die(…) }`
    // (builtin/checkout.c:2043) runs in `cmd_checkout()` itself, ahead of both
    // halves' own option gates, so it is checked before them here too.
    // `else if (opts->pathspec_file_nul) die(_("the option '%s' requires '%s'"), …)` — judged
    // before the `-p` pairing and ahead of every branch-creation check.
    if pathspec_file_nul && pathspec_from_file.is_none() {
        crate::git_fatal!("the option '--pathspec-file-nul' requires '--pathspec-from-file'");
    }
    if patch_mode && pathspec_from_file.is_some() {
        crate::git_fatal!("options '--pathspec-from-file' and '--patch' cannot be used together");
    }

    // ```c
    // /* --track without -c/-C/-b/-B/--orphan should DWIM */
    // if (opts->track != BRANCH_TRACK_UNSPECIFIED && !opts->new_branch) {
    //         const char *argv0 = argv[0];
    //         if (!argc || !strcmp(argv0, "--"))
    //                 die(_("--track needs a branch name"));
    //         skip_prefix(argv0, "refs/", &argv0);
    //         skip_prefix(argv0, "remotes/", &argv0);
    //         argv0 = strchr(argv0, '/');
    //         if (!argv0 || !argv0[1])
    //                 die(_("missing branch name; try -%c"), cb_option);
    //         opts->new_branch = argv0 + 1;
    // }
    // ```
    // (builtin/checkout.c:1964-1975.) It runs in `cmd_checkout()` before either
    // half's option gates, so `--track` with no usable start-point is refused
    // ahead of everything, and the branch it derives is visible to the
    // `--detach`/pathspec checks below. `--no-track` reaches it too: git tests
    // `!= BRANCH_TRACK_UNSPECIFIED`, and `--no-track` is `BRANCH_TRACK_NEVER`.
    let new_branch = match new_branch {
        Some(nb) => Some(nb),
        // `opts->new_branch` has already absorbed `--orphan` by the time the DWIM
        // block runs (`if (opts->new_orphan_branch) opts->new_branch =
        // opts->new_orphan_branch;`, checkout.c:1961-1962, immediately above it),
        // so `--orphan` suppresses the DWIM and reaches `'--orphan' cannot be
        // used with '-t'` in `checkout_branch()` instead.
        None if track.is_some() && orphan.is_none() => {
            // `argv[0]` after parse-options, which keeps the `--` for `checkout`.
            let argv0 = if has_dashdash && pre.is_empty() {
                Some("--")
            } else {
                pre.first().copied()
            };
            let Some(argv0) = argv0 else {
                crate::git_fatal!("--track needs a branch name");
            };
            if argv0 == "--" {
                crate::git_fatal!("--track needs a branch name");
            }
            let stem = argv0.strip_prefix("refs/").unwrap_or(argv0);
            let stem = stem.strip_prefix("remotes/").unwrap_or(stem);
            match stem.split_once('/') {
                Some((_, rest)) if !rest.is_empty() => Some((rest.to_string(), false)),
                _ => crate::git_fatal!("missing branch name; try -b"),
            }
        }
        None => None,
    };

    // `opts->pathspec.nr != 0`: whatever `parse_branchname_arg()` left behind
    // once it took its 0-or-1 leading ref. It is the single switch git's own
    // `cmd_checkout()` tail hangs on — `checkout_paths()` when there is a
    // pathspec, `checkout_branch()` when there is not — and the two halves
    // refuse *different* option combinations, so the gates below need it too.
    //
    // With `--` the split is literal. Without one, the leading positional is the
    // ref whenever it names a branch, resolves as a rev, is the `HEAD`/`@`
    // spelling, or DWIMs to a unique remote branch; anything else is a pathspec,
    // as is every positional after a `-b`/`-B`/`--orphan`/`-t` start-point.
    // `dwim_new_local_branch`: `--[no-]guess` on the command line, else `checkout.guess`
    // (default on). It gates whether `parse_branchname_arg()` consults
    // `unique_tracking_name()` at all, which is what decides between "this operand is a
    // ref" and "this operand is a pathspec" — so it has to be known before that split.
    let guess = guess_flag
        .unwrap_or_else(|| repo.config_snapshot().boolean("checkout.guess") != Some(false));
    // Whether a lone leading operand is a revision (a branch, a rev, or a DWIM remote branch)
    // rather than a pathspec — `parse_branchname_arg()`'s split.
    // A DWIM lookup that dies (a malformed remote setting) is kept here and raised once the
    // operand split is done, since this closure can only answer yes or no.
    let dwim_error: std::cell::RefCell<Option<anyhow::Error>> = std::cell::RefCell::new(None);
    let names_a_revision = |spec: &str| {
        repo.try_find_reference(format!("refs/heads/{spec}").as_str())
            .ok()
            .flatten()
            .is_some()
            || crate::objname::resolve_quiet(&repo, spec).is_some()
            // Only when the DWIM is allowed to run: with `--no-guess` git never
            // calls `parse_remote_branch()`, so a name that exists only on a remote
            // stays an ordinary pathspec.
            || (guess
                && match unique_remote_branch(&repo, spec) {
                    Ok(found) => matches!(found, Dwim::One(_)),
                    Err(e) => {
                        dwim_error.borrow_mut().get_or_insert(e);
                        false
                    }
                })
    };
    let path_op = if pathspec_from_file.is_some() {
        true
    } else if has_dashdash {
        !post.is_empty()
    } else if new_branch.is_some() || orphan.is_some() || track == Some(true) {
        // The one positional those forms accept is their start-point.
        pre.len() > 1
    } else {
        match pre.len() {
            0 => false,
            1 => {
                let spec = pre[0];
                // `HEAD` and `@` are revisions only while `HEAD` resolves: on an
                // unborn branch `repo_get_oid_mb()` fails for them as for any name,
                // and they are pathspecs (builtin/checkout.c:1476-1518).
                !names_a_revision(spec)
            }
            _ => true,
        }
    };
    if let Some(e) = dwim_error.take() {
        return Err(e);
    }

    // `opts->overlay_mode` resolved for the path forms: git's default is on
    // (`-1` behaves as overlay), and only `--no-overlay` turns it off.
    let overlay = overlay_mode.unwrap_or(true);

    if path_op {
        // `checkout_paths()`'s own refusals, in its order (builtin/checkout.c:530-551).
        if track.is_some() {
            crate::git_fatal!("'--track' cannot be used with updating paths");
        }
        if new_branch_log {
            crate::git_fatal!("'-l' cannot be used with updating paths");
        }
        if merge && patch_mode {
            crate::git_fatal!("options '--merge' and '--patch' cannot be used together");
        }
        // `if (opts->force_detach) die("git checkout: --detach does not take a
        // path argument '%s'")` (builtin/checkout.c:2031). Reported against the
        // first pathspec, and reached before `checkout_paths()`'s own
        // `'--detach' cannot be used with updating paths`.
        if detach {
            let first = if has_dashdash { post.first() } else { pre.first() };
            if let Some(first) = first {
                crate::git_fatal!("git checkout: --detach does not take a path argument '{first}'");
            }
        }
        // `if (1 < !!opts->writeout_stage + !!opts->force + !!opts->merge)`
        // (builtin/checkout.c:2054) — one message for all three pairings.
        if (writeout_stage.is_some() as u8) + (force as u8) + (merge as u8) > 1 {
            crate::git_fatal!(
                "git checkout: --ours/--theirs, --force and --merge are incompatible when\nchecking out of the index."
            );
        }
    } else if patch_mode {
        // `if (opts->patch_mode || opts->pathspec.nr) ret = checkout_paths(...)`
        // (builtin/checkout.c:2076): `--patch` alone reaches `checkout_paths()`,
        // so a `-p` with no pathspec meets *its* refusals, in its order
        // (builtin/checkout.c:530-551), never `checkout_branch()`'s. `ignore_unmerged`
        // is only ever set by `--force` here (:1922), which is why `-p --ours` is
        // not refused. `opts->new_branch` has already absorbed `--orphan` (:1957-1962).
        if track.is_some() {
            crate::git_fatal!("'--track' cannot be used with updating paths");
        }
        if new_branch_log {
            crate::git_fatal!("'-l' cannot be used with updating paths");
        }
        if force {
            crate::git_fatal!("'--force' cannot be used with updating paths");
        }
        if detach {
            crate::git_fatal!("'--detach' cannot be used with updating paths");
        }
        if merge {
            crate::git_fatal!("options '--merge' and '--patch' cannot be used together");
        }
        if let Some(name) = orphan.as_deref().or(new_branch.as_ref().map(|(n, _)| n.as_str())) {
            crate::git_fatal!("Cannot update paths and switch to branch '{name}' at the same time.");
        }
    } else {
        // `checkout_branch()`'s refusals (builtin/checkout.c:1667-1699).
        if overlay_mode.is_some() {
            crate::git_fatal!("'--[no]-overlay' cannot be used with switching branches");
        }
        if writeout_stage.is_some() {
            // `noop_switch`: no ref named, nothing created, no `--detach`.
            let noop_switch = pre.is_empty() && new_branch.is_none() && !detach;
            if noop_switch {
                crate::git_fatal!("'--ours/--theirs' needs the paths to check out");
            }
            crate::git_fatal!("'--ours/--theirs' cannot be used with switching branches");
        }
        if force && merge {
            crate::git_fatal!("'-f' cannot be used with '-m'");
        }
        // `opts->new_branch` here is the merged slot, so `--orphan` is covered.
        if detach && (new_branch.is_some() || orphan.is_some()) {
            crate::git_fatal!("'--detach' cannot be used with '-b/-B/--orphan'");
        }
        // `else if (opts->force_detach) { if (track != …UNSPECIFIED) die("'--detach'
        // cannot be used with '-t'") }` has no counterpart here: `--track` without
        // a created branch already died in the DWIM block above, and with one
        // `--detach` collides at `-b/-B/--orphan` first.
        if orphan.is_some() && track.is_some() {
            crate::git_fatal!("'--orphan' cannot be used with '-t'");
        }
    }


    if patch_mode {
        // Without `--`, a leading positional is the tree-ish only when it
        // resolves as a revision; otherwise every positional is a pathspec.
        let (rev, specs): (Option<&str>, &[&str]) = if has_dashdash {
            match pre.len() {
                0 => (None, post.as_slice()),
                1 => (Some(pre[0]), post.as_slice()),
                _ => crate::git_fatal!("only one <tree-ish> may precede `--`"),
            }
        } else if !pre.is_empty() && crate::objname::resolve_quiet(&repo, pre[0]).is_some() {
            (Some(pre[0]), &pre[1..])
        } else {
            (None, pre.as_slice())
        };
        let revision = match rev {
            None | Some("HEAD") => rev.map(str::to_string),
            Some(r) => {
                // `parse_branchname_arg()` runs before `--patch` hands off to
                // `add-interactive`, so a name that does not resolve, or resolves
                // to an id this repository has no tree for, is reported here —
                // not by the revision parser, whose error named a vendored
                // `src/ported/…` path and exited 1.
                let Some(id) = crate::objname::resolve(&repo, r) else {
                    crate::git_fatal!("invalid reference: {r}");
                };
                classify_tree_ish(&repo, id)?;
                Some(id.to_string())
            }
        };
        let specs: Vec<String> = specs.iter().map(|s| s.to_string()).collect();
        return super::add_patch::run(
            &repo,
            super::add_patch::Mode::Checkout,
            revision.as_deref(),
            patch_opts.to_interactive(false),
            &specs,
        );
    }

    // `should_update_submodules()`: the explicit flag wins, else `submodule.recurse`.
    set_recurse_submodules(super::submodule_move::should_update_submodules(&repo, recurse_submodules));

    // `if (opts->source_tree && (opts->merge || opts->writeout_stage))`
    // (builtin/checkout.c): the three-way and stage-picking forms read the
    // *index*, so naming a tree to read from instead is refused before anything
    // is resolved. `opts->source_tree` is set only when a tree-ish operand
    // precedes pathspecs, which is exactly this shape.
    let source_tree_with_paths = if has_dashdash {
        pre.len() == 1 && !post.is_empty()
    } else {
        pre.len() > 1 && crate::objname::resolve_quiet(&repo, pre[0]).is_some()
    };
    if source_tree_with_paths
        && new_branch.is_none()
        && orphan.is_none()
        && (merge || writeout_stage.is_some())
    {
        crate::git_fatal!(
            "'--merge', '--ours', or '--theirs' cannot be used when checking out of a tree"
        );
    }

    // ```c
    // if (opts->show_progress < 0) {
    //         if (opts->quiet)
    //                 opts->show_progress = 0;
    //         else
    //                 opts->show_progress = isatty(2);
    // }
    // ```
    //
    // (builtin/checkout.c:1909-1913.)
    set_show_progress(progress.unwrap_or_else(|| !quiet && std::io::IsTerminal::is_terminal(&std::io::stderr())));

    // --- Dispatch -----------------------------------------------------------
    // `--pathspec-from-file`: pathspecs come from the file (or stdin for `-`),
    // never the command line. A single positional may still precede them as the
    // `<tree-ish>` source; anything else is git's incompatibility error.
    if let Some(file) = pathspec_from_file {
        // A lone operand that is no revision is a pathspec argument too.
        let pathspec_arg = has_dashdash
            || !post.is_empty()
            || pre.len() > 1
            || pre.first().is_some_and(|p| !names_a_revision(p));
        if let Some(e) = dwim_error.take() {
            return Err(e);
        }
        if pathspec_arg {
            crate::git_fatal!("'--pathspec-from-file' and pathspec arguments cannot be used together");
        }
        if detach {
            crate::git_fatal!("options '--pathspec-from-file' and '--detach' cannot be used together");
        }
        // The file is read before the branch-creation / stage-side refusal.
        let specs = super::commit::read_pathspec_file(&file, pathspec_file_nul)?;
        if new_branch.is_some() || orphan.is_some() || writeout_stage.is_some() {
            crate::git_fatal!("--pathspec-from-file cannot be combined with branch creation or --ours/--theirs");
        }
        let refs: Vec<&str> = specs.iter().map(String::as_str).collect();
        return match pre.len() {
            0 => restore_from_index(&repo, &refs, false, quiet, merge_opt(merge, &conflict_style, ""), force, ignore_skipworktree),
            // `--pathspec-from-file` rejects a `--` above, so this is the bare
            // form: stock reports `Updated N paths from <tree>` here.
            1 if names_a_revision(pre[0]) => {
                restore_from_tree(&repo, pre[0], &refs, overlay, true, quiet, ignore_skipworktree)
            }
            // A lone operand that is no revision, or anything after a tree-ish, is a
            // pathspec argument, which `--pathspec-from-file` refuses.
            _ => crate::git_fatal!("'--pathspec-from-file' and pathspec arguments cannot be used together"),
        };
    }

    // `--orphan <name> [<start>]`: start an unborn branch off `<start>`'s tree.
    if let Some(name) = orphan {
        refuse_paths_beside_new_branch(&repo, &name, &pre, &post, has_dashdash)?;
        return orphan_checkout(&repo, &name, pre.first().copied(), quiet, force, new_branch_log);
    }

    // `--ours`/`--theirs <path>…`: write one conflict side into the worktree.
    if let Some(stage) = writeout_stage {
        let paths = if has_dashdash { &post } else { &pre };
        if paths.is_empty() {
            eprintln!("fatal: '--ours/--theirs' needs the paths to check out");
            return Ok(ExitCode::from(128));
        }
        return restore_conflict_stage(&repo, paths, stage, !has_dashdash, quiet);
    }

    if let Some((name, reset)) = new_branch {
        refuse_paths_beside_new_branch(&repo, &name, &pre, &post, has_dashdash)?;
        // ```c
        // if (opts->new_branch) {
        //         struct strbuf buf = STRBUF_INIT;
        //
        //         if (opts->new_branch_force)
        //                 opts->branch_exists = validate_branchname(opts->new_branch, &buf);
        //         else
        //                 opts->branch_exists =
        //                         validate_new_branchname(opts->new_branch, &buf, 0);
        //         strbuf_release(&buf);
        // }
        // ```
        //
        // (builtin/checkout.c:2065-2074.) Both halves go through
        // `check_branch_ref()`, whose first act is `copy_branchname()`
        // (refs.c:762-765) — so `-b @{-1}` names the branch that mark resolves
        // to, not a ref literally called `@{-1}`, and `create_branch()` creates
        // that same rewritten name (branch.c:373-383). The refusals disagree
        // about which spelling they name: `validate_branchname()` names the
        // operand as typed, while `validate_new_branchname()`'s "already exists"
        // names `ref->buf + strlen("refs/heads/")` (branch.c:478-479), the
        // rewritten one — which the collision check downstream reports.
        let name = {
            let rewritten =
                match super::branch::copy_branchname(&repo, &name, super::branch::Interpret::Local)
                {
                    Ok(n) => n,
                    // `interpret_branch_mark()`'s `die(err.buf)` for a mark on a
                    // branch with no upstream.
                    Err(message) => {
                        eprintln!("fatal: {message}");
                        return Ok(ExitCode::from(128));
                    }
                };
            if !super::branch::valid_branch_name(&rewritten) {
                eprintln!("fatal: '{name}' is not a valid branch name");
                crate::advice::Advice::RefSyntax.advise_in(&repo, "See 'git help check-ref-format'");
                return Ok(ExitCode::from(128));
            }
            rewritten
        };
        let start = pre.first().copied().unwrap_or("HEAD");
        // On an UNBORN HEAD (a fresh `git init`, or a clone of an empty repo)
        // there is no commit for the default start-point to resolve to, and git
        // still succeeds: `-b`/`-B` with no explicit start just re-points the
        // unborn HEAD at the new name. Resolving "HEAD" here instead would fail
        // with a rev-spec parse error and make `checkout -B main` unusable in an
        // empty repository.
        if pre.is_empty() && repo.head()?.is_unborn() {
            return switch_unborn_to_new_branch(&repo, &name, quiet);
        }
        // `-B` resets an existing branch, and `create_branch()` refuses to move
        // one another worktree has checked out (branch.c:400, through
        // `validate_new_branchname()`). `-b` cannot reach it: a name that already
        // exists is refused by the `already exists` check first.
        if reset {
            if let Some(code) = refuse_branch_in_other_worktree(&repo, &name, ignore_other_worktrees) {
                return Ok(code);
            }
        }
        return create_and_switch(
            &repo,
            &name,
            reset,
            start,
            None,
            quiet,
            // `opts->track`, or `cfg->branch_track` when neither `--track` nor
            // `--no-track` was given (builtin/checkout.c:1702-1703).
            super::switch::resolve_track(&repo, track, track_inherit),
            !only_merge_on_switching_branches,
            force,
            merge_opt(merge, &conflict_style, &name),
            new_branch_log,
        );
    }

    // `-t`/`--no-track` without `-b`/`-B`/`--orphan` no longer reaches here: the
    // DWIM block above has already turned it into a branch creation, or refused.

    if has_dashdash && !post.is_empty() {
        return match pre.len() {
            0 => restore_from_index(&repo, &post, false, quiet, merge_opt(merge, &conflict_style, ""), force, ignore_skipworktree),
            // Reached only under `has_dashdash`, and stock stays silent for the
            // `--` form even though it updates the same paths.
            1 => restore_from_tree(&repo, pre[0], &post, overlay, false, quiet, ignore_skipworktree),
            _ => crate::git_fatal!("only one <tree-ish> may precede `--`"),
        };
    }
    if has_dashdash && pre.len() > 1 {
        // `if (dash_dash_pos >= 2) die(_("only one reference expected, %d given."), dash_dash_pos)`
        // (builtin/checkout.c:1440).
        crate::git_fatal!("only one reference expected, {} given.", pre.len());
    }
    // `--` with nothing after it leaves `opts->pathspec` empty, and
    // `checkout_main()` (builtin/checkout.c:1719) sends an empty pathspec to
    // `checkout_branch()` — so `git checkout <branch> --` really does switch
    // branches, exactly as the spelling without the separator does. Only the
    // operand-less `git checkout --` stays where it is, and it does so through
    // the same no-operand path below. Measured against git 2.50.1:
    // `git checkout b1 --` answers `Switched to branch 'b1'`.

    // No `--`, no -b/-B.
    if pre.is_empty() {
        // `switch_branches()` (builtin/checkout.c:1195-1199): with no operand the
        // branch is "HEAD" at the current commit, and there is none to take.
        if head_commit_id(&repo).is_none() {
            crate::git_fatal!("You are on a branch yet to be born");
        }
        // `git checkout --detach` with no revision detaches at the CURRENT HEAD:
        // git resolves the missing argument to HEAD rather than erroring
        // (builtin/checkout.c, `opts->force_detach && !argc`). The worktree is
        // already at that commit, so this is a ref-only move.
        if detach {
            let head = repo
                .head_id()
                .map_err(|_| anyhow::anyhow!("you are on a branch yet to be born"))?
                .detach();
            let commit = head.attach(&repo).object()?.peel_to_commit()?;
            let code = detached_checkout(&repo, "HEAD", commit, quiet, true, force, merge_opt(merge, &conflict_style, "HEAD"))?;
            return Ok(code);
        }
        // `git checkout` with neither a ref nor a pathspec is not an error:
        // `switch_branches()` names the missing branch "HEAD", takes the current
        // commit, and `update_refs_for_switch()` then does nothing to any ref.
        // Only the worktree reconciliation happens.
        let code = checkout_head_in_place(&repo, quiet, force, merge_opt(merge, &conflict_style, "HEAD"))?;
        return Ok(code);
    }

    // Single positional: prefer ref interpretation (branch → switch; else rev →
    // detach); fall back to a bare path restore from the index.
    if pre.len() == 1 {
        let spec = pre[0];
        // `parse_branchname_arg()` resolves through `get_oid_mb()`
        // (`builtin/checkout.c:1476`), so everything `get_oid_basic()` raises is
        // raised here, ahead of anything the checkout itself prints — the
        // ambiguity warnings, `read_ref_at()`'s warning and its two `die()`s,
        // `interpret_branch_mark()`'s `die()` and `peel_onion()`'s `error()`.
        // `--quiet` suppresses none of it: `repo_get_oid_mb()` passes
        // `GET_OID_COMMITTISH` alone, so stock warns under `git checkout -q` too.
        // Reaching only the first two left `git checkout 'HEAD@{99}'` reporting
        // `pathspec … did not match any file(s)` where stock dies with
        // `log for 'HEAD' only has 3 entries`.
        // `repo_get_oid_mb()` (object-name.c:1308-1353), not a plain
        // `repo_get_oid()`: an operand holding `...` is the *merge base* of its
        // two sides, which is what makes `git checkout branch1...` land on the
        // fork point of `branch1` and `HEAD`. Shared with `git branch`'s
        // start-point, git's other caller of the same function.
        let resolved = super::branch::get_oid_mb(&repo, spec);
        // And then `setup_new_branch_info_and_source_tree()`: a second resolution
        // and the `refs/heads/<name>` override — see [`setup_new_branch_info_rev`].
        // It is reached only when the first resolution answered:
        // `parse_branchname_arg()` returns at `builtin/checkout.c:1518` otherwise,
        // which is why `git checkout 'HEAD^{blob}'` prints `error: …` once and not
        // twice.
        let rev = resolved.map(|rev| setup_new_branch_info_rev(&repo, spec, rev));
        // A revspec like `HEAD~3` is not a valid ref *name* (`~` is rejected by
        // ref validation), so treat a lookup error as "not a branch" and let the
        // `rev_parse_single` path below resolve and detach-checkout it.
        let is_branch = repo
            .try_find_reference(format!("refs/heads/{spec}").as_str())
            .ok()
            .flatten()
            .is_some();
        if is_branch && !detach {
            // ```c
            // if (new_branch_info->path && !opts->force_detach &&
            //     !opts->new_branch && !opts->ignore_other_worktrees) {
            //         ...
            //         if (head_ref && (!(flag & REF_ISSYMREF) || strcmp(head_ref, new_branch_info->path)))
            //                 die_if_checked_out(new_branch_info->path, 1);
            // }
            // ```
            //
            // (builtin/checkout.c:1874-1883.) `--detach` and `-b`/`-B` reach
            // their own paths, so what is left here is the plain branch switch —
            // and the `strcmp` guard is why switching to the branch this worktree
            // is already on is never a refusal.
            if let Some(code) = refuse_branch_in_other_worktree(&repo, spec, ignore_other_worktrees) {
                return Ok(code);
            }
            let code =
                switch_to_branch_opts(&repo, spec, quiet, force, None, merge_opt(merge, &conflict_style, spec), true)?;
            return Ok(code);
        }
        // `git checkout HEAD` (and its `@` spelling) is not a detach: with no
        // `refs/heads/HEAD` to resolve, `new_branch_info->path` stays NULL while
        // its name is "HEAD", and `update_refs_for_switch()`'s first arm leaves
        // every ref alone. Only the worktree reconciliation runs.
        if !detach && matches!(spec, "HEAD" | "@") && !is_branch && rev.is_some() {
            let code = checkout_head_in_place(&repo, quiet, force, merge_opt(merge, &conflict_style, "HEAD"))?;
            return Ok(code);
        }
        // `get_oid_mb()`, not a bare `rev_parse_single()`: a full-length hex name
        // *is* the object id, decoded without consulting the odb, so an id this
        // repository does not have still resolves here and reaches the classifier
        // below — which reports the missing object the way git does. Resolving it
        // through the odb instead made `git checkout <sha-from-an-email>` fall
        // through to the pathspec branch and report "did not match any file(s)".
        // Quiet: `parse_branchname_arg()` put this same operand through
        // `get_oid_mb()` above, which is the one resolution git warns for. This is
        // that resolution's result being used, not a second visit to
        // `get_oid_basic()` — warning again made `git checkout --detach <ambiguous>`
        // print two `refname … is ambiguous` lines where git prints one.
        // `rev` carries the `refs/heads/<name>` override, for the detaching half
        // of the command too: `setup_new_branch_info_and_source_tree()` runs
        // before `checkout_branch()` sees `--detach`, so `git checkout --detach
        // <name>` detaches at the branch.
        if let Some(id) = rev {
            let commit = match classify_tree_ish(&repo, id)? {
                TreeIsh::Commit(commit) => commit,
                // A tree is a legitimate `source_tree`, so `parse_branchname_arg()`
                // accepts it; with no paths to restore from it, `checkout_branch()`
                // is what refuses, by name.
                TreeIsh::Tree(_) => {
                    crate::git_fatal!("Cannot switch branch to a non-commit '{spec}'")
                }
            };
            let code =
                detached_checkout(&repo, spec, commit, quiet, detach, force, merge_opt(merge, &conflict_style, spec))?;
            return Ok(code);
        }
        // DWIM (`--guess`, default on via `checkout.guess`): a bare name that is
        // not a local ref and does not resolve as a rev, but names a branch on
        // exactly one remote, becomes `-b <name> --track <remote>/<name>` — git's
        // `dwim_new_local_branch` path in `builtin/checkout.c`.
        //
        // `--detach` does not turn it off: `dwim_ok` is `!patch_mode &&
        // dwim_new_local_branch && track == UNSPECIFIED && !new_branch`, with no mention of
        // `force_detach`, so the DWIM still fires and still sets `*new_branch = arg`. The
        // refusal comes afterwards, from `if (opts->force_detach && opts->new_branch)`
        // (builtin/checkout.c:1690-1692) — which is why `git checkout --detach <b>`, for a
        // `<b>` that exists only on a remote, complains about `-b/-B/--orphan` options the
        // command line never carried.
        if guess {
            match unique_remote_branch(&repo, spec)? {
                Dwim::One(remote_short) => {
                    if detach {
                        crate::git_fatal!("'--detach' cannot be used with '-b/-B/--orphan'");
                    }
                    let full_remote = format!("refs/remotes/{remote_short}");
                    let code = create_and_switch(
                        // `dwim_ok` required `track == BRANCH_TRACK_UNSPECIFIED`, so the
                        // DWIM'd branch is created under `cfg->branch_track`
                        // (builtin/checkout.c:1702-1703): `branch.autoSetupMerge=false`
                        // leaves it without an upstream.
                        &repo, spec, false, &remote_short, Some(&full_remote), quiet,
                        super::switch::resolve_track(&repo, None, false),
                        true, force, merge_opt(merge, &conflict_style, spec), new_branch_log,
                    )?;
                    return Ok(code);
                }
                Dwim::Many { remotes } => {
                    crate::advice::ambiguous_remote_branch_name(&repo, "checkout", spec, &remotes);
                    eprintln!(
                        "fatal: '{spec}' matched multiple ({}) remote tracking branches",
                        remotes.len()
                    );
                    return Ok(ExitCode::from(128));
                }
                Dwim::None => {}
            }
        }
        // `if (has_dash_dash) die(_("invalid reference: %s"), arg);`
        // (builtin/checkout.c:1512-1513): with `--` after it the operand can only
        // have been a revision.
        if has_dashdash {
            crate::git_fatal!("invalid reference: {spec}");
        }
        // Not a ref/rev — treat as a path restore from the index (bare form).
        return restore_from_index(&repo, &pre, true, quiet, merge_opt(merge, &conflict_style, ""), force, ignore_skipworktree);
    }

    // Multiple positionals, no `--`: if the first resolves to a tree-ish it is the
    // source and the rest are paths; otherwise all are paths from the index.
    if crate::objname::resolve_quiet(&repo, pre[0]).is_some() {
        // ```c
        // if (!has_dash_dash) {	/* case (3).(d) -> (1) */
        //         /*
        //          * Do not complain the most common case
        //          *	git checkout branch
        //          * even if there happen to be a file called 'branch';
        //          * it would be extremely annoying.
        //          */
        //         if (argc)
        //                 verify_non_filename(prefix, arg);
        // }
        // ```
        //
        // (`parse_branchname_arg()`, builtin/checkout.c.) The exemption is for a
        // *lone* operand; once paths follow it, a leading operand that is also a
        // file on disk is ambiguous and `verify_non_filename()` (setup.c) dies.
        // Without it `git checkout world all` silently restored `all` out of the
        // branch `world` where git refuses, and the refusal is position-aware:
        // from a subdirectory `world` names no file there, so the same command
        // goes through.
        if let Some(code) = verify_non_filename(&repo, pre[0]) {
            return Ok(code);
        }
        return restore_from_tree(&repo, pre[0], &pre[1..], overlay, true, quiet, ignore_skipworktree);
    }
    restore_from_index(&repo, &pre, true, quiet, merge_opt(merge, &conflict_style, ""), force, ignore_skipworktree)
}

/// ```c
/// void verify_non_filename(const char *prefix, const char *arg)
/// {
///         if (!is_inside_work_tree() || is_inside_git_dir())
///                 return;
///         if (*arg == '-')
///                 return; /* flag */
///         if (!check_filename(prefix, arg))
///                 return;
///         die(_("ambiguous argument '%s': both revision and filename\n"
///               "Use '--' to separate paths from revisions, like this:\n"
///               "'git <command> [<revision>...] -- [<file>...]'"), arg);
/// }
/// ```
///
/// (setup.c.) `Some(code)` is that `die()`; `None` means the operand is safe to
/// read as a revision.
fn verify_non_filename(repo: &gix::Repository, arg: &str) -> Option<ExitCode> {
    if repo.workdir().is_none() || arg.starts_with('-') || !check_filename(repo, arg) {
        return None;
    }
    eprintln!(
        "fatal: ambiguous argument '{arg}': both revision and filename\n\
         Use '--' to separate paths from revisions, like this:\n\
         'git <command> [<revision>...] -- [<file>...]'"
    );
    Some(ExitCode::from(128))
}

/// ```c
/// int check_filename(const char *prefix, const char *arg)
/// {
///         …
///         if (skip_prefix(arg, ":/", &arg)) {
///                 if (!*arg) /* ":/" is root dir, always exists */
///                         return 1;
///                 prefix = NULL;
///         } else if (skip_prefix(arg, ":!", &arg) ||
///                    skip_prefix(arg, ":^", &arg)) {
///                 if (!*arg) /* excluding everything is silly, but allowed */
///                         return 1;
///         }
///
///         if (prefix)
///                 arg = to_free = prefix_filename(prefix, arg);
///
///         if (!lstat(arg, &st)) { … return 1; /* file exists */ }
///         if (is_missing_file_error(errno)) { … return 0; }
///         die_errno(_("failed to stat '%s'"), arg);
/// }
/// ```
///
/// (setup.c.) `lstat()`, so a dangling symlink still counts as a file. git runs
/// with the worktree root as its directory and joins `prefix`; here the process
/// is already in the subdirectory, so a plain relative path needs no join —
/// except after `:/`, which drops the prefix and means the worktree root.
fn check_filename(repo: &gix::Repository, arg: &str) -> bool {
    let (rest, from_root) = match arg.strip_prefix(":/") {
        Some(rest) => (rest, true),
        None => match arg.strip_prefix(":!").or_else(|| arg.strip_prefix(":^")) {
            Some(rest) => (rest, false),
            None => (arg, false),
        },
    };
    if rest.is_empty() && rest.len() != arg.len() {
        return true;
    }
    let path = match from_root {
        true => repo.workdir().map(|w| w.join(rest)),
        false => Some(std::path::PathBuf::from(rest)),
    };
    path.is_some_and(|p| std::fs::symlink_metadata(p).is_ok())
}

/// What an object name means to the checkout family once it has been resolved
/// to an id — the two outcomes `parse_branchname_arg()` distinguishes.
pub(super) enum TreeIsh<'repo> {
    /// `lookup_commit_reference_gently()` found a commit; an annotated tag peels
    /// through to the commit it points at.
    Commit(gix::Commit<'repo>),
    /// Not a commit, but `parse_tree_indirect()` reached a tree. git keeps this
    /// as `source_tree`: it can be restored *from*, but not switched *to*.
    Tree(ObjectId),
}

impl TreeIsh<'_> {
    /// `*source_tree` as `parse_branchname_arg()` sets it: a commit contributes
    /// `repo_get_commit_tree()`, a tree is already one.
    pub(super) fn source_tree(self) -> Result<ObjectId> {
        Ok(match self {
            TreeIsh::Commit(commit) => commit.tree_id()?.detach(),
            TreeIsh::Tree(id) => id,
        })
    }
}

/// `parse_branchname_arg()`'s tail: classify an id the way `git checkout`,
/// `git switch` and `git restore` all classify one.
///
/// ```c
/// new_branch_info->commit = lookup_commit_reference_gently(the_repository, rev, 1);
/// if (!new_branch_info->commit) {
///         *source_tree = parse_tree_indirect(rev);
///         if (!*source_tree)
///                 die(_("unable to read tree (%s)"), oid_to_hex(rev));
/// }
/// ```
///
/// This is where a *missing* object is finally noticed. `get_oid_basic()` hands
/// back a full-length hex name without ever asking the odb whether the object
/// exists, so every command in this family resolves an absent id successfully
/// and then dies here — which is why `unable to read tree` is what stock prints
/// for `git checkout <sha-that-is-not-in-this-repo>`, and why an id naming a
/// blob prints exactly the same thing.
///
/// The message renders `oid_to_hex(rev)`, the *decoded* id rather than the
/// spelling, so an uppercase name is echoed back lowercase.
pub(super) fn classify_tree_ish(repo: &gix::Repository, id: ObjectId) -> Result<TreeIsh<'_>> {
    let Ok(object) = repo.find_object(id) else {
        crate::git_fatal!("unable to read tree ({id})");
    };
    if let Ok(commit) = object.clone().peel_to_commit() {
        return Ok(TreeIsh::Commit(commit));
    }
    match object.peel_to_tree() {
        Ok(tree) => Ok(TreeIsh::Tree(tree.id)),
        Err(_) => crate::git_fatal!("unable to read tree ({id})"),
    }
}

/// git's "nothing to do" ref case: `new_branch_info->name` is "HEAD" and there is
/// no branch path to move to, so `update_refs_for_switch()` touches no ref and
/// prints no switch line (only the tracking summary of the current branch). Reached by
/// `git checkout` with no arguments and by `git checkout HEAD`.
///
/// Only `merge_working_tree()` has an effect: forced, it resets the worktree and
/// index to `HEAD`'s tree; unforced, the 2-way merge against an identical tree moves
/// nothing outside a sparse checkout or an unborn index, and all that remains is the
/// local-changes listing.
fn checkout_head_in_place(
    repo: &gix::Repository,
    quiet: bool,
    force: bool,
    merge: Option<MergeOpt<'_>>,
) -> Result<ExitCode> {
    // `merge_working_tree()` refreshes the index before it lists anything, so a file that was
    // only touched, copied or restored without its stat data is not reported as `M`; it also
    // refuses an unmerged index. A forced checkout skips it, as in every other switch.
    if !force {
        if let Some(code) = refuse_unmerged_index(repo)? {
            return Ok(code);
        }
    }
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());
    // `switch_branches()` runs even when the branch does not change, so the
    // post-checkout hook fires here too — with the same id on both sides.
    let head = head_commit_id(repo);
    if force {
        let tree = repo
            .head_tree_id()
            .map_err(|_| anyhow!("You are on a branch yet to be born"))?
            .detach();
        reset_worktree_to_tree(repo, tree)?;
    } else {
        // The two-way merge onto `HEAD`'s own tree has nothing to move unless the index is
        // unborn, when `initial_checkout` sends every path to `merged_entry()`
        // (builtin/checkout.c:829, unpack-trees.c:2977-2987), or a sparse checkout's loops
        // re-judge the kept entries (see [`same_tree_unpacks`]), quiet under `-m`
        // (builtin/checkout.c:831).
        if let (Ok(tree), true) = (repo.head_tree_id(), same_tree_unpacks(repo)?) {
            let tree = tree.detach();
            if let Moved::Refused(code) = move_worktree(repo, tree, tree, merge)? {
                return Ok(code);
            }
        }
        show_local_changes("HEAD", quiet)?;
    }
    // `update_refs_for_switch()`'s "Nothing to do" arm still ends in
    // `remove_branch_state(the_repository, !opts->quiet)` (builtin/checkout.c:1044).
    super::reset::remove_branch_state(repo, !quiet)?;
    // ...and then `report_tracking()`, which the `|| !strcmp(new_branch_info->name, "HEAD")`
    // arm of the closing condition admits: `branch_get("HEAD")` is the current branch, so a
    // branch with an upstream gets its ahead/behind summary even though no ref moved.
    if !quiet {
        print_tracking_status(repo)?;
    }
    Ok(run_post_checkout(repo, head, head_commit_id(repo), true))
}

/// Switch `HEAD` to an existing local branch `spec`, updating the worktree when
/// the target tree differs from the current one.
///
/// `force` is git's `opts->discard_changes`: it replaces the clean-worktree
/// requirement with `reset_tree()`, which is also why an already-current branch
/// still does work — `merge_working_tree()` runs before
/// `update_refs_for_switch()` decides there is no ref to move.
/// Shared with `rebase <upstream> <branch>`, which checks the branch out before
/// replaying onto it — quietly, since git's rebase prints no switch message.
pub(crate) fn switch_to_branch(
    repo: &gix::Repository,
    spec: &str,
    quiet: bool,
    force: bool,
    // The reflog line to write instead of `checkout: moving from <a> to <b>`. git's
    // rebase passes `<reflog action>: checkout <branch>` here, which is what its
    // `options.switch_to` checkout records.
    reflog_message: Option<&str>,
) -> Result<ExitCode> {
    // Rebase's switch is `checkout_up_to_date()` → `reset_head()`
    // (builtin/rebase.c:855-865), which never reaches `update_refs_for_switch()`
    // and so leaves any in-progress state alone.
    switch_to_branch_opts(repo, spec, quiet, force, reflog_message, None, false)
}

/// [`switch_to_branch`] with `opts->merge` made explicit — the spelling
/// `git checkout -m <branch>` reaches, and the only one that can stash.
/// `post_checkout_hook()` (builtin/checkout.c:112):
///
/// ```c
/// static int post_checkout_hook(struct commit *old_commit, struct commit *new_commit,
///                               int changed)
/// {
///         return run_hooks_l(the_repository, "post-checkout",
///                            oid_to_hex(old_commit ? &old_commit->object.oid : null_oid(the_hash_algo)),
///                            oid_to_hex(new_commit ? &new_commit->object.oid : null_oid(the_hash_algo)),
///                            changed ? "1" : "0", NULL);
/// }
/// ```
///
/// `changed` is `1` for every `switch_branches()` move — a branch switch, a
/// detach, `-b`, `--orphan`, and the no-op `git checkout` with no operand — and
/// `0` for `checkout_paths()`, where the two ids are the same unchanged `HEAD`.
/// Measured against git 2.50.1 on all of those spellings; `git switch --orphan`
/// is the one exception, since `switch_unborn_to_new_branch()` returns before
/// the hook.
///
/// The hook cannot veto the checkout — nothing is undone — but its exit status
/// is folded into the command's (`errs |= post_checkout_hook(...)`,
/// builtin/checkout.c:472 and :1218), which is what this returns.
pub(crate) fn run_post_checkout(
    repo: &gix::Repository,
    old: Option<ObjectId>,
    new: Option<ObjectId>,
    changed: bool,
) -> ExitCode {
    let null = ObjectId::null(repo.object_hash());
    let old = old.unwrap_or(null).to_string();
    let new = new.unwrap_or(null).to_string();
    let ok = crate::hooks::run(
        repo,
        "post-checkout",
        &[&old, &new, if changed { "1" } else { "0" }],
        None,
    )
    .unwrap_or(true);
    let writeout_error = changed && WRITEOUT_ERROR.load(std::sync::atomic::Ordering::Relaxed);
    if ok && !writeout_error {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// `die_if_checked_out()`'s refusal, rendered: `Some` when the switch must not
/// happen because another worktree holds `branch`.
///
/// `--ignore-other-worktrees` is git's escape hatch and turns the check off
/// wholesale; `--detach` never reaches it, because a detached `HEAD` takes no
/// branch away from anybody.
pub(crate) fn refuse_branch_in_other_worktree(
    repo: &gix::Repository,
    branch: &str,
    ignore_other_worktrees: bool,
) -> Option<ExitCode> {
    if ignore_other_worktrees {
        return None;
    }
    let other = super::worktree::used_by_other_worktree(repo, branch)?;
    eprintln!(
        "fatal: '{branch}' is already used by worktree at '{}'",
        super::worktree::path_to_string(&other)
    );
    Some(ExitCode::from(128))
}

/// `parse_branchname_arg()`'s `-` rewrite (builtin/checkout.c:1320-1321)
/// followed by `setup_branch_path()`'s
/// `strbuf_branchname(&buf, branch->name, INTERPRET_BRANCH_LOCAL)`
/// (builtin/checkout.c:705).
///
/// Returns the branch `-` / `@{-N}` names, with anything that trailed the
/// `@{-N}` kept (`@{-1}~2` → `<branch>~2`, which is `strbuf_branchname()`'s
/// `strbuf_add(sb, name + used, len - used)`). `None` when the operand is not
/// the shorthand at all, or when HEAD's reflog does not hold that many branch
/// switches — `interpret_nth_prior_checkout()` returns -1 there and git leaves
/// the operand alone.
pub(super) fn expand_prev_branch(repo: &gix::Repository, arg: &str) -> Option<String> {
    let dashed = if arg == "-" { "@{-1}" } else { arg };
    let (nth, used) = super::check_ref_format::parse_nth_prior(dashed.as_bytes())?;
    let mut branch = super::check_ref_format::nth_branch_switch(repo, nth)?;
    branch.extend_from_slice(&dashed.as_bytes()[used..]);
    String::from_utf8(branch).ok()
}

/// The commit `HEAD` names, or `None` on an unborn branch — git's
/// `old_branch_info.commit` / `new_branch_info->commit`.
pub(crate) fn head_commit_id(repo: &gix::Repository) -> Option<ObjectId> {
    repo.head_id().ok().map(|id| id.detach())
}

/// The `refs/heads/<name>` override of `setup_new_branch_info_and_source_tree()`
/// (builtin/checkout.c:800-813):
///
/// ```c
/// new_branch_info->name = arg;
/// setup_branch_path(new_branch_info);
///
/// if (!check_refname_format(new_branch_info->path, 0) &&
///     !refs_read_ref(get_main_ref_store(the_repository), new_branch_info->path, &branch_rev))
///         oidcpy(rev, &branch_rev);
/// else
///         new_branch_info->path = NULL; /* not an existing branch */
/// ```
///
/// `rev` at that point already holds `get_oid_mb(arg)`'s answer, which follows
/// `rev-parse`'s six rules and so prefers `refs/tags/<name>` over
/// `refs/heads/<name>`. This assignment overrides it: `checkout`, `switch` and
/// `restore --source` all take the *branch* for a name that is both. `None` when
/// the repository has no such branch, which is also every spec that is not a
/// plain name (`HEAD~1`, `v1^{tree}`, a raw id): `refs/heads/<that>` cannot exist.
///
/// A branch may itself be a symbolic ref — `git symbolic-ref refs/heads/a-branch
/// refs/remotes/origin/HEAD` is legal, and t2018-checkout-branch.sh builds one —
/// so the target is followed rather than read straight off the reference.
/// `resolve_ref_unsafe()` (refs.c) chases up to `SYMREF_MAXDEPTH` links and
/// hands back the object at the end; taking the reference's own target instead
/// panicked on the symbolic one ("BUG: tries to obtain object id from symbolic
/// target"). Tags are still not peeled: `get_oid_mb()`'s answer is an object id,
/// not a commit.
/// `setup_new_branch_info_and_source_tree()` (builtin/checkout.c:1299-1320) for an
/// operand `parse_branchname_arg()` has already resolved to `rev` through
/// `repo_get_oid_mb()` (builtin/checkout.c:1476) — shared by the plain switch, the
/// detach, `checkout -b <new> <start>` and `switch -c <new> <start>`.
///
/// Two things happen to it there. `setup_branch_path()` resolves the operand a
/// *second* time whenever it is not itself a ref name
///
/// ```c
/// if (!repo_dwim_ref(the_repository, branch->name, strlen(branch->name),
///                    &branch->oid, &branch->refname, 0))
///         repo_get_oid_committish(the_repository, branch->name, &branch->oid);
/// ```
///
/// (builtin/checkout.c:804-806), so `<ref>@{<n>}` or `amb^0` warns twice about an
/// ambiguous `<ref>` — while an ambiguous plain name resolves at `repo_dwim_ref()`
/// and warns only once. And an existing `refs/heads/<arg>` then replaces `rev`
///
/// ```c
/// if (!check_refname_format(new_branch_info->path, 0) &&
///     !refs_read_ref(get_main_ref_store(the_repository), new_branch_info->path, &branch_rev))
///         oidcpy(rev, &branch_rev);
/// ```
///
/// (builtin/checkout.c:1313-1315), so a name that is both a tag and a branch
/// moves the worktree to the *branch*, whatever `get_oid_basic()`'s ref order
/// picked.
pub(crate) fn setup_new_branch_info_rev(repo: &gix::Repository, spec: &str, rev: ObjectId) -> ObjectId {
    if super::rev_parse::dwim_ref_matches(repo, spec).is_empty() {
        crate::objname::resolve_committish(repo, spec);
    }
    branch_ref_id(repo, spec).unwrap_or(rev)
}

pub(crate) fn branch_ref_id(repo: &gix::Repository, spec: &str) -> Option<ObjectId> {
    repo.try_find_reference(format!("refs/heads/{spec}").as_str())
        .ok()
        .flatten()
        .and_then(|mut r| r.follow_to_object().ok())
        .map(|id| id.detach())
}

pub(crate) fn switch_to_branch_opts(
    repo: &gix::Repository,
    spec: &str,
    quiet: bool,
    force: bool,
    reflog_message: Option<&str>,
    merge: Option<MergeOpt<'_>>,
    // Whether this is `switch_branches()`'s `update_refs_for_switch()`, which
    // ends in `remove_branch_state(the_repository, !opts->quiet)`
    // (builtin/checkout.c:1044).
    update_refs_for_switch: bool,
) -> Result<ExitCode> {
    // `merge_working_tree()` runs for every switch, the no-op one included, and its first act is
    // to refuse an unmerged index.
    if !force {
        if let Some(code) = refuse_unmerged_index(repo)? {
            return Ok(code);
        }
    }
    // `old_branch_info.commit`, read before the move so the post-checkout hook
    // below can name where the checkout came from.
    let old_head = head_commit_id(repo);

    // Already on it → the branch `HEAD` points at does not change, but git still
    // goes through `refs_update_symref("HEAD", ...)`, so the move is reflogged
    // ("checkout: moving from main to main") before "Already on 'x'" is printed.
    if let Some(cur) = repo.head_name()? {
        if cur.shorten() == spec {
            let _lock = crate::lock::RepoLock::acquire(repo.git_dir());
            let head_id = repo.head_id().ok().map(|id| id.detach());
            if force {
                let tree = head_tree_or_empty(repo)?;
                reset_worktree_to_tree(repo, tree)?;
            } else {
                // `switch_branch_doing_nothing_is_ok`: the switch is a no-op, but
                // `merge_working_tree()` still runs, so the local changes are
                // still listed — before `Already on '<branch>'`. Its `unpack_trees()`
                // between `HEAD`'s tree and itself rejects no path (unpack-trees.c:2939-2947),
                // but still runs the sparse loops (see [`same_tree_unpacks`]), quiet under
                // `-m` (builtin/checkout.c:831).
                if let (Ok(tree), true) = (repo.head_tree_id(), same_tree_unpacks(repo)?) {
                    let tree = tree.detach();
                    if let Moved::Refused(code) = move_worktree(repo, tree, tree, merge)? {
                        return Ok(code);
                    }
                }
                show_local_changes(spec, quiet)?;
            }
            let branch_full: FullName = format!("refs/heads/{spec}")
                .try_into()
                .map_err(|e| anyhow!("invalid branch name '{spec}': {e}"))?;
            set_head_symbolic(
                repo,
                branch_full,
                reflog_message.unwrap_or(&moving_message(spec, spec)),
                head_id,
                head_id,
            )?;
            if !quiet {
                eprintln!("Already on '{spec}'");
            }
            if update_refs_for_switch {
                super::reset::remove_branch_state(repo, !quiet)?;
            }
            if !quiet {
                // `report_tracking()` runs after the message on BOTH arms of
                // `update_refs_for_switch()` (builtin/checkout.c) — the
                // already-on arm is not an early return in git, it just skips
                // the ref update. Returning before it meant
                // `git checkout <current-branch>` lost the
                // `Your branch is up to date with '<upstream>'.` line that both
                // git 2.50.1 and 2.55.0 print, while a real switch kept it.
                print_tracking_status(repo)?;
            }
            return Ok(run_post_checkout(repo, old_head, head_commit_id(repo), true));
        }
    }

    // `setup_branch_path()` names `refs/heads/<spec>` and
    // `setup_new_branch_info_and_source_tree()` lets it *replace* whatever the
    // revision parser answered, so a name that is both a branch and a tag checks
    // out the branch even though `git rev-parse` answers with the tag.
    let commit = match branch_ref_id(repo, spec) {
        Some(id) => id.attach(repo).object()?.peel_to_commit()?,
        None => repo.rev_parse_single(spec)?.object()?.peel_to_commit()?,
    };
    let target_tree = commit.tree_id()?.detach();

    let head = repo.head()?;
    let old_detached = head.is_detached();
    // `orphaned_commit_warning()` is gated on `old_branch_info.commit`
    // (checkout.c:1252), so a `HEAD` that peels to no commit reports nothing —
    // and, in particular, is never handed to `describe()`, which would fail on it.
    let old_commit = peeled_head_commit(repo, &head);
    let old_id = head.id().map(|i| i.detach());
    let old_label = head_label(repo, &head);
    let cur_tree = head_tree_or_empty(repo)?;

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    let mut autostashed = false;
    let mut autostash_conflicted = false;
    if force {
        reset_worktree_to_tree(repo, target_tree)?;
    } else if target_tree != cur_tree || same_tree_unpacks(repo)? {
        match move_worktree(repo, cur_tree, target_tree, merge)? {
            Moved::Refused(code) => return Ok(code),
            Moved::Autostashed { conflicted } => (autostashed, autostash_conflicted) = (true, conflicted),
            Moved::Clean => {}
        }
    }
    // The tail of `merge_working_tree()`: `!opts->discard_changes && !opts->quiet`.
    // An autostashed switch skips it — its listing is the headed one below.
    if !force && !autostashed {
        show_local_changes(&commit.id.to_string(), quiet)?;
    }

    let branch_full: FullName = format!("refs/heads/{spec}")
        .try_into()
        .map_err(|e| anyhow!("invalid branch name '{spec}': {e}"))?;
    set_head_symbolic(
        repo,
        branch_full,
        reflog_message.unwrap_or(&moving_message(&old_label, spec)),
        old_id,
        Some(commit.id),
    )?;

    if autostashed && !quiet {
        println!("The following paths have local changes:");
        show_local_changes(&commit.id.to_string(), quiet)?;
    }

    if !quiet {
        // git only reports the abandoned detached position when it actually
        // moves (checkout.c: `!old->path && old->commit != new->commit`).
        if old_detached {
            if let Some(id) = old_commit.filter(|id| *id != commit.id) {
                let (abbrev, summary) = describe(repo, id)?;
                eprintln!("Previous HEAD position was {abbrev} {summary}");
            }
        }
        autostash_conflict_gap(autostash_conflicted, quiet);
        eprintln!("Switched to branch '{spec}'");
    }
    if update_refs_for_switch {
        super::reset::remove_branch_state(repo, !quiet)?;
    }
    if !quiet {
        // `report_tracking()`: the ahead/behind summary for a branch with an upstream,
        // the same block `status` prints under its header.
        print_tracking_status(repo)?;
    }
    Ok(run_post_checkout(repo, old_head, Some(commit.id), true))
}


/// Detach `HEAD` at `commit`, updating the worktree when the target tree differs.
/// `force_detach` is true for an explicit `--detach`, which suppresses the
/// `advice.detachedHead` block just as git's `opts->force_detach` does.
fn detached_checkout(
    repo: &gix::Repository,
    spec: &str,
    commit: gix::Commit<'_>,
    quiet: bool,
    force_detach: bool,
    force: bool,
    merge: Option<MergeOpt<'_>>,
) -> Result<ExitCode> {
    let target_id = commit.id;
    let target_tree = commit.tree_id()?.detach();

    let head = repo.head()?;
    let old_detached = head.is_detached();
    // `orphaned_commit_warning()` is gated on `old_branch_info.commit`
    // (checkout.c:1252), so a `HEAD` that peels to no commit reports nothing —
    // and, in particular, is never handed to `describe()`, which would fail on it.
    let old_commit = peeled_head_commit(repo, &head);
    let old_id = head.id().map(|i| i.detach());
    let old_label = head_label(repo, &head);
    let cur_tree = head_tree_or_empty(repo)?;

    // `merge_working_tree()`'s first gate (builtin/checkout.c:883-889): detaching is a
    // switch like every other, so an unmerged index is refused there — ahead of the
    // two-way unpack, which would otherwise report the same paths as local changes
    // that would be overwritten. Not conditional on the trees differing: `git checkout
    // --detach` with no operand detaches onto `HEAD`'s own commit and still has to
    // refuse. `--discard-changes`/`-f` takes `reset_tree()` instead
    // (builtin/checkout.c:871-876) and never reaches it.
    if !force {
        if let Some(code) = refuse_unmerged_index(repo)? {
            return Ok(code);
        }
    }

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    let mut autostashed = false;
    let mut autostash_conflicted = false;
    if force {
        reset_worktree_to_tree(repo, target_tree)?;
    } else {
        if target_tree != cur_tree || same_tree_unpacks(repo)? {
            match move_worktree(repo, cur_tree, target_tree, merge)? {
                Moved::Refused(code) => return Ok(code),
                Moved::Autostashed { conflicted } => (autostashed, autostash_conflicted) = (true, conflicted),
                Moved::Clean => {}
            }
        }
        if !autostashed {
            show_local_changes(&target_id.to_string(), quiet)?;
        }
    }

    set_head_detached(
        repo,
        target_id,
        &moving_message(&old_label, spec),
        old_id,
    )?;

    if autostashed && !quiet {
        println!("The following paths have local changes:");
        show_local_changes(&target_id.to_string(), quiet)?;
    }

    if !quiet {
        // `orphaned_commit_warning()` precedes the gap; the advice and `HEAD is
        // now at` are `update_refs_for_switch()`'s and follow it.
        if old_detached {
            if let (Some(old), true) = (old_commit, old_commit != Some(target_id)) {
                let (abbrev, summary) = describe(repo, old)?;
                eprintln!("Previous HEAD position was {abbrev} {summary}");
            }
        }
        autostash_conflict_gap(autostash_conflicted, quiet);
        // Through the advice machinery rather than the config key alone, so `--no-advice`
        // (`GIT_ADVICE=0`) silences this block the way it silences every other hint.
        if !old_detached && !force_detach && crate::advice::Advice::DetachedHead.enabled_in(repo) {
            // Leaving an attached HEAD without an explicit --detach: git warns.
            print_detached_head_advice(spec);
        }
        let (abbrev, summary) = describe(repo, target_id)?;
        eprintln!("HEAD is now at {abbrev} {summary}");
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    Ok(run_post_checkout(repo, old_commit, Some(target_id), true))
}

/// The `advice.detachedHead` block git prints when a bare `git checkout <commit>`
/// moves off a branch, verbatim (git 2.55.0, `builtin/checkout.c`).
pub(super) fn print_detached_head_advice(spec: &str) {
    eprintln!("Note: switching to '{spec}'.\n");
    eprintln!(
        "You are in 'detached HEAD' state. You can look around, make experimental\n\
         changes and commit them, and you can discard any commits you make in this\n\
         state without impacting any branches by switching back to a branch.\n\
         \n\
         If you want to create a new branch to retain commits you create, you may\n\
         do so (now or later) by using -c with the switch command. Example:\n\
         \n\
         \x20 git switch -c <new-branch-name>\n\
         \n\
         Or undo this operation with:\n\
         \n\
         \x20 git switch -\n\
         \n\
         Turn off this advice by setting config variable advice.detachedHead to false\n"
    );
}

/// Create (`-b`) or create-or-reset (`-B`) `refs/heads/<name>` at `start`, then
/// switch `HEAD` to it, updating the worktree when the tree changes.
fn create_and_switch(
    repo: &gix::Repository,
    name: &str,
    reset: bool,
    start: &str,
    start_reflog: Option<&str>,
    quiet: bool,
    // `opts->track`, already resolved against `branch.autoSetupMerge`.
    track: super::branch::Track,
    merge_worktree: bool,
    force: bool,
    merge: Option<MergeOpt<'_>>,
    // `-l`, `opts->new_branch_log`: `create_branch()` creates the reflog
    // whatever `core.logAllRefUpdates` says (`REF_FORCE_CREATE_REFLOG`).
    new_branch_log: bool,
) -> Result<ExitCode> {
    // `old_branch_info.commit` for the post-checkout hook at the tail.
    let old_head = head_commit_id(repo);
    let full = format!("refs/heads/{name}");
    if !super::branch::valid_branch_name(name) {
        // `validate_branchname()` pairs the die with the refSyntax advice:
        //
        //     int code = die_message(_("'%s' is not a valid branch name"), name);
        //     advise_if_enabled(ADVICE_REF_SYNTAX, _("See 'git help check-ref-format'"));
        //     exit(code);
        eprintln!("fatal: '{name}' is not a valid branch name");
        crate::advice::Advice::RefSyntax.advise_in(repo, "See 'git help check-ref-format'");
        return Ok(ExitCode::from(128));
    }

    // `parse_branchname_arg()` classifies the start-point before `create_branch()`
    // gets it: an id this repository does not have — which a full-length hex name
    // resolves to without the odb ever being asked — is `unable to read tree`, and
    // a tree is the family's non-commit refusal. Only a name that resolves to
    // nothing at all reaches `create_branch()`'s own wording.
    // `repo_get_oid_mb(r, start_name, &oid)` (`dwim_branch_start()`,
    // branch.c:545): a start-point spelled `<a>...<b>` is their merge base.
    let Some(start_oid) = super::branch::get_oid_mb(repo, start) else {
        crate::git_fatal!(
            "'{start}' is not a commit and a branch '{name}' cannot be created from it"
        );
    };
    let start_oid = setup_new_branch_info_rev(repo, start, start_oid);
    let commit = match classify_tree_ish(repo, start_oid)? {
        TreeIsh::Commit(commit) => commit,
        TreeIsh::Tree(_) => crate::git_fatal!("Cannot switch branch to a non-commit '{start}'"),
    };

    let start_id = commit.id;
    let target_tree = commit.tree_id()?.detach();

    let head = repo.head()?;
    let old_detached = head.is_detached();
    // `orphaned_commit_warning()` is gated on `old_branch_info.commit`
    // (checkout.c:1252), so a `HEAD` that peels to no commit reports nothing —
    // and, in particular, is never handed to `describe()`, which would fail on it.
    let old_commit = peeled_head_commit(repo, &head);
    let old_id = head.id().map(|i| i.detach());
    let old_label = head_label(repo, &head);
    // Whether HEAD is already attached to the branch we're (re)creating.
    let already_on = head
        .referent_name()
        .map(|n| n.shorten() == name)
        .unwrap_or(false);
    let cur_tree = head_tree_or_empty(repo)?;

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    let existed = repo.try_find_reference(full.as_str())?.is_some();
    if existed && !reset {
        crate::git_fatal!("a branch named '{name}' already exists");
    }

    // `merge_working_tree()`'s first gate (builtin/checkout.c:883-889), reached only
    // when `switch_branches()` actually calls it: `git checkout -b <branch>` spelled
    // with exactly those three argv words sets `only_merge_on_switching_branches`
    // (builtin/checkout.c:2123-2130), which clears `do_merge` (:1202-1203) and skips
    // the whole function — so that one spelling creates the branch over an unmerged
    // index, while `-B`, a start-point operand, or any other flag in the line does
    // not. That flag is this function's `merge_worktree`.
    if merge_worktree && !force {
        if let Some(code) = refuse_unmerged_index(repo)? {
            return Ok(code);
        }
    }

    let mut autostashed = false;
    let mut autostash_conflicted = false;
    if force {
        // `-f` is `opts->discard_changes`, and `merge_working_tree()` answers it with
        // `reset_tree(new_tree, opts, 1, writeout_error, new_branch_info)` whatever the
        // two trees are (builtin/checkout.c:871-876) — a same-tree `checkout -f -B`
        // still rewrites the index through `unpack_trees()`, cache-tree included.
        reset_worktree_to_tree(repo, target_tree)?;
    } else if merge_worktree && (target_tree != cur_tree || same_tree_unpacks(repo)?) {
        // `do_merge = 0` (builtin/checkout.c:1206-1207) skips `merge_working_tree()` whole,
        // so a bare `git checkout -b <branch>` over a missing index file writes none.
        match move_worktree(repo, cur_tree, target_tree, merge)? {
            Moved::Refused(code) => return Ok(code),
            Moved::Autostashed { conflicted } => (autostashed, autostash_conflicted) = (true, conflicted),
            Moved::Clean => {}
        }
    }
    // `merge_working_tree()` ends here, and its last act is the listing of the
    // local changes carried onto the new branch — before `update_refs_for_switch()`
    // announces the switch. `only_merge_on_switching_branches` skips the whole
    // function, listing included, and `-f` skips the listing
    // (`if (!opts->discard_changes && !opts->quiet …)`, builtin/checkout.c:930).
    if merge_worktree && !force && !autostashed {
        show_local_changes(&start_id.to_string(), quiet)?;
    }

    // `orphaned_commit_warning()` runs between `merge_working_tree()` and
    // `update_refs_for_switch()` (builtin/checkout.c:1251-1252), so it is out
    // before `create_branch()` can die.
    if !quiet && old_detached {
        if let Some(id) = old_commit.filter(|id| *id != start_id) {
            let (abbrev, summary) = describe(repo, id)?;
            eprintln!("Previous HEAD position was {abbrev} {summary}");
        }
    }
    autostash_conflict_gap(autostash_conflicted, quiet);

    // `update_refs_for_switch()` → `create_branch(…, new_branch_info->name, …,
    // opts->track, 0)` (builtin/checkout.c:979-986), whose `dwim_branch_start()`
    // (branch.c:539-594) resolves the start-point a *second* time — the second
    // ambiguity warning, `ambiguous object name`, and under `--track` the
    // `starting point '<x>' is not a branch` refusal all land here, after the
    // worktree has moved and before the branch exists. `new_branch_info->name`
    // is the operand as `parse_branchname_arg()` left it, which for the `--guess`
    // path is the full `refs/remotes/<remote>/<name>` (builtin/checkout.c:1505).
    let start_name = start_reflog.unwrap_or(start);
    let (branch_point, real_ref) = match super::branch::dwim_branch_start(repo, start_name, track)? {
        super::branch::Start::Resolved(id, real_ref) => (id, real_ref),
        super::branch::Start::Stop(code) => return Ok(code),
    };

    let branch_full: FullName = full
        .as_str()
        .try_into()
        .map_err(|e| anyhow!("invalid branch name '{name}': {e}"))?;
    // Create fresh, or force-move an existing branch for -B.
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: new_branch_log,
                // `create_branch()` (branch.c:615-631): the validation that finds the branch
                // already there sets `forcing`, and a forced creation logs `Reset to`.
                //
                // The start-point is logged as `create_branch()` received it, and the DWIM
                // path does not hand it the `<remote>/<name>` the user typed:
                // `unique_tracking_name()` (checkout.c:50-74) answers with the *full*
                // `refs/remotes/<remote>/<name>` and `parse_branchname_arg()` assigns it over
                // the argument (`arg = remote;`, builtin/checkout.c:1505), so the log reads
                // `Created from refs/remotes/origin/x`. Only the display in
                // `install_branch_config()` shortens it again.
                message: match existed {
                    true => format!("branch: Reset to {start_name}"),
                    false => format!("branch: Created from {start_name}"),
                }
                .into(),
            },
            expected: if existed {
                PreviousValue::Any
            } else {
                PreviousValue::MustNotExist
            },
            new: Target::Object(branch_point),
        },
        name: branch_full.clone(),
        deref: false,
    })?;

    // `if (real_ref && track) setup_tracking(ref.buf + 11, real_ref, track, quiet);`
    // (branch.c:645-646): the upstream is recorded, and `install_branch_config()`
    // announces it, before `HEAD` moves; a refusal inside it exits with the branch
    // created and `HEAD` where it was.
    if let Some(real_ref) = real_ref.filter(|_| track != super::branch::Track::Never) {
        if let Some(code) = super::branch::setup_tracking(repo, name, real_ref.as_bstr(), track, quiet)? {
            return Ok(code);
        }
    }
    set_head_symbolic(
        repo,
        branch_full,
        &moving_message(&old_label, name),
        // `update_refs_for_switch()` logs `HEAD` *after* `create_branch()` has moved the ref, and
        // the entry's old value is whatever `HEAD` resolves to then. Resetting the branch `HEAD`
        // is already on (`-B <current>`) therefore records `<new> <new>`, not the tip the branch
        // just left — the branch's own log is where that move is written.
        match already_on {
            true => Some(start_id),
            false => old_id,
        },
        Some(start_id),
    )?;

    if !quiet {
        // Reset-in-place (-B on the current branch) prints only "Reset branch".
        if existed && already_on {
            eprintln!("Reset branch '{name}'");
        } else if existed {
            eprintln!("Switched to and reset branch '{name}'");
        } else {
            eprintln!("Switched to a new branch '{name}'");
        }
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    if !quiet {
        // `report_tracking()` follows for a branch that already existed; a brand-new
        // one has nothing to report beyond the upstream just configured.
        if existed {
            print_tracking_status(repo)?;
        }
    }
    if autostashed && !quiet {
        println!("The following paths have local changes:");
        show_local_changes(&start_id.to_string(), quiet)?;
    }
    Ok(run_post_checkout(repo, old_head, head_commit_id(repo), true))
}

/// `switch_unborn_to_new_branch()` (builtin/checkout.c:1551-1573, v2.55.0): the
/// whole of a branch creation that starts from nothing.
///
/// ```c
/// strbuf_addf(&branch_ref, "refs/heads/%s", opts->new_branch);
/// status = refs_update_symref(get_main_ref_store(the_repository),
///                             "HEAD", branch_ref.buf, "checkout -b");
/// if (!opts->quiet)
///         fprintf(stderr, _("Switched to a new branch '%s'\n"), opts->new_branch);
/// ```
///
/// `checkout_branch()` routes here whenever the new branch has no start-point
/// commit and `HEAD` is a symref holding the null oid (builtin/checkout.c:1740-1746).
/// `opts->new_branch` at that point is the slot `-b`, `-B` and `--orphan` were all
/// folded into (:1960-1961), so every spelling lands on this same transition:
/// no ref is written (the branch stays unborn), no tree is touched, and no
/// reflog line appears because `HEAD` still has no value to log a move from.
fn switch_unborn_to_new_branch(
    repo: &gix::Repository,
    name: &str,
    quiet: bool,
) -> Result<ExitCode> {
    let full: gix::refs::FullName = format!("refs/heads/{name}").try_into()?;
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: format!("checkout: moving to {name}").into(),
            },
            expected: PreviousValue::Any,
            new: Target::Symbolic(full),
        },
        name: "HEAD".try_into()?,
        deref: false,
    })?;
    if !quiet {
        eprintln!("Switched to a new branch '{name}'");
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    let head = head_commit_id(repo);
    Ok(run_post_checkout(repo, head, head, true))
}

/// `parse_branchname_arg()` and the tail of `cmd_checkout()` for the forms that create a branch.
/// `opts->new_branch` has absorbed `--orphan` by then (builtin/checkout.c:1957-1962), so `-b`, `-B`
/// and `--orphan` meet the same refusals when a pathspec comes along.
///
/// A bare `--` introduces no pathspec at all: `git checkout -B main origin/main --` is a plain
/// branch creation, which is how the JetBrains client spells it. Only a path *after* the separator
/// (or before it, without one) is a path restore. `parse_branchname_arg()` takes the leading operand
/// as the start-point only when it resolves, by `get_oid_mb()`'s rules (an operand holding `...` is
/// a start-point too: the merge base); whatever is left is `opts->pathspec`.
///
/// ```c
/// if (has_dash_dash)          /* case (3) */
///         die(_("invalid reference: %s"), arg);
/// ```
///
/// (builtin/checkout.c:1512-1513) — with `--` after it, the operand can only have been a revision.
///
/// ```c
/// /* Try to give more helpful suggestion. new_branch && argc > 1 will be caught later. */
/// if (opts->new_branch && argc == 1 && !new_branch_info.commit)
///         die(_("'%s' is not a commit and a branch '%s' cannot be created from it"),
///             argv[0], opts->new_branch);
/// ```
///
/// (builtin/checkout.c:2024-2027, then `checkout_paths()`'s `die(_("Cannot update paths and switch to
/// branch '%s' at the same time."), opts->new_branch)` at :551.) The friendlier wording needs *both*
/// conditions: exactly one operand left, and no start-point resolved for it to have been. `git
/// checkout -b o master -- f.txt` has a start-point, so it gets the blunt one.
fn refuse_paths_beside_new_branch(
    repo: &gix::Repository,
    name: &str,
    pre: &[&str],
    post: &[&str],
    has_dashdash: bool,
) -> Result<()> {
    let start_resolved = pre
        .first()
        .map(|p| super::branch::get_oid_mb_quiet(repo, p).is_some())
        .unwrap_or(false);
    if has_dashdash && !start_resolved {
        if let Some(arg) = pre.first() {
            crate::git_fatal!("invalid reference: {arg}");
        }
    }
    let remaining: &[&str] = if has_dashdash {
        post
    } else if start_resolved {
        &pre[1..]
    } else {
        pre
    };
    if remaining.is_empty() {
        return Ok(());
    }
    if remaining.len() == 1 && !start_resolved {
        crate::git_fatal!(
            "'{}' is not a commit and a branch '{name}' cannot be created from it",
            remaining[0]
        );
    }
    crate::git_fatal!("Cannot update paths and switch to branch '{name}' at the same time.");
}

/// `git checkout --orphan <name> [<start>]`: point `HEAD` at an unborn branch
/// `<name>` whose worktree/index come from `<start>`'s tree. The ref is not
/// created (git materializes it only at the first commit); the files store
/// writes no reflog entry, and the reftable store logs `HEAD`'s move.
fn orphan_checkout(
    repo: &gix::Repository,
    name: &str,
    // `None` when the command line carried no start-point operand, which is what
    // lets an unborn `HEAD` reach `switch_unborn_to_new_branch()` below.
    start: Option<&str>,
    quiet: bool,
    // `opts->discard_changes`. `merge_working_tree()` routes a forced checkout
    // through `reset_tree()` instead of the two-way merge, so local changes are
    // thrown away rather than carried — and its closing listing is skipped.
    force: bool,
    // `-l`, `opts->new_branch_log`.
    new_branch_log: bool,
) -> Result<ExitCode> {
    // `old_branch_info.commit` for the post-checkout hook at the tail.
    let old_head = head_commit_id(repo);
    // `old_desc` for the reflog message `HEAD`'s move is logged with.
    let old_label = head_label(repo, &repo.head()?);
    // With no start-point operand there is nothing for git to resolve:
    // `parse_branchname_arg()` runs only `if (argc && opts->accept_ref)`
    // (builtin/checkout.c:1990-2000), so `new_branch_info.commit` stays NULL and
    // `checkout_branch()` hands an unborn `HEAD` to
    // `switch_unborn_to_new_branch()` (builtin/checkout.c:1740-1746). A fresh
    // `git init` can therefore run `git checkout --orphan <name>`; resolving the
    // implicit `HEAD` here instead reported it as not a commit.
    let unborn = start.is_none() && repo.head()?.is_unborn();
    // git resolves the start-point before anything else: a bad one aborts here.
    // Resolution is `get_oid_mb()`'s, so a full-length hex name is the id itself
    // and a missing object is `parse_branchname_arg()`'s `unable to read tree`
    // rather than this function's wording.
    let commit = if unborn {
        None
    } else {
        let start = start.unwrap_or("HEAD");
        match super::branch::get_oid_mb(repo, start) {
            Some(id) => match classify_tree_ish(repo, setup_new_branch_info_rev(repo, start, id))? {
                TreeIsh::Commit(commit) => Some(commit),
                TreeIsh::Tree(_) => {
                    crate::git_fatal!("Cannot switch branch to a non-commit '{start}'")
                }
            },
            None => {
                eprintln!(
                    "fatal: '{start}' is not a commit and a branch '{name}' cannot be created from it"
                );
                return Ok(ExitCode::from(128));
            }
        }
    };

    let full = format!("refs/heads/{name}");
    if !super::branch::valid_branch_name(name) {
        eprintln!("fatal: '{name}' is not a valid branch name");
        crate::advice::Advice::RefSyntax.advise_in(repo, "See 'git help check-ref-format'");
        return Ok(ExitCode::from(128));
    }

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    if repo.try_find_reference(full.as_str())?.is_some() {
        eprintln!("fatal: a branch named '{name}' already exists");
        return Ok(ExitCode::from(128));
    }

    // Nothing to check out: the branch is unborn on both sides, so git only
    // re-points `HEAD` (builtin/checkout.c:1740-1746 → :1551-1573). The name and
    // collision checks above are `validate_new_branchname()`'s, which
    // `checkout_main()` runs before `checkout_branch()` either way
    // (builtin/checkout.c:2066-2074).
    let Some(commit) = commit else {
        return switch_unborn_to_new_branch(repo, name, quiet);
    };

    let start_commit = commit.id;
    let target_tree = commit.tree_id()?.detach();
    let cur_tree = head_tree_or_empty(repo)?;
    // `merge_working_tree()`'s first gate (builtin/checkout.c:883-889) runs for
    // `--orphan` like every other switch, and *before* the two-way unpack — so an
    // unmerged index is refused here rather than being reported as local changes
    // that would be overwritten. It is not conditional on the trees differing:
    // `git checkout --orphan <name>` with no start point keeps `HEAD`'s tree and
    // still has to refuse. `--discard-changes`/`-f` takes `reset_tree()` instead
    // and never reaches it. The name, collision and start-point checks above are
    // `validate_new_branchname()`'s and `parse_branchname_arg()`'s, which
    // `checkout_main()` runs first, so they still win over this.
    if !force {
        if let Some(code) = refuse_unmerged_index(repo)? {
            return Ok(code);
        }
    }
    if force {
        reset_worktree_to_tree(repo, target_tree)?;
    } else if target_tree != cur_tree || same_tree_unpacks(repo)? {
        if let Some(code) = ensure_clean(repo, cur_tree, target_tree)? {
            return Ok(code);
        }
        update_worktree_to_tree(repo, cur_tree, target_tree, false)?;
    }

    // The tail of `merge_working_tree()`, which `--orphan` runs like every other
    // switch: `if (!opts->discard_changes && !opts->quiet && new_branch_info->commit)
    // show_local_changes(&new_branch_info->commit->object, &opts->diff_options);`
    // (builtin/checkout.c:930-931). `git checkout --orphan` keeps its start-point
    // commit — only `git switch --orphan`, whose `orphan_from_empty_tree` leaves
    // `new_branch_info->commit` NULL, prints nothing — and the call is outside
    // the two-way merge, so it runs even when the trees were identical and
    // nothing moved.
    if !force {
        show_local_changes(&start_commit.to_string(), quiet)?;
    }

    // `refs_update_symref(…, "HEAD", new_branch_info->path, msg.buf)`
    // (builtin/checkout.c:1020-1022): `HEAD` becomes a symref to the
    // not-yet-existing branch, which is not created. The files store writes
    // nothing else, so the file is written as it is; the reftable store logs
    // the move as its transaction decides.
    //
    // Before it, `-l` creates the new branch's reflog unless
    // `core.logAllRefUpdates` would create it anyway; the setting is read on its
    // own here, so with none configured the reflog is always created
    // (builtin/checkout.c:954-979). A failure skips the rest of
    // `update_refs_for_switch()`, `HEAD` included.
    if new_branch_log && !should_autocreate_reflog(repo, &full) {
        if let Err(err) = create_reflog(repo, &full) {
            eprintln!("Can not do reflog for '{name}': {err}");
            return Ok(run_post_checkout(repo, old_head, old_head, true));
        }
    }
    let msg = moving_message(&old_label, name);
    crate::refstore::state_ref_write(repo, "HEAD", &crate::refstore::StateRef::Symbolic(full.clone().into()), &msg)?;

    if !quiet {
        eprintln!("Switched to a new branch '{name}'");
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    // The new branch is unborn, so `new_branch_info->commit` is still the commit
    // the orphan was started from — git reports the same id on both sides.
    Ok(run_post_checkout(repo, old_head, old_head, true))
}

/// `should_autocreate_reflog(log_all_ref_updates, refname)` (refs.c:1064-1078)
/// with the setting `update_refs_for_switch()` reads: `core.logAllRefUpdates`
/// alone (`refs_parse_log_all_ref_updates_config()`, refs.c:1055-1062), unset
/// meaning no reflog is created automatically.
fn should_autocreate_reflog(repo: &gix::Repository, refname: &str) -> bool {
    let config = repo.config_snapshot();
    let Some(value) = config.string("core.logAllRefUpdates") else {
        return false;
    };
    if value.eq_ignore_ascii_case(b"always") {
        return true;
    }
    let normal = config.boolean("core.logAllRefUpdates").unwrap_or(false);
    normal
        && (refname.starts_with("refs/heads/")
            || refname.starts_with("refs/remotes/")
            || refname.starts_with("refs/notes/")
            || refname == "HEAD")
}

/// `refs_create_reflog()`: an empty reflog for `refname` — the files store's
/// empty log file (`files_create_reflog()`), the reftable store's existence
/// marker (`reftable_be_create_reflog()`). The error is git's `err` text.
fn create_reflog(repo: &gix::Repository, refname: &str) -> std::result::Result<(), String> {
    if crate::refstore::is_reftable(repo) {
        let name = FullName::try_from(refname).map_err(|e| e.to_string())?;
        return repo.reftable_create_reflog(name.as_ref()).map_err(|e| e.to_string());
    }
    let path = repo.common_dir().join("logs").join(refname);
    let open = || {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new().create(true).append(true).open(&path).map(drop)
    };
    open().map_err(|err| format!("unable to append to '{}': {err}", path.display()))
}

/// `git checkout --ours|--theirs <path>…`: write one side of a conflict into the
/// worktree. `stage` is 2 (ours) or 3 (theirs). A non-conflicted path falls back
/// to its stage-0 blob; a conflicted path missing the requested side errors with
/// git's `path 'X' does not have our/their version` and exits 1. The index is
/// left untouched (a conflicted path stays conflicted).
fn restore_conflict_stage(
    repo: &gix::Repository,
    paths: &[&str],
    stage: u8,
    bare: bool,
    quiet: bool,
) -> Result<ExitCode> {
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // `repo_read_index_preload()` (builtin/checkout.c:631) takes a missing index file for an
    // empty index (read-cache.c:2232), where no pathspec matches.
    let index = crate::index_open::or_empty(repo)?;
    let norm = Specs::new(repo, paths)?;
    let (matched, hit) = matches_in(&index, &norm);
    if let Some(code) = report_unmatched(paths, |si| hit[si], !index.entries().is_empty()) {
        return Ok(code);
    }
    let mset: HashSet<BString> = matched.iter().cloned().collect();

    // Which stages each matched path carries (index 0..=3).
    let mut have: HashMap<BString, [bool; 4]> = HashMap::new();
    {
        let backing = index.path_backing();
        for e in index.entries() {
            let p = e.path_in(backing).to_owned();
            if mset.contains(&p) {
                let s = (e.stage_raw() as usize).min(3);
                have.entry(p).or_insert([false; 4])[s] = true;
            }
        }
    }

    let side = if stage == 2 { "our" } else { "their" };
    let mut keep: HashMap<BString, u32> = HashMap::new();
    let mut had_error = false;
    for p in &matched {
        let flags = have.get(p).copied().unwrap_or([false; 4]);
        let chosen = if flags[0] {
            Some(0u32) // not conflicted → the single indexed blob
        } else if flags[stage as usize] {
            Some(stage as u32)
        } else {
            None
        };
        match chosen {
            Some(st) => {
                keep.insert(p.clone(), st);
            }
            None => {
                let pb: &[u8] = p.as_ref();
                eprintln!(
                    "error: path '{}' does not have {side} version",
                    String::from_utf8_lossy(pb)
                );
                had_error = true;
            }
        }
    }

    // `nr_checkouts` is `checkout_entry()`'s counter, and that function returns
    // before it increments when the worktree file already matches the entry
    // (entry.c:585, the `!changed` early-out). A *conflicted* path's chosen stage
    // never matches — a stage entry carries no stat data — so only the stage-0
    // fallbacks can go uncounted, which is why `checkout --ours <clean-path>`
    // reports `Updated 0 paths` and not one.
    let n = if bare && !quiet {
        let ctx = super::read_tree::StatCtx::new(repo, &index)?;
        let backing = index.path_backing();
        let stage0: Vec<(BString, gix::index::Entry)> = index
            .entries()
            .iter()
            .filter(|e| e.stage_raw() == 0)
            .map(|e| (e.path_in(backing).to_owned(), e.clone()))
            .filter(|(p, _)| keep.get(p) == Some(&0))
            .collect();
        let conflicted = keep.values().filter(|st| **st != 0).count();
        conflicted + nr_checkouts(repo, &ctx, stage0.iter().map(|(p, e)| (p, e)))
    } else {
        0
    };

    let mut write_errs = false;
    if !keep.is_empty() {
        // Build a stage-0 view holding exactly the chosen entries and check it out;
        // the real index is never rewritten, so conflicts survive.
        let mut subset = repo.open_index()?;
        subset.remove_entries(|_, path, e| match keep.get(&path.to_owned()) {
            Some(&st) => e.stage_raw() != st,
            None => true,
        });
        for e in subset.entries_mut() {
            e.flags.remove(Flags::STAGE_MASK);
        }
        let should_interrupt = AtomicBool::new(false);
        // `checkout_paths()` writes through `state.istate = the_repository->index`
        // (builtin/checkout.c:412), so the attributes come from the full index.
        checkout_worktree_convert_attrs(repo, &index, &subset);
        write_errs = checkout_interleaved(repo, &mut subset, &[], &HashSet::new(), &index, &should_interrupt)?.1;
    }

    if had_error {
        return Ok(ExitCode::from(1));
    }
    if bare && !quiet {
        eprintln!(
            "Updated {n} path{} from the index",
            if n == 1 { "" } else { "s" }
        );
    }
    let head = head_commit_id(repo);
    let code = run_post_checkout(repo, head, head, false);
    Ok(if write_errs { ExitCode::from(255) } else { code })
}

// --- DWIM (`--guess`) ------------------------------------------------------

/// Result of resolving a bare `<name>` against the remote-tracking namespace.
pub(super) enum Dwim {
    /// Exactly one remote has the branch; its short name (`<remote>/<name>`).
    One(String),
    /// More than one remote has it — ambiguous (unless `checkout.defaultRemote`).
    /// `matched_remote_names`: every remote that has it, in `for_each_remote()`
    /// order, which `num_matches` counts.
    Many { remotes: Vec<String> },
    /// No remote has it.
    None,
}

/// Find the remote-tracking branch a bare `<name>` should DWIM to: `refs/remotes/
/// <remote>/<name>` across every configured remote. `checkout.defaultRemote`
/// disambiguates a multi-remote match. `switch` resolves through it too.
pub(super) fn unique_remote_branch(repo: &gix::Repository, name: &str) -> Result<Dwim> {
    // `unique_tracking_name()` (checkout.c:50-56) reads the key before looking at
    // any remote, with `repo_config_get_string_tmp()`, which dies through
    // `git_die_config()` on a valueless key.
    let default_remote = crate::config::config_get_string(Some(repo), "checkout.defaultremote");
    // `for_each_remote()` reads the whole remote configuration first (`read_config()`),
    // which dies on a malformed `remote.<name>.prune` and its siblings.
    crate::cmd_config::read_remote_config(repo).map_err(|r| r.into_error())?;
    let mut matches: Vec<String> = Vec::new();
    // `for_each_remote(check_tracking_name, &cb_data)` (checkout.c:68), whose
    // `string_list_append(cb->remote_names, remote->name)` (checkout.c:44-45)
    // keeps the configuration order the ambiguity hint lists them in.
    for remote in super::fetch::remotes_in_config_order(repo) {
        let full = format!("refs/remotes/{remote}/{name}");
        // A name git could never have made a ref under is not a ref, and not an
        // error either: `check_refname_format()` rejects it, `dwim_ref()` — which
        // `unique_tracking_name()` (builtin/checkout.c) asks — answers "no match"
        // for a name it cannot parse, and checkout falls through to reading the
        // argument as the pathspec it is. gix reports that same rejection from
        // `try_find_reference` as an `Err`, so propagating it turned every
        // argument ending in `.lock` into
        //
        //     fatal: … The ref name or path is not a valid ref name:
        //            Reference name cannot end with '.lock'
        //
        // for a path that is right there in the index — `git checkout Cargo.lock`
        // in every Rust repository there is, and only when a remote existed to
        // look under. With no remote the loop body never ran, which is why it
        // looked like a submodule or packed-refs problem. The same reasoning
        // already guards the sibling lookup above, whose comment notes that
        // `HEAD~3` is not a valid ref *name*. Only the validation failure is
        // swallowed; a real lookup error still propagates.
        if gix::validate::reference::name(BStr::new(full.as_bytes())).is_err() {
            continue;
        }
        if repo.try_find_reference(full.as_str())?.is_some() {
            matches.push(remote);
        }
    }
    match matches.len() {
        0 => Ok(Dwim::None),
        1 => Ok(Dwim::One(format!("{}/{name}", matches[0]))),
        _ => {
            if let Some(def) = default_remote {
                if matches.contains(&def) {
                    return Ok(Dwim::One(format!("{def}/{name}")));
                }
            }
            Ok(Dwim::Many { remotes: matches })
        }
    }
}

/// `nr_checkouts` as `checkout_entry()` (entry.c) counts it: the number of
/// entries whose file it actually rewrites.
///
/// The counter is not "paths the pathspec matched" — `checkout_entry_ca()` gives
/// up before writing when the worktree file already matches the entry:
///
/// ```c
/// if (!check_path(path.buf, path.len, &st, state->base_dir_len)) {
///         unsigned changed = ie_match_stat(state->istate, ce, &st,
///                                          CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE);
///         …
///         if (!changed)
///                 return 0;
/// ```
///
/// and only `write_entry()`, past that gate, does `if (nr_checkouts) (*nr_checkouts)++`.
/// So `git checkout <path>` on an untouched worktree is stock's
/// `Updated 0 paths from the index`, and the decision is `ie_match_stat()`'s —
/// **stat** data, not content: a bare `touch` that leaves the bytes alone still
/// counts, because the mtime moved.
///
/// `entries` are the entries `checkout_worktree()` would hand to `checkout_entry()`,
/// which is why the tree form has to build them first (see [`tree_effective_entries`]).
fn nr_checkouts<'a>(
    repo: &gix::Repository,
    ctx: &super::read_tree::StatCtx,
    entries: impl Iterator<Item = (&'a BString, &'a gix::index::Entry)>,
) -> usize {
    entries
        .filter(|(path, entry)| {
            // `check_path()` failing (the file is gone) is not the `!changed`
            // early return — git falls through and writes, so it counts.
            !checkout_entry_skips(repo, ctx, entry, BStr::new(path.as_slice()))
        })
        .count()
}

/// Whether `checkout_entry()` returns before writing `entry` (entry.c:513-540): `check_path()`
/// reaches the file without crossing a symlink (entry.c:429-440) and `ie_match_stat()` finds it
/// unchanged.
fn checkout_entry_skips(
    repo: &gix::Repository,
    ctx: &super::read_tree::StatCtx,
    entry: &gix::index::Entry,
    path: &BStr,
) -> bool {
    ctx.probe(repo, entry, path) == super::read_tree::Probe::Uptodate
        && !repo.workdir().is_some_and(|top| super::check_ignore::has_symlink_leading_path(top, path))
}

/// Take out of `subset`, the entries `checkout_worktree()` is about to write, each one
/// `checkout_entry()` leaves alone because its file matches the entry `index` holds
/// (entry.c:513-540). The file keeps its mtime and the entry its stat data.
///
/// Only an entry `update_some()` left in place has stat data to match; one the source tree
/// changed is a `make_empty_cache_entry()` (builtin/checkout.c:206-232) and is always written.
/// `replaced` names the entries the tree replaced although the blob and mode agree.
pub(super) fn drop_uptodate(
    repo: &gix::Repository,
    subset: &mut gix::index::File,
    index: &gix::index::File,
    replaced: &dyn Fn(&BString, &gix::index::Entry) -> bool,
) -> Result<()> {
    let ctx = super::read_tree::StatCtx::new(repo, index)?;
    subset.remove_entries(|_, path, e| {
        // A gitlink's directory is not decided by a stat; `checkout_subset()` deals with it.
        e.mode != Mode::COMMIT
            && index.entry_by_path_and_stage(path, gix::index::entry::Stage::Unconflicted).is_some_and(|old| {
                old.id == e.id
                    && old.mode == e.mode
                    && !replaced(&path.to_owned(), old)
                    && checkout_entry_skips(repo, &ctx, old, path)
            })
    });
    Ok(())
}

/// The entries `read_tree_some()` leaves in the index for a `<tree-ish>` path
/// checkout, which is what the counter above has to be asked about.
///
/// `update_some()` (builtin/checkout.c) does not blindly replace: an entry the
/// tree agrees with keeps its **existing stat data**, and only that is what makes
/// `git checkout HEAD^{tree} <clean-path>` report `Updated 0 paths`:
///
/// ```c
/// pos = index_name_pos(the_repository->index, ce->name, ce->ce_namelen);
/// if (pos >= 0) {
///         struct cache_entry *old = the_repository->index->cache[pos];
///         if (ce->ce_mode == old->ce_mode &&
///             !ce_intent_to_add(old) &&
///             oideq(&ce->oid, &old->oid)) {
///                 old->ce_flags |= CE_UPDATE;
///                 discard_cache_entry(ce);
///                 return 0;
///         }
/// }
/// add_index_entry(the_repository->index, ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);
/// ```
///
/// A replaced (or newly added) entry arrives with `make_empty_cache_entry()`'s
/// zeroed stat, which `ie_match_stat()` can never call clean — so it always
/// counts. Only the "leave the old entry in place" arm can report up to date.
fn tree_effective_entries(
    from_tree: &gix::index::File,
    current: &gix::index::File,
    matched: &[BString],
) -> Vec<(BString, gix::index::Entry)> {
    let cur_backing = current.path_backing();
    let mut cur: HashMap<BString, &gix::index::Entry> = HashMap::new();
    for e in current.entries().iter().filter(|e| e.stage_raw() == 0) {
        cur.insert(e.path_in(cur_backing).to_owned(), e);
    }
    let backing = from_tree.path_backing();
    let mut out = Vec::with_capacity(matched.len());
    for e in from_tree.entries() {
        let path = e.path_in(backing).to_owned();
        if !matched.contains(&path) {
            continue;
        }
        let mut eff = e.clone();
        match cur.get(&path) {
            Some(old)
                if old.mode == e.mode
                    && old.id == e.id
                    && !old.flags.contains(Flags::INTENT_TO_ADD) =>
            {
                eff.stat = old.stat;
            }
            // `make_empty_cache_entry()`: no stat data at all.
            _ => eff.stat = Stat::default(),
        }
        out.push((path, eff));
    }
    out
}

/// `unmerge_index()` (resolve-undo.c:155-179): put the conflict back.
///
/// `checkout_paths()` runs this *before* it matches the pathspec against the
/// index, so `-m`/`--merge` on a path whose conflict was already resolved
/// re-creates the stages from the index's resolve-undo (`REUC`) records:
///
/// ```c
/// if (opts->merge)
///         unmerge_index(the_repository->index, &opts->pathspec, CE_MATCHED);
/// ```
///
/// (builtin/checkout.c:637-638.) `unmerge_index_entry()` (resolve-undo.c:124-153)
/// leaves a path that is *still* unmerged alone, and otherwise drops the stage-0
/// entry and adds one entry per recorded stage:
///
/// ```c
/// } else {
///         /* merged - remove it to replace it with unmerged entries */
///         remove_index_entry_at(istate, i);
/// }
/// for (i = 0; i < 3; i++) {
///         if (!ru->mode[i])
///                 continue;
///         ce = make_cache_entry(istate, ru->mode[i], &ru->oid[i], path, i + 1, 0);
/// ```
///
/// A path resolved *to removal* has no index entry at all, and the loop still
/// re-adds its stages — which is why the pathspec is matched afterwards and not
/// before. The record is consumed either way (`item->util = NULL`, resolve-undo.c:177),
/// so the re-created conflict cannot be re-created twice.
pub(super) fn unmerge_index(index: &mut gix::index::File, matches: impl Fn(&BStr) -> bool) {
    let Some(records) = index.resolve_undo().cloned() else {
        return;
    };
    let mut changed = false;
    for ru in &records {
        let path = ru.name().to_owned();
        if !matches(path.as_bstr()) {
            continue;
        }
        index.remove_resolve_undo_path(path.as_bstr());
        changed = true;
        // "yes, it is already unmerged" — the entry is left exactly as it is.
        if index
            .entries()
            .iter()
            .any(|e| e.stage_raw() != 0 && e.path_in(index.path_backing()) == path)
        {
            continue;
        }
        index.remove_entries(|_, p, e| e.stage_raw() == 0 && p == path);
        for (i, stage) in ru.stages().iter().enumerate() {
            let Some(stage) = stage else { continue };
            let Some(mode) = Mode::from_bits(stage.mode()) else {
                continue;
            };
            // `make_cache_entry(istate, mode, oid, path, i + 1, 0)`: no stat data,
            // so the file is always written out and always counted.
            index.dangerously_push_entry(
                Stat::default(),
                stage.id(),
                Flags::from_stage(match i {
                    0 => gix::index::entry::Stage::Base,
                    1 => gix::index::entry::Stage::Ours,
                    _ => gix::index::entry::Stage::Theirs,
                }),
                mode,
                path.as_bstr(),
            );
        }
    }
    if changed {
        index.sort_entries();
    }
}

/// The conflicted entries among `matched`, as `[stage] -> (id, mode)` with index
/// 1/2/3 for base/ours/theirs — git's `ce_stage()` walk over the runs of equal
/// names. A path with a stage-0 entry is not conflicted and never appears here.
fn unmerged_stages(
    index: &gix::index::File,
    matched: &[BString],
) -> HashMap<BString, [Option<(ObjectId, Mode)>; 4]> {
    let want: HashSet<&BString> = matched.iter().collect();
    let backing = index.path_backing();
    let mut out: HashMap<BString, [Option<(ObjectId, Mode)>; 4]> = HashMap::new();
    for e in index.entries() {
        let stage = e.stage_raw() as usize;
        if stage == 0 || stage > 3 {
            continue;
        }
        let path = e.path_in(backing).to_owned();
        if !want.contains(&path) {
            continue;
        }
        out.entry(path).or_default()[stage] = Some((e.id, e.mode));
    }
    out
}

/// `checkout_merged()`'s `ll_merge()`: the three stages merged under git's
/// `base` / `ours` / `theirs` labels, in the requested conflict style. A missing
/// ancestor is the empty blob, which is what `read_mmblob()` of a null id gives.
fn merge_stages(
    repo: &gix::Repository,
    base: Option<ObjectId>,
    ours: ObjectId,
    theirs: ObjectId,
    style: &str,
) -> Result<Vec<u8>> {
    let load = |id: Option<ObjectId>| -> Result<Vec<u8>> {
        Ok(match id {
            Some(id) => repo.find_object(id)?.detach().data,
            None => Vec::new(),
        })
    };
    let base_b = load(base)?;
    let our_b = load(Some(ours))?;
    let their_b = load(Some(theirs))?;

    let mut input = InternedInput::new(our_b.as_slice(), their_b.as_slice());
    let mut out = Vec::new();
    let opts = gix::merge::blob::builtin_driver::text::Options {
        diff_algorithm: Algorithm::Myers,
        conflict: gix::merge::blob::builtin_driver::text::Conflict::Keep {
            style: match style {
                "diff3" => gix::merge::blob::builtin_driver::text::ConflictStyle::Diff3,
                "zdiff3" => gix::merge::blob::builtin_driver::text::ConflictStyle::ZealousDiff3,
                _ => gix::merge::blob::builtin_driver::text::ConflictStyle::Merge,
            },
            marker_size: NonZeroU8::new(7).expect("7 != 0"),
        },
        ..Default::default()
    };
    gix::merge::blob::builtin_driver::text(
        &mut out,
        &mut input,
        gix::merge::blob::builtin_driver::text::Labels {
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

/// Restore `paths` in the worktree from the current index (index left unchanged;
/// only stat info is refreshed). `bare` is true for the no-`--` pathspec form,
/// which prints git's "Updated N path(s) from the index" confirmation.
fn restore_from_index(
    repo: &gix::Repository,
    paths: &[&str],
    bare: bool,
    quiet: bool,
    // `opts->merge`: an unmerged path is re-created as a conflicted file rather
    // than refused — `checkout_merged()`.
    merge: Option<MergeOpt<'_>>,
    // `opts->force`: the unmerged refusal becomes a warning, and the path is
    // then left alone (`checkout_paths()` has no branch that writes it).
    force: bool,
    // `opts->ignore_skipworktree`: let the pathspec reach the entries the sparse-checkout
    // definition keeps out of the worktree, and write them out.
    ignore_skipworktree: bool,
) -> Result<ExitCode> {
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    let mut index = crate::index_open::or_empty(repo)?;
    let norm = Specs::new(repo, paths)?;
    // The collapsed index `checkout_main()` reads with `command_requires_full_index = 0`
    // (builtin/checkout.c:1904): a sparse directory is one entry, matched only as a whole.
    let sparse_dirs = super::checkout_sparse::SparseDirs::prepare(
        repo,
        &mut index,
        paths,
        None,
        true,
        ignore_skipworktree,
        &|p| norm.matches(p),
    )?;
    // `if (opts->merge) unmerge_index(…)` (builtin/checkout.c:637-638) — ahead of the
    // pathspec match, so a conflict that was already resolved comes back first.
    if merge.is_some() {
        unmerge_index(&mut index, |p| {
            norm.matches(p.as_ref())
        });
    }
    // `mark_ce_for_checkout_*()` (builtin/checkout.c:392, :426) skips a skip-worktree entry
    // before it ever consults the pathspec, so naming one is `did not match any file(s) known to
    // git` — unless `--ignore-skip-worktree-bits` says otherwise. A sparse-directory entry is
    // matched by [`super::checkout_sparse::SparseDirs`], never as a file.
    let sparse: HashSet<BString> = {
        let backing = index.path_backing();
        index
            .entries()
            .iter()
            .filter(|e| {
                e.mode.is_sparse()
                    || (!ignore_skipworktree && e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE))
            })
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };
    let (matched, hit) = matches_in_excluding(&index, &norm, &sparse);
    let any_name = index.entries().iter().any(|e| !sparse.contains(e.path(&index)));
    if let Some(code) = report_unmatched(paths, |si| hit[si] || sparse_dirs.hit(si), any_name) {
        return Ok(code);
    }

    // `checkout_paths()`'s unmerged pass, which runs over the whole matched set
    // before anything is written — so a refusal leaves the worktree untouched.
    let unmerged = unmerged_stages(&index, &matched);
    let mut merged_blobs: HashMap<BString, ObjectId> = HashMap::new();
    if !unmerged.is_empty() {
        let mut had_error = false;
        for (path, stages) in &unmerged {
            let name = path.to_str_lossy();
            match (merge, force) {
                (Some(opt), _) => {
                    // `checkout_merged()`: `ll_merge()` of the three stages under
                    // the `base`/`ours`/`theirs` labels, written out as a blob.
                    let (Some(ours), Some(theirs)) = (stages[2], stages[3]) else {
                        eprintln!("error: path '{name}' does not have necessary versions");
                        had_error = true;
                        continue;
                    };
                    let content =
                        merge_stages(repo, stages[1].map(|(id, _)| id), ours.0, theirs.0, opt.style)?;
                    merged_blobs.insert(path.clone(), repo.write_blob(&content)?.detach());
                }
                (None, true) => eprintln!("warning: path '{name}' is unmerged"),
                (None, false) => {
                    eprintln!("error: path '{name}' is unmerged");
                    had_error = true;
                }
            }
        }
        if had_error {
            return Ok(ExitCode::from(1));
        }
    }

    // Counted before anything is written: afterwards every file matches its entry.
    let count = if bare && !quiet {
        let ctx = super::read_tree::StatCtx::new(repo, &index)?;
        let backing = index.path_backing();
        let mset: HashSet<&BString> = matched.iter().collect();
        let pairs: Vec<(BString, gix::index::Entry)> = index
            .entries()
            .iter()
            .filter(|e| e.stage_raw() == 0)
            .map(|e| (e.path_in(backing).to_owned(), e.clone()))
            .filter(|(p, _)| mset.contains(p))
            .collect();
        nr_checkouts(repo, &ctx, pairs.iter().map(|(p, e)| (p, e)))
    } else {
        0
    };

    // Cloned rather than re-read: `unmerge_index()` above may have put stages back
    // that are not on disk yet, and those are exactly what gets written out.
    let mut subset = index.clone();
    keep_only(&mut subset, &matched);
    // An unmerged path is written from the `checkout_merged()` result (git's
    // "phony cache entry": stage 2's mode carrying the merged blob), and one
    // that was only warned about is not written at all. Either way the real
    // index keeps its stages — `checkout_paths()` never resolves them.
    subset.remove_entries(|_, path, e| {
        let unmerged_here = unmerged.contains_key(path.as_bstr());
        // Stage 2 is the one `checkout_merged()` builds its transient entry from
        // (`if (stage == 2) mode = create_ce_mode(ce->ce_mode)`), so its *mode*
        // is what the merged content is written with.
        unmerged_here && (e.stage_raw() != 2 || !merged_blobs.contains_key(path.as_bstr()))
    });
    for e in subset.entries_mut() {
        e.flags.remove(Flags::STAGE_MASK);
        // `--ignore-skip-worktree-bits` checks the path out for real, so the entry stops being a
        // sparse one: stock leaves it `H` in `ls-files -v`, with the file on disk.
        if ignore_skipworktree {
            e.flags.remove(Flags::SKIP_WORKTREE);
        }
    }
    {
        let backing = subset.path_backing().to_owned();
        for e in subset.entries_mut() {
            if let Some(id) = merged_blobs.get(e.path_in(&backing).as_bstr()) {
                e.id = *id;
            }
        }
    }
    let should_interrupt = AtomicBool::new(false);
    // `state.istate = the_repository->index` (builtin/checkout.c:412).
    sparse_dirs.truncate_at_abort(repo, &mut subset, &mut Vec::new());
    checkout_worktree_convert_attrs(repo, &index, &subset);
    drop_uptodate(repo, &mut subset, &index, &|_, _| false)?;
    let (fresh, write_errs) = checkout_interleaved(repo, &mut subset, &[], &HashSet::new(), &index, &should_interrupt)?;
    let sparse_errs = sparse_dirs.checkout_worktree(repo)? | write_errs;

    // Refresh stat info in the real index for the restored paths so a later
    // status stays cheap; content ids are unchanged. An unmerged path has no
    // stage-0 entry to refresh and its worktree file is a conflicted merge, so
    // it is left out.
    // The pathspec form never runs `unpack_trees()`: `checkout_paths()` rewrites the entries it
    // takes from the source tree through `add_index_entry()`, and each of those invalidates the
    // path in the cache-tree. `update_some()` (builtin/checkout.c:219-229) leaves an entry alone
    // when its mode and id already match, so an unchanged path invalidates nothing — which is why
    // this compares before it writes rather than invalidating everything the pathspec matched.
    let mut stale: Vec<BString> = Vec::new();
    for path in matched.iter().filter(|p| !unmerged.contains_key(p.as_bstr())) {
        if let Ok(idx) = index.entry_index_by_path(BStr::new(path)) {
            if let Some((id, mode, stat)) = fresh.get(path) {
                let e = &mut index.entries_mut()[idx];
                // The real index keeps `CE_SKIP_WORKTREE` on a path `--ignore-skip-worktree-bits`
                // wrote out: `checkout_worktree()` (builtin/checkout.c:447-450) hands the entry to
                // `checkout_entry()`, which writes the file and refreshes its stat data without
                // touching `ce_flags`, and `write_locked_index()` (:701) stores the bit. The `H`
                // that `ls-files -v` shows afterwards is the next reader's
                // `clear_skip_worktree_from_present_files()` (repository.c:467), which drops it in
                // memory only. Clearing it here wrote a different index: an `H` entry still
                // carrying `CE_EXTENDED`, which a later `status` rewrote or left depending on
                // whether the write landed in the file's mtime second.
                if e.id != *id || e.mode != *mode {
                    stale.push(path.clone());
                }
                e.id = *id;
                e.mode = *mode;
                e.stat = *stat;
                e.flags.insert(crate::default_config::written_entry_flags(*mode));
            }
        }
    }
    sparse_dirs.update_index(&mut index);
    for path in &stale {
        index.invalidate_path_in_tree(path.as_bstr());
    }
    crate::index_racy::write(repo, &mut index)?;

    if bare && !quiet {
        // `checkout_worktree()`'s tail (builtin/checkout.c:494-511). `checkout_merged()`
        // counts into `nr_unmerged`, not `nr_checkouts`, and its transient entry
        // (`make_transient_cache_entry()`) carries no stat data, so every path it
        // writes is counted. The `Updated …` line is then suppressed when a conflict
        // was recreated and nothing else was written:
        //
        // ```c
        // if (nr_unmerged)
        //         fprintf_ln(stderr, Q_("Recreated %d merge conflict",
        //                               "Recreated %d merge conflicts", nr_unmerged),
        //                    nr_unmerged);
        // …
        // else if (!nr_unmerged || nr_checkouts)
        //         fprintf_ln(stderr, Q_("Updated %d path from the index", …));
        // ```
        let nr_unmerged = merged_blobs.len();
        if nr_unmerged != 0 {
            eprintln!(
                "Recreated {nr_unmerged} merge conflict{}",
                if nr_unmerged == 1 { "" } else { "s" }
            );
        }
        if nr_unmerged == 0 || count != 0 {
            eprintln!(
                "Updated {count} path{} from the index",
                if count == 1 { "" } else { "s" }
            );
        }
    }
    // `checkout_paths()`'s tail: `errs |= post_checkout_hook(head, head, 0)`.
    let head = head_commit_id(repo);
    let code = run_post_checkout(repo, head, head, false);
    // `errs` is -1 once `checkout_entry()` failed, whatever the hook returned.
    Ok(if sparse_errs { ExitCode::from(255) } else { code })
}

/// Restore `paths` from `tree_ish` into both the index and the worktree
/// (matching stock `git checkout <tree-ish> -- <path>`). In overlay mode (the
/// default) paths absent from `tree_ish` are left untouched; with `overlay ==
/// false` a pathspec-matched path that exists in the current index but not in
/// `tree_ish` is deleted from both the worktree and the index, so the result
/// matches `tree_ish` exactly (git's `--no-overlay`).
/// `bare` is the no-`--` form, which reports through
/// `Updated N path(s) from <abbrev>` — where the abbreviation is of
/// `opts->source_tree`, i.e. the **tree** the operand peeled to and never the
/// operand's own id:
///
/// ```c
/// if (opts->source_tree)
///         fprintf_ln(stderr, Q_("Updated %d path from %s",
///                               "Updated %d paths from %s", nr_checkouts),
///                    nr_checkouts,
///                    repo_find_unique_abbrev(the_repository, &opts->source_tree->object.oid,
///                                            DEFAULT_ABBREV));
/// ```
///
/// so an annotated tag pointing at a tree reports the tree's id, not the tag's.
fn restore_from_tree(
    repo: &gix::Repository,
    tree_ish: &str,
    paths: &[&str],
    overlay: bool,
    bare: bool,
    quiet: bool,
    // `opts->ignore_skipworktree`: let the pathspec reach the entries the sparse-checkout
    // definition keeps out of the worktree, and write them out.
    ignore_skipworktree: bool,
) -> Result<ExitCode> {
    // `parse_branchname_arg()` resolves this through `get_oid_mb()` and dies with
    // `invalid reference` when nothing resolves. Propagating the revision parser's
    // own error instead put a Rust type name and a vendored `src/ported/…` path in
    // front of the user, and exited 1 where git exits 128.
    let Some(id) = crate::objname::resolve(repo, tree_ish) else {
        crate::git_fatal!("invalid reference: {tree_ish}");
    };
    let tree_id = classify_tree_ish(repo, id)?.source_tree()?;

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    let mut src = repo.index_from_tree(&tree_id)?;
    // `PS_IGNORE_SKIP_WORKTREE`: a path the sparse-checkout definition keeps out of
    // the worktree is not something a pathspec can match, so naming one is git's
    // "did not match any file(s) known to git" rather than a checkout of a file the
    // definition says should not be there.
    //
    // ```c
    // if (!opts->ignore_skipworktree && ce_skip_worktree(ce))
    //         return;
    // ```
    //
    // (`mark_ce_for_checkout_overlay()`, builtin/checkout.c:391-392.) The flag is what
    // lets the pathspec through to those entries, and once they are through they are
    // checked out like any other — the file lands in the work tree, and the next command
    // to read the index drops the bit for it in `clear_skip_worktree_from_present_files()`
    // (repository.c:458, sparse-index.c:673-686), because the path it says is absent is
    // now there.
    let norm = Specs::new(repo, paths)?;

    // `repo_read_index_preload()` then `read_tree_some()` (builtin/checkout.c:627-636), over
    // the collapsed index `checkout_main()` asks for (:1904). What the walk does to each sparse
    // directory is [`super::checkout_sparse::SparseDirs`]'s; the blobs it never reaches as
    // entries of their own leave the source.
    // A missing index file is an empty index there (read-cache.c:2232).
    let mut index = crate::index_open::or_empty(repo)?;
    let sparse_dirs = super::checkout_sparse::SparseDirs::prepare(
        repo,
        &mut index,
        paths,
        Some(tree_id),
        overlay,
        ignore_skipworktree,
        &|p| norm.matches(p),
    )?;
    src.remove_entries(|_, path, _| sparse_dirs.hides_tree_path(path));

    // The bit is read *after* `read_tree_some()` has laid the tree over the index
    // (builtin/checkout.c:635-636). `update_some()` keeps the old entry, flags and all,
    // only when the tree names the same blob in the same mode and the entry is not
    // intent-to-add (:214-229); any other pathspec-matched tree entry replaces it with a
    // fresh `create_ce_flags(0) | CE_UPDATE` one (:210, :231-232) that has no
    // `CE_SKIP_WORKTREE`. So a sparse path the tree *changes* is matched and checked out
    // even without the flag, while one the tree leaves as it is stays out of reach.
    let tree_blobs: HashMap<BString, (gix::ObjectId, gix::index::entry::Mode)> = {
        let (tree_matched, _) = matches_in(&src, &norm);
        let tree_matched: HashSet<BString> = tree_matched.into_iter().collect();
        let backing = src.path_backing();
        src.entries()
            .iter()
            .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode)))
            .filter(|(p, _)| tree_matched.contains(p))
            .collect()
    };
    // The blob whose `add_index_entry()` expanded a sparse index was looked up before the
    // expansion, so it replaces the entry the expansion made whatever that holds.
    let replaced_by_tree = |path: &BString, e: &gix::index::Entry| {
        tree_blobs.get(path).is_some_and(|(id, mode)| {
            *id != e.id
                || *mode != e.mode
                || e.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD)
                || sparse_dirs.is_fresh(path)
        })
    };
    // A sparse-directory entry is matched by `sparse_dirs`, never as a file.
    let sparse: HashSet<BString> = {
        let backing = index.path_backing();
        index
            .entries()
            .iter()
            .map(|e| (e.path_in(backing).to_owned(), e))
            .filter(|(p, e)| {
                e.mode.is_sparse()
                    || (!ignore_skipworktree
                        && e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)
                        && !replaced_by_tree(p, e))
            })
            .map(|(p, _)| p)
            .collect()
    };
    if !sparse.is_empty() {
        src.remove_entries(|_, path, _| sparse.contains(&path.to_owned()));
    }

    // Paths to write from the tree, and (no-overlay only) paths to delete.
    let (matched, mut to_remove) = if overlay {
        let (tree_matched, tree_hit) = matches_in(&src, &norm);
        let any_name = !src.entries().is_empty();
        if let Some(code) = report_unmatched(paths, |si| tree_hit[si] || sparse_dirs.hit(si), any_name) {
            return Ok(code);
        }
        (tree_matched, Vec::new())
    } else {
        let (tree_matched, tree_hit) = matches_in(&src, &norm);
        let cur = &index;
        // ```c
        // if (!opts->ignore_skip_worktree_bits && ce_skip_worktree(ce))
        //         continue;
        // ```
        //
        // (`mark_ce_for_checkout_no_overlay()`, builtin/checkout.c:426.) The index side
        // of the union is filtered the same way the tree side is: a path the
        // sparse-checkout definition keeps out of the work tree is not a path
        // `--no-overlay` may delete.
        let (idx_matched, idx_hit) = matches_in_excluding(cur, &norm, &sparse);
        // A pathspec must match in the tree or the index; else git's "did not match".
        // `report_path_error()` (pathspec.c) writes
        // `error: pathspec '%s' did not match any file(s) known to git` and
        // `checkout_paths()` returns 1 on it (builtin/checkout.c:642-643) —
        // an `error:`, not a `fatal:`. Bailing here instead put the port's
        // own `zvcs: checkout: ` prefix in front of the same sentence, which
        // the overlay arm a few lines above already avoids.
        let any_name = !src.entries().is_empty()
            || cur.entries().iter().any(|e| !sparse.contains(e.path(cur)));
        let hit = |si: usize| tree_hit[si] || idx_hit[si] || sparse_dirs.hit(si);
        if let Some(code) = report_unmatched(paths, hit, any_name) {
            return Ok(code);
        }
        let tset: HashSet<BString> = tree_matched.iter().cloned().collect();
        let rm: Vec<BString> = idx_matched.into_iter().filter(|p| !tset.contains(p)).collect();
        (tree_matched, rm)
    };

    // Counted before anything is written: afterwards every file matches its entry.
    let count = if bare && !quiet {
        let ctx = super::read_tree::StatCtx::new(repo, &index)?;
        let effective = tree_effective_entries(&src, &index, &matched);
        nr_checkouts(repo, &ctx, effective.iter().map(|(p, e)| (p, e)))
    } else {
        0
    };

    let mut subset = repo.index_from_tree(&tree_id)?;
    keep_only(&mut subset, &matched);
    let should_interrupt = AtomicBool::new(false);
    // `checkout_paths()` runs `read_tree()`/`update_some()` over `the_repository->index`
    // *before* it writes anything (builtin/checkout.c:400-412), so the attributes a
    // matched path sees are the tree's and every other path's are the index's — which is
    // exactly "the subset first, the index for what it lacks".
    //
    // `checkout_worktree()` (builtin/checkout.c:465-491) walks the index in order and
    // hands every matched entry to `checkout_entry()`, which unlinks one the no-overlay
    // mode marked `CE_WT_REMOVE` rather than writing it (entry.c). Writes and removals
    // therefore interleave by path, and on a case-insensitive file system the order is
    // what `restore -SW .` after `mv a A` leaves behind: `A` sorts first, goes, and `a`
    // is then written.
    die_on_bad_attr_source_for_writes(repo, &index, &subset)?;
    checkout_worktree_convert_attrs(repo, &index, &subset);
    sparse_dirs.truncate_at_abort(repo, &mut subset, &mut to_remove);
    drop_uptodate(repo, &mut subset, &index, &replaced_by_tree)?;
    let removed_gitlinks = gitlinks_among(&index, &to_remove);
    let (fresh, write_errs) =
        checkout_interleaved(repo, &mut subset, &to_remove, &removed_gitlinks, &index, &should_interrupt)?;
    let sparse_errs = sparse_dirs.checkout_worktree(repo)? | write_errs;

    // Fold the tree's blobs (with fresh checkout stats) into the real index.
    let mut pushed = false;
    // `add_index_entry()` replaces *every* stage of the path it writes (`ADD_CACHE_OK_TO_REPLACE`,
    // builtin/checkout.c:231), so `git checkout HEAD -- <conflicted>` resolves the conflict: the
    // stage 1/2/3 entries go and a stage-0 entry from the tree takes their place. Dropping them
    // here is what leaves the index merged instead of still `AA`.
    let matched_set: HashSet<BString> = matched.iter().cloned().collect();
    index.remove_entries(|_, path, entry| {
        entry.stage() != gix::index::entry::Stage::Unconflicted && matched_set.contains(&path.to_owned())
    });
    // The same flag drops an entry a new path turns into a directory, and the entries below
    // one it turns into a file.
    super::update_index::remove_file_directory_conflicts(&mut index, matched.iter());
    // `update_some()` (builtin/checkout.c:219-229) replaces an entry only when its mode or id
    // differs, and `add_index_entry()` invalidates the cache-tree along that path; an entry the
    // tree already agrees with is left in place and invalidates nothing.
    let mut stale: Vec<BString> = Vec::new();
    // Resolved once, up front: `dangerously_push_entry()` appends out of order, and
    // `entry_index_by_path()` is a binary search — so a path looked up *after* the
    // first append can be reported missing and appended a second time, leaving two
    // stage-0 entries for it in the index. `add_index_entry()` keeps the index
    // sorted at every step (read-cache.c), so git never sees an unsorted lookup.
    // Appending never moves an existing entry, so these positions stay valid.
    let mut positions: HashMap<BString, usize> = HashMap::new();
    {
        let backing = index.path_backing();
        for (i, e) in index.entries().iter().enumerate() {
            positions.insert(e.path_in(backing).to_owned(), i);
        }
    }
    for path in &matched {
        let Some((id, mode, stat)) = fresh.get(path) else {
            continue;
        };
        match positions.get(path).copied().ok_or(()) {
            Ok(idx) => {
                let replaced = replaced_by_tree(path, &index.entries()[idx]);
                let e = &mut index.entries_mut()[idx];
                if replaced {
                    stale.push(path.clone());
                    // `update_some()` (builtin/checkout.c:210, :231-232): the replacement is a
                    // fresh `create_ce_flags(0)` entry, so the old one's `CE_SKIP_WORKTREE`,
                    // `CE_INTENT_TO_ADD` and `CE_VALID` go with it. `CE_EXTENDED` is derived
                    // from `CE_EXTENDED_FLAGS` on every write (`do_write_index()`,
                    // read-cache.c:2851-2856), so it goes too.
                    e.flags = crate::default_config::written_entry_flags(*mode);
                } else {
                    // The entry `update_some()` left in place keeps its flags, `CE_SKIP_WORKTREE`
                    // included: `checkout_entry()` refreshes stat data without touching
                    // `ce_flags` (builtin/checkout.c:465-470) and `write_locked_index()` (:701)
                    // stores the bit. The `H` a later `ls-files -t` shows is the reader's
                    // `clear_skip_worktree_from_present_files()` (sparse-index.c:680-691), in
                    // memory only.
                    e.flags.insert(crate::default_config::written_entry_flags(*mode));
                }
                e.id = *id;
                e.mode = *mode;
                e.stat = *stat;
            }
            Err(_) => {
                index.dangerously_push_entry(
                    *stat,
                    *id,
                    crate::default_config::written_entry_flags(*mode),
                    *mode,
                    BStr::new(path),
                );
                stale.push(path.clone());
                pushed = true;
            }
        }
    }

    // No-overlay: the pathspec-matched paths the tree does not carry, whose files
    // [`checkout_interleaved`] removed, leave the index too.
    if !to_remove.is_empty() {
        let rmset: HashSet<BString> = to_remove.into_iter().collect();
        stale.extend(rmset.iter().cloned());
        index.remove_entries(|_, path, _| rmset.contains(&path.to_owned()));
    }

    if pushed {
        index.sort_entries();
    }
    // The pathspec form leaves the cache-tree invalidated along each path it rewrote — it never
    // reaches the `cache_tree_update()` that ends `unpack_trees()`, because it never runs one.
    // `remove_marked_cache_entries()` (read-cache.c:610) invalidates the removals the same way.
    for path in &stale {
        index.invalidate_path_in_tree(path.as_bstr());
    }
    sparse_dirs.update_index(&mut index);
    crate::index_racy::write(repo, &mut index)?;

    if bare && !quiet {
        eprintln!(
            "Updated {count} path{} from {}",
            if count == 1 { "" } else { "s" },
            tree_id.attach(repo).shorten_or_id()
        );
    }
    let head = head_commit_id(repo);
    let code = run_post_checkout(repo, head, head, false);
    // `errs` is -1 once `checkout_entry()` failed, whatever the hook returned.
    Ok(if sparse_errs { ExitCode::from(255) } else { code })
}

// --- Worktree / ref helpers ------------------------------------------------

/// `unpack_trees()` with `twoway_merge` over `HEAD -> <target>`: refuse the
/// switch only for the paths it would actually write over.
///
/// git does not ask whether the worktree is clean — it asks, per path the two
/// trees disagree on, whether the file there still matches the index
/// (`verify_uptodate()`) or, for a path being added, whether something untracked
/// is in the way (`verify_absent()`). Everything else is carried across
/// untouched, which is why `git checkout <branch>` works with unrelated local
/// edits in the tree and reports them as `M <path>` afterwards.
///
/// Returns the exit code when the switch is refused; the paths and the advice
/// are printed by [`crate::merge_guard::Clobber::report`].
pub(super) fn ensure_clean(
    repo: &gix::Repository,
    cur_tree: ObjectId,
    target_tree: ObjectId,
) -> Result<Option<ExitCode>> {
    match switch_gate(repo, cur_tree, target_tree, None)? {
        Gate::Clean => Ok(None),
        Gate::Refused(code) => Ok(Some(code)),
        Gate::Autostashed(_) => unreachable!("no -m was passed, so nothing is ever stashed"),
    }
}

/// `-m` / `--merge`, and the `--conflict=<style>` that implies it.
#[derive(Clone, Copy)]
pub(super) struct MergeOpt<'a> {
    /// The conflict style the re-applied changes are marked up with — `merge`,
    /// `diff3` or `zdiff3`, already resolved from `--conflict=<style>` or
    /// `merge.conflictStyle`. It reaches the stash re-apply through
    /// [`crate::merge_apply::three_way_merge_styled`], so all three styles write
    /// the markers stock writes.
    pub style: &'a str,
    /// The switch target **as spelled on the command line**: the stash message
    /// (`autostash while switching to '<name>'`) and the `ours` side of every
    /// conflict marker are written with it, so `git checkout -m <sha>` marks up
    /// with the id the user typed and not with a branch name. The pathspec form
    /// has no target and ignores it: `checkout_merged()` labels its three sides
    /// `base`/`ours`/`theirs` whatever the operands were.
    pub name: &'a str,
}

/// What the two-way `unpack_trees()` gate decided.
pub(super) enum Gate {
    /// Nothing in the way: check the target tree out as usual.
    Clean,
    /// `-m` took over: the local changes are in this stash-like commit and the
    /// worktree and index are back at `HEAD`, so the checkout can proceed. The
    /// commit is re-applied by [`apply_switch_autostash`] once the target tree
    /// is in place.
    Autostashed(ObjectId),
    /// Refused, with the exit code to return.
    Refused(ExitCode),
}

/// `merge_working_tree()`'s two-way `unpack_trees()` and, when it refuses and
/// `-m` was given, the autostash that replaces it.
///
/// git 2.55 no longer does the "real merge" in place. When the two-way unpack
/// fails, `-m` stashes the local changes (`autostash while switching to
/// '<name>'`), lets the now-clean switch happen, and re-applies the stash with a
/// three-way merge afterwards — which is why the local changes come back
/// *unstaged*, why a conflicting re-apply leaves the snapshot in `refs/stash`,
/// and why the run still exits 0. Only the *tracked* refusals are stashable: an
/// untracked file standing where the target tree has one is not a local change
/// git can carry, so `-m` does not apply and the refusal stands.
/// `merge_working_tree()`'s first gate (builtin/checkout.c:883-889): the index is refreshed —
/// which is where `<path>: needs merge` comes from, on stdout, one line per unmerged path — and a
/// switch over an unmerged index is then refused with
/// `error: you need to resolve your current index first`, exit 1.
///
/// `--discard-changes`/`-f` takes `reset_tree()` instead and never reaches this, which is why a
/// forced switch out of a conflicted state works.
///
/// ```c
/// refresh_index(the_repository->index, REFRESH_QUIET, NULL, NULL, NULL);
///
/// if (unmerged_index(the_repository->index)) {
///         rollback_lock_file(&lock_file);
///         error(_("you need to resolve your current index first"));
///         return 1;
/// }
/// ```
///
/// The refresh is what lets a switch see through stat-only changes: an entry whose file was
/// touched (or copied, or restored by a tool that does not keep mtimes) but whose content still
/// matches is repaired here, so `show_local_changes()`'s `diff-index` afterwards does not list it
/// as `M`. The repaired stat data reaches disk with the index the switch writes; on the refusal
/// git rolls the lock back, so nothing is written then either.
///
/// The refreshed index is therefore not written here: it is held (`crate::held_index`) for
/// the two-way merge to start from, exactly as git's `unpack_trees()` starts from
/// `the_repository->index`, and is written once — by [`update_worktree_to_tree`], or by
/// `settle_refreshed_index` when the switch moves nothing. Writing it here and reading it
/// back lost what the refresh had learnt (`ce_mark_uptodate()`), so the switch's own write
/// re-examined those entries as racy and left stand-ins in a split index that stock does not.
pub(super) fn refuse_unmerged_index(repo: &gix::Repository) -> Result<Option<ExitCode>> {
    // `merge_working_tree()`'s `repo_read_index_preload()` (builtin/checkout.c:849) takes a
    // missing index file for an empty index (read-cache.c:2232), so the two-way merge below
    // finds every file of the new tree in the worktree untracked.
    let mut index = crate::index_open::or_empty(repo)?;
    let refreshed = if repo.workdir().is_some() {
        super::update_index::refresh_index(
            repo,
            &mut index,
            super::update_index::RefreshFlags { quiet: true, ..Default::default() },
            None,
            None,
        )?
        .dirty
    } else {
        false
    };
    let unmerged = index
        .entries()
        .iter()
        .any(|entry| entry.stage() != gix::index::entry::Stage::Unconflicted);
    if unmerged {
        // `refresh_index()` has already printed `<path>: needs merge` for each
        // conflicted path; `REFRESH_QUIET` does not silence that line.
        eprintln!("error: you need to resolve your current index first");
        return Ok(Some(ExitCode::from(1)));
    }
    // Held whether or not the refresh changed anything: what it verified is what the two-way
    // merge starts from, and `merge_working_tree()` writes the index either way.
    let _ = refreshed;
    crate::held_index::hold(repo, index);
    Ok(None)
}

pub(super) fn switch_gate(
    repo: &gix::Repository,
    cur_tree: ObjectId,
    target_tree: ObjectId,
    merge: Option<MergeOpt<'_>>,
) -> Result<Gate> {
    // `merge_working_tree()` starts with `repo_hold_locked_index(&lock_file, LOCK_DIE_ON_ERROR)`,
    // so a held `index.lock` ends the switch before any of the checks below are made.
    // The lock is only probed here and let go again: the index write takes it for itself.
    match crate::index_racy::hold_locked_index(repo) {
        Some(probe) => drop(probe),
        None if std::fs::symlink_metadata(format!("{}.lock", repo.index_path().display())).is_ok() => {
            return Err(crate::fatal::die(gix::lock::pid::unable_to_lock_message(
                &repo.index_path(),
                &std::io::Error::from_raw_os_error(17),
            )));
        }
        None => {}
    }
    let index = crate::held_index::peek_or_read(repo)?;
    // `topts->initial_checkout = is_index_unborn(the_repository->index)` (builtin/checkout.c:829).
    let initial_checkout = index.entries().is_empty() && index.timestamp().unix_seconds() == 0;
    let subs = submodule_recursion(repo)?;
    let clobber = crate::merge_guard::verify_two_way_recursing(
        repo,
        cur_tree,
        target_tree,
        &index,
        initial_checkout,
        merge_preserves_ignored(),
        subs.as_ref(),
    )?;
    if clobber.is_empty() {
        return Ok(Gate::Clean);
    }
    let refuse = |clobber: &crate::merge_guard::Clobber| {
        clobber.report("checkout");
        Ok(Gate::Refused(ExitCode::from(1)))
    };
    let Some(opt) = merge else {
        return refuse(&clobber);
    };
    // `verify_absent()`'s two buckets: `-m` has nothing to stash for them, and
    // git leaves the same refusal in place.
    if !clobber.untracked_overwritten.is_empty() || !clobber.untracked_removed.is_empty() {
        return refuse(&clobber);
    }
    // `if (!old_branch_info->commit) return 1;` — there is no base to merge the
    // local changes against, so the two-way refusal is the whole answer.
    if repo.head_id().is_err() {
        return refuse(&clobber);
    }
    // `create_autostash_internal()` stashes only `if (has_unstaged_changes(r, 1) ||
    // has_uncommitted_changes(r, 1))` (sequencer.c:4742-4743); with nothing either diff can
    // see — a change only `verify_uptodate()` looks at, under a `CE_SKIP_WORKTREE` entry —
    // there is no stash, and the second `merge_working_tree()` (builtin/checkout.c:1230-1231)
    // refuses again with the porcelain messages the first run kept quiet.
    //
    // It opens with a refresh, written back when it moved stat data or an entry is racily
    // clean (sequencer.c:4736-4740).
    super::status::refresh_and_update_index_if_able(repo, false)?;
    let (unstaged, staged, _) = super::rebase::dirty_state(repo)?;
    if !unstaged && !staged {
        return refuse(&clobber);
    }
    let stash = super::stash::create_autostash_msg(
        repo,
        &format!("autostash while switching to '{}'", opt.name),
    )?;
    Ok(Gate::Autostashed(stash))
}

/// `opts->merge` packaged for a switch: `None` when `-m` was not given, and
/// otherwise the conflict style plus the target **as the user spelled it**,
/// which is the name both the stash message and the `ours` conflict label carry.
fn merge_opt<'a>(merge: bool, style: &'a str, name: &'a str) -> Option<MergeOpt<'a>> {
    merge.then_some(MergeOpt { style, name })
}

/// `is_index_unborn()`: an index file that was never written. git reads it once,
/// as `topts.initial_checkout = is_index_unborn(the_repository->index)`
/// (builtin/checkout.c), and hands it to `twoway_merge()`, which is where it
/// decides that a path the two trees agree on is still `merged_entry()`d rather
/// than kept — see [`update_worktree_to_tree`].
///
/// It is also the one state in which a switch whose two trees are *identical*
/// still has work to do, which is why every `target_tree != cur_tree` gate in
/// this file is `||`'d with it: `git clone --no-checkout` leaves `HEAD` at a
/// commit with no index and an empty worktree, and the `checkout` after it is
/// what materializes that worktree. Skipping the move on tree equality left the
/// clone empty, and CMake's `FetchContent` populate step — `clone --no-checkout`
/// then `checkout <sha>` — is exactly that sequence.
///
/// `index_or_empty()`, not `index_or_load_from_head_or_empty()`: the latter
/// fabricates `HEAD`'s tree when the file is missing, which is the very case
/// being tested for.
pub(super) fn index_unborn(repo: &gix::Repository) -> Result<bool> {
    // `return (!istate->cache_nr && !istate->timestamp.sec);` (read-cache.c:2529-2532): an
    // index file that was read, even one every entry has left, is not unborn.
    let index = repo.index_or_empty()?;
    Ok(index.entries().is_empty() && index.timestamp().unix_seconds() == 0)
}

/// Whether a switch whose two trees are identical still has to run the two-way unpack.
///
/// `merge_working_tree()` calls `unpack_trees()` whatever the two trees are
/// (builtin/checkout.c:916). Between identical trees `twoway_merge()` `keep_entry()`s
/// every index entry and leaves a staged deletion alone (unpack-trees.c:2939-2947,
/// :2979-2983), so the run moves nothing unless [`index_unborn`] sends every path to
/// `merged_entry()`, or a sparse checkout is on: `o->skip_sparse_checkout` is then clear
/// (unpack-trees.c:1931-1936) and the sparse loops re-judge every entry of the result
/// (:2035-2075), so a cone widened or narrowed without a reapply writes, removes and warns
/// as it would on a switch between different trees.
pub(super) fn same_tree_unpacks(repo: &gix::Repository) -> Result<bool> {
    Ok(index_unborn(repo)? || crate::merge_guard::sparse_patterns(repo).is_some())
}

/// `merge_working_tree()` as every switch in this file runs it: gate the move,
/// write the target tree out, and put back whatever `-m` had to stash to get
/// there. Returns the exit code of a refusal, or `None` when the worktree moved.
///
/// Called when the two trees differ, which is the caller's own
/// `target_tree != cur_tree` test — an identical-tree switch has no path for
/// `twoway_merge()` to reject and nothing to carry — or when [`same_tree_unpacks`]
/// says the identical-tree run still has work: an unborn index, or a sparse checkout.
pub(super) fn move_worktree(
    repo: &gix::Repository,
    cur_tree: ObjectId,
    target_tree: ObjectId,
    merge: Option<MergeOpt<'_>>,
) -> Result<Moved> {
    // The base label is the branch being *left*, so it is read before `HEAD`
    // moves — which, on every path here, is after this function returns.
    let base_label = old_head_label(repo)?;
    match switch_gate(repo, cur_tree, target_tree, merge)? {
        Gate::Refused(code) => Ok(Moved::Refused(code)),
        Gate::Clean => {
            update_worktree_to_tree(repo, cur_tree, target_tree, merge.is_some())?;
            Ok(Moved::Clean)
        }
        Gate::Autostashed(stash) => {
            let opt = merge.expect("only `-m` ever stashes");
            // The retry is a full `merge_working_tree(..., false, ...)` (builtin/checkout.c:1230-1231):
            // a change the stash could not see — a modified `CE_SKIP_WORKTREE` file, which
            // `verify_uptodate()` still checks — refuses it again, with the porcelain messages,
            // and the autostash goes back onto the unmoved worktree before the switch fails.
            if let Gate::Refused(code) = switch_gate(repo, cur_tree, target_tree, None)? {
                apply_switch_autostash(repo, stash, cur_tree, opt, base_label.as_deref())?;
                return Ok(Moved::Refused(code));
            }
            update_worktree_to_tree(repo, cur_tree, target_tree, false)?;
            // The re-applied autostash writes the index again, and the headed listing reads it
            // back: `discard_index()` + `repo_read_index()` (builtin/checkout.c:1263-1266).
            crate::held_index::forget_written();
            let conflicted = apply_switch_autostash(repo, stash, target_tree, opt, base_label.as_deref())?;
            Ok(Moved::Autostashed { conflicted })
        }
    }
}

/// What [`move_worktree`] did, because the caller has to print differently for
/// the two outcomes.
///
/// ```c
/// if (do_merge) {
///         ret = merge_working_tree(…, opts->merge, &writeout_error);
///         if (ret == MERGE_WORKING_TREE_UNPACK_FAILED && opts->merge) {
///                 create_autostash_ref(…);  created_autostash = 1;
///                 ret = merge_working_tree(…, false, &writeout_error);
///         }
///         if (created_autostash) { … apply_autostash_ref(…); }
///         …
/// }
/// update_refs_for_switch(opts, &old_branch_info, new_branch_info);
/// if (created_autostash) {
///         discard_index(the_repository->index);
///         if (repo_read_index(the_repository) < 0) die(_("index file corrupt"));
///         if (!opts->quiet && new_branch_info->commit) {
///                 printf(_("The following paths have local changes:\n"));
///                 show_local_changes(&new_branch_info->commit->object, &opts->diff_options);
///         }
/// }
/// ```
/// (builtin/checkout.c:1215-1272.) The listing an autostashed switch prints is a
/// *second* one, headed and emitted **after** `update_refs_for_switch()` has
/// announced the switch — not the one at the tail of `merge_working_tree()`,
/// which the retry ran with `merge = false` and therefore against an index that
/// no longer holds the re-applied changes.
#[must_use]
pub(super) enum Moved {
    /// The two-way merge carried everything across; the caller prints the
    /// ordinary `merge_working_tree()` listing before it moves `HEAD`.
    Clean,
    /// `-m` stashed and re-applied; the caller prints the headed listing after
    /// it moves `HEAD`. `conflicted` is `autostash_res == STASH_APPLY_CONFLICT`,
    /// which [`autostash_conflict_gap`] answers before the switch is announced.
    Autostashed { conflicted: bool },
    /// The gate refused; this is the exit code, and nothing moved.
    Refused(ExitCode),
}

/// The second half of [`switch_gate`]'s `-m`: re-apply the stashed local changes
/// on top of the tree that was just checked out.
///
/// The `git stash apply` child merges the stash onto the index the switch left: a
/// clean re-apply leaves the changes **unstaged** and says `Applied autostash.`; a
/// conflicting one keeps the conflicted index, hands the snapshot to `refs/stash` so
/// the wording about `git stash pop` is true, and still lets the switch stand.
/// Returns whether the re-apply conflicted.
pub(super) fn apply_switch_autostash(
    repo: &gix::Repository,
    stash: ObjectId,
    _ours_tree: ObjectId,
    opt: MergeOpt<'_>,
    base_label: Option<&str>,
) -> Result<bool> {
    // `--conflict=<style>` reaches the `git stash apply` child as
    // `git_config_push_parameter("merge.conflictStyle=<style>")` (builtin/checkout.c:1232-1238);
    // the style was validated at parse time and is the configured one otherwise.
    crate::git_config_push_parameter(&format!("merge.conflictStyle={}", opt.style));
    // `apply_autostash_ref(…, new_branch_info->name, "local", stash_label_base, autostash_msg)`
    // (builtin/checkout.c:1239-1244) runs `do_stash_apply()` (sequencer.c:4798-4826): a
    // `git stash apply --label-ours=<name> --label-theirs=local [--label-base=<base>] <oid>`
    // child with both streams closed, whose exit status is `STASH_APPLY_CLEAN` (0),
    // `STASH_APPLY_CONFLICT` (1) or an error.
    crate::cstdio::before_spawn();
    let mut cmd = std::process::Command::new(crate::hosted::git_exe()?);
    cmd.args(["stash", "apply"]).arg(format!("--label-ours={}", opt.name)).arg("--label-theirs=local");
    if let Some(base) = base_label {
        cmd.arg(format!("--label-base={base}"));
    }
    let status = cmd
        .arg(stash.to_string())
        .current_dir(repo.workdir().unwrap_or_else(|| repo.git_dir()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    let message = format!("autostash while switching to '{}'", opt.name);
    match status.code() {
        Some(0) => {
            eprintln!("Applied autostash.");
            Ok(false)
        }
        // `apply_save_autostash_oid()` stores the snapshot under the switch's message, then
        // explains (sequencer.c:4843-4865).
        Some(1) => {
            super::stash::store_commit(repo, stash, &message)?;
            eprintln!("Your local changes are stashed, however applying them");
            eprintln!("resulted in conflicts.  You can either resolve the conflicts");
            eprintln!("and then discard the stash with \"git stash drop\", or, if you");
            eprintln!("do not want to resolve them now, run \"git reset --hard\" and");
            eprintln!("apply the local changes later by running \"git stash pop\".");
            Ok(true)
        }
        _ => {
            super::stash::autostash_apply_failed(repo, stash, &message)?;
            Ok(false)
        }
    }
}

/// The blank line that sets a conflicted autostash's warning apart from the
/// switch announcement below it:
///
/// ```c
/// if (autostash_res == STASH_APPLY_CONFLICT && !opts->quiet)
///         fputc('\n', stderr);
/// update_refs_for_switch(opts, &old_branch_info, new_branch_info);
/// ```
/// (git 2.56.0 builtin/checkout.c:1259-1261.) It follows
/// `orphaned_commit_warning()` and precedes everything `update_refs_for_switch()`
/// prints, `create_branch()`'s output included.
pub(super) fn autostash_conflict_gap(moved_conflicted: bool, quiet: bool) {
    if moved_conflicted && !quiet {
        eprintln!();
    }
}

/// `o.ancestor`: the branch the switch is leaving, or its abbreviated commit id
/// when `HEAD` was already detached — the `|||||||` label of a diff3-style
/// conflict, and the base label the re-apply is given either way.
///
/// ```c
/// if (old_branch_info.name) {
///         stash_label_base = old_branch_info.name;
/// } else if (old_branch_info.commit) {
///         strbuf_add_unique_abbrev(&old_commit_shortname,
///                                  &old_branch_info.commit->object.oid, DEFAULT_ABBREV);
///         stash_label_base = old_commit_shortname.buf;
/// }
/// ```
/// (builtin/checkout.c:1205-1212.) `stash_label_base` stays NULL when `HEAD` has
/// neither — the same "gently" peel as [`head_label`] — and reaches
/// `apply_autostash_ref()` as an absent `--label-base`. Returning an error there
/// instead stopped every non-forced checkout out of a `HEAD` holding an id this
/// repository does not have, which is exactly the state a checkout is the way
/// out of. `name` is the *branch* name, so it is taken only under `refs/heads/`.
pub(super) fn old_head_label(repo: &gix::Repository) -> Result<Option<String>> {
    let head = repo.head()?;
    if let Some(name) = head.referent_name() {
        if let Some(short) = name.as_bstr().strip_prefix(b"refs/heads/") {
            return Ok(Some(short.to_str_lossy().into_owned()));
        }
    }
    Ok(peeled_head_commit(repo, &head).map(|id| id.attach(repo).shorten_or_id().to_string()))
}

/// Move a clean worktree and its index from the current state to `new_tree`,
/// writing only the files that changed (added/modified checked out, removed
/// deleted). Mirrors the file-level reconciliation used by `zsync`.
/// `opts->show_progress` (builtin/checkout.c:1909-1913), which `checkout` and
/// `switch` hand to `unpack_trees()` as `verbose_update` in `reset_tree()` and
/// `merge_working_tree()` (builtin/checkout.c:770, 833). Set once by those two
/// commands after option parsing; every other caller of the two unpack paths
/// below — `rebase` checking out its branch — leaves it off, as git's
/// `reset_head()` does.
static SHOW_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record this `checkout`/`switch` invocation's `show_progress`.
pub(super) fn set_show_progress(on: bool) {
    SHOW_PROGRESS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// `opts->force` (builtin/checkout.c:1815), which `reset_tree()` turns into
/// `UNPACK_RESET_OVERWRITE_UNTRACKED` where `--discard-changes` alone is
/// `UNPACK_RESET_PROTECT_UNTRACKED` (:763-764). Every `checkout` caller of
/// [`reset_worktree_to_tree`] is a `-f`; `switch` records its own `-f` here.
static FORCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Record this `switch` invocation's `opts->force`.
pub(super) fn set_force(on: bool) {
    FORCE.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// `opts->overwrite_ignore`, on unless `--no-overwrite-ignore` (builtin/checkout.c:1818,
/// :1897). `init_topts()` makes it `topts->preserve_ignored = !overwrite_ignore` (:835)
/// and `reset_tree()` `!o->force && !o->overwrite_ignore` (:767). `switch` records its
/// own; every other caller keeps git's default.
static OVERWRITE_IGNORE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Record this `switch` invocation's `opts->overwrite_ignore`.
pub(super) fn set_overwrite_ignore(on: bool) {
    OVERWRITE_IGNORE.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// `topts->preserve_ignored` for `merge_working_tree()`'s two-way unpack (:835).
fn merge_preserves_ignored() -> bool {
    !OVERWRITE_IGNORE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `opts.preserve_ignored` for `reset_tree()`'s one-way unpack (:767).
fn reset_preserves_ignored() -> bool {
    !FORCE.load(std::sync::atomic::Ordering::Relaxed) && merge_preserves_ignored()
}

/// `should_update_submodules()` (submodule.c:745-748) for this `checkout`/`switch`:
/// `--[no-]recurse-submodules`, else `submodule.recurse`. Every other caller of the
/// unpack paths below — `rebase` checking out its branch — leaves it off.
static RECURSE_SUBMODULES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `merge_working_tree()`'s `writeout_error` (builtin/checkout.c:755, :781), which
/// `switch_branches()` turns into exit status 1 (:1280).
static WRITEOUT_ERROR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record this `checkout`/`switch` invocation's `should_update_submodules()`.
pub(super) fn set_recurse_submodules(on: bool) {
    RECURSE_SUBMODULES.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// `submodule_from_ce()`'s view for an unpack this invocation runs: `None` unless
/// it recurses into submodules.
fn submodule_recursion(repo: &gix::Repository) -> Result<Option<super::submodule_move::Recursion>> {
    let on = RECURSE_SUBMODULES.load(std::sync::atomic::Ordering::Relaxed);
    super::submodule_move::Recursion::new(repo, on, None)
}

/// `verify_absent(merge, ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN, o)` for
/// `merged_entry()` under `UNPACK_RESET_PROTECT_UNTRACKED` (unpack-trees.c:2479-2535), the
/// entry `path` of `mode` being one `old` does not hold: what stands in its way, as
/// `unpack_plumbing_errors[]` words it, or `None`. `check_leading_path()` finds the first
/// leading component that is not a directory, which `check_ok_to_remove()` (:2419-2473) then
/// weighs as `DT_UNKNOWN`; otherwise the path itself is weighed as `ce_to_dtype(ce)`.
fn protect_untracked_refusal(
    repo: &gix::Repository,
    old: &gix::index::File,
    tracked: &HashSet<BString>,
    excludes: &mut Option<gix::AttributeStack<'_>>,
    path: &BStr,
    mode: Mode,
) -> Option<String> {
    use gix::bstr::ByteSlice;
    let workdir = repo.workdir()?;
    let mut name: &BStr = path;
    let mut leading = false;
    let mut at = 0;
    while let Some(slash) = path[at..].find_byte(b'/') {
        let lead = path[..at + slash].as_bstr();
        match std::fs::symlink_metadata(workdir.join(gix::path::from_bstr(lead).as_ref())) {
            Ok(meta) if meta.is_dir() => {}
            // A symlink is a leading component that "exists but is not a directory".
            Ok(_) => {
                name = lead;
                leading = true;
                break;
            }
            // "Return zero if some leading path component of 'name' does not exist."
            Err(_) => return None,
        }
        at += slash + 1;
    }
    let full = workdir.join(gix::path::from_bstr(name).as_ref());
    let meta = std::fs::symlink_metadata(&full).ok()?;
    // "It may be that the 'lstat()' succeeded even though target 'ce' was absent, because
    // there is an old entry that is different only in case.."
    if repo.config_snapshot().boolean("core.ignorecase").unwrap_or(false)
        && super::reset::icase_exists(repo, old, name, &full, &meta)
    {
        return None;
    }
    // "ce->name is explicitly excluded, so it is Ok to overwrite it."
    let dtype = match leading {
        true if meta.is_dir() => Mode::DIR,
        true => Mode::FILE,
        false if mode == Mode::COMMIT => Mode::DIR,
        false => Mode::FILE,
    };
    let mut is_excluded = |name: &BStr, dtype: Mode| {
        excludes
            .as_mut()
            .is_some_and(|stack| stack.at_entry(name, Some(dtype)).map(|p| p.is_excluded()).unwrap_or(false))
    };
    if is_excluded(name, dtype) {
        return None;
    }
    // "We are checking out path "foo" and found "foo/." in the working tree." Under
    // `o->reset` `verify_clean_subdirectory()` lets every index entry below it through, and
    // refuses only for what `read_directory()` finds untracked (:2323-2396).
    if meta.is_dir() {
        if mode == Mode::COMMIT {
            return None;
        }
        let mut prefix = name.to_owned();
        prefix.push(b'/');
        return crate::unpack_sparse::untracked_under(repo, old, &prefix, &mut is_excluded)
            .then(|| format!("Updating '{name}' would lose untracked files in it"));
    }
    // "The previous round may already have decided to delete this path, which is in a
    // subdirectory that is being replaced with a blob": a tracked leading file the new tree
    // drops is `CE_REMOVE` in the result.
    if leading && tracked.contains(name) {
        return None;
    }
    Some(format!("Untracked working tree file '{name}' would be overwritten by merge."))
}

/// `get_progress()` for the unpack a branch switch runs: `total` entries removed
/// or written, reported when this command's `show_progress` is on.
fn unpack_progress(total: usize) -> Result<crate::worktree::UpdatingFiles> {
    let on = SHOW_PROGRESS.load(std::sync::atomic::Ordering::Relaxed);
    crate::worktree::UpdatingFiles::start(total, on).map_err(|e| crate::fatal::die(e.to_string()))
}

/// `merge_working_tree()`'s two-way `unpack_trees()` (builtin/checkout.c:878-917).
///
/// `quiet` is `merge_working_tree()`'s own argument, which `init_topts()` makes
/// `topts->quiet` (builtin/checkout.c:831): `checkout -m`'s first attempt passes
/// `opts->merge`, so the sparse warnings of a switch that needs no autostash are not shown
/// (`add_rejected_path()`, unpack-trees.c:246-247).
pub(super) fn update_worktree_to_tree(
    repo: &gix::Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    quiet: bool,
) -> Result<()> {
    let should_interrupt = AtomicBool::new(false);

    // `twoway_merge()` decides per path, and only for the paths the two trees
    // disagree on: everything else is `keep_entry()`d, index entry and worktree
    // file untouched. That is what carries a staged change to a file both
    // branches share across the switch — rebuilding the index from the target
    // tree instead would silently throw that work away.
    //
    // `keep_entry()` is reached from `if (current)`, though, so it only decides
    // paths the *index* holds. Under [`index_unborn`] there is no `current` for
    // any of them and every path the new tree names falls through to
    // `merged_entry()` — the old tree carries nothing, because there is nothing
    // to carry it into. Both sides of the run therefore start empty here, which
    // makes `touched` the whole new tree and writes out the worktree a
    // `clone --no-checkout` left unpopulated.
    let initial_checkout = index_unborn(repo)?;
    let old_flat = if initial_checkout {
        HashMap::new()
    } else {
        flatten_tree(repo, old_tree)?
    };
    let new_flat = flatten_tree(repo, new_tree)?;
    let touched: HashSet<BString> = old_flat
        .keys()
        .chain(new_flat.keys())
        .filter(|p| old_flat.get(*p) != new_flat.get(*p))
        .cloned()
        .collect();

    // The index this checkout starts from. `_or_empty` because the first
    // checkout of a repository has neither index nor `HEAD`: a freshly `init`ed
    // repo that has only fetched objects is exactly the state
    // `git init && git fetch <url> <sha> && git checkout <sha>` checks out from,
    // the sequence tree-sitter grammar fetchers use. An unborn index starts
    // genuinely empty instead: `_or_load_from_head_` would fabricate `HEAD`'s
    // tree, and every path of it the new tree drops would then survive into the
    // index as an entry no worktree file backs.
    let old = if initial_checkout {
        // The refresh held the same empty index; this step owns it now, and must not
        // leave it for the final flush to write over the index built here.
        let _ = crate::held_index::take();
        gix::index::File::from_state(gix::index::State::new(repo.object_hash()), repo.index_path())
    } else {
        // The index `merge_working_tree()` refreshed, when it did: `unpack_trees()` starts
        // from that in-memory index, not from a copy read back off disk.
        match crate::held_index::take() {
            Some(index) => index,
            None => crate::index_open::or_empty(repo)?,
        }
    };
    let old_stats: HashMap<BString, (ObjectId, Mode, Stat)> = {
        let backing = old.path_backing();
        old.entries()
            .iter()
            .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode, e.stat)))
            .collect()
    };

    // `deleted_entry()`: the touched paths the new tree does not have are removed —
    // through `unlink_entry()`, which schedules the directory each removal empties.
    //
    // ```c
    // for (i = 0; i < index->cache_nr; i++) {
    //         const struct cache_entry *ce = index->cache[i];
    //         if (ce->ce_flags & CE_WT_REMOVE) { [...] unlink_entry(ce); }
    // }
    // remove_marked_cache_entries(index, 0);
    // remove_scheduled_dirs();
    // [...]
    // for (i = 0; i < index->cache_nr; i++) { [...] checkout_entry(ce, &state, ...); }
    // ```
    //
    // (`check_updates()`, unpack-trees.c:443-481.) The removals come *first*, and the
    // order is observable: `git_attr_set_direction(GIT_ATTR_CHECKOUT)` falls back to the
    // worktree's `.gitattributes` when the result index has none (attr.c:784-787), so a
    // switch to a branch without one must delete it before it writes anything — else the
    // outgoing branch's attributes would still be smudging files that no longer have any.
    // A path the sparse checkout leaves out of the worktree has no file to remove:
    // `apply_sparse_checkout()` clears `CE_WT_REMOVE` along with `CE_UPDATE` for every entry
    // that stays `CE_SKIP_WORKTREE` (unpack-trees.c:596-620).
    // `o->skip_sparse_checkout` (unpack-trees.c:1931-1932): without a sparse checkout no
    // `apply_sparse_checkout()` runs, and `do_add_entry()` turns `deleted_entry()`'s
    // `CE_REMOVE` into `CE_WT_REMOVE` (:222-223) for a `CE_SKIP_WORKTREE` entry too.
    // `merge_working_tree()` installs the porcelain messages (builtin/checkout.c:827), so
    // the sparse warnings are collected and shown together.
    let sparse = crate::unpack_sparse::SparseCheckout::begin(
        repo,
        true,
        crate::unpack_sparse::Opts {
            porcelain: true,
            quiet,
            preserve_ignored: merge_preserves_ignored(),
            ..Default::default()
        },
    );

    // `merged_entry()`: the touched paths the new tree has are written out.
    let mut subset = repo.index_from_tree(&new_tree)?;
    subset.remove_entries(|_, path, _| !touched.contains(&path.to_owned()));

    // The sparse loops run over the whole result — `keep_entry()`'s index entries as well
    // as the touched ones — after the merge and before `check_updates()` writes or removes
    // anything (unpack-trees.c:2035-2075), so an untouched file the patterns leave out is
    // taken from the worktree too, and one they take in is written.
    let mut remove: std::collections::BTreeSet<BString> =
        touched.iter().filter(|p| !new_flat.contains_key(*p)).cloned().collect();
    let sparse_result = match &sparse {
        Some(sparse) => {
            let mut result = old.clone();
            result.remove_entries(|_, path, _| touched.contains(&path.to_owned()));
            {
                let backing = subset.path_backing();
                for e in subset.entries() {
                    result.dangerously_push_entry(e.stat, e.id, e.flags, e.mode, e.path_in(backing));
                }
            }
            result.sort_entries();
            let mut update: std::collections::BTreeSet<BString> = {
                let backing = subset.path_backing();
                subset.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
            };
            sparse.apply(repo, &old, &mut result, &mut update, &mut remove)?;
            Some((result, update))
        }
        None => None,
    };
    // `submodule_from_ce()` under `--recurse-submodules`: `merged_entry()`'s gitlinks
    // are moved by `checkout_entry()` and `deleted_entry()`'s by `unlink_entry()`, through
    // `submodule_move_head()`. What stands at each gitlink is read before anything moves.
    let mut subs = submodule_recursion(repo)?;
    let gitlinks = match &subs {
        Some(subs) => {
            let backing = subset.path_backing();
            subs.gitlinks(&subset, subset.entries().iter().map(|e| e.path_in(backing)))
        }
        None => Vec::new(),
    };
    let updating = unpack_progress(touched.len())?;
    for path in &remove {
        updating.tick();
        unlink_entry_recursing(repo, path.as_bstr(), old.entry_by_path(path.as_bstr()).map(|e| e.mode), subs.as_ref())?;
    }
    // `check_updates()` sets `state.istate = index` — `&o->result`, the index the
    // two-way merge just produced (unpack-trees.c:399), not the paths it is about to
    // write. `o->result` holds `merged_entry()`'s new-tree entry for a path the two
    // trees disagree on — those are `subset`, which takes precedence — and
    // `keep_entry()`'s *index* entry for every other one. A touched path the new tree
    // drops is `deleted_entry()`: absent from the result, so the old index's copy must
    // not stand in for it, which is what removing the touched paths here ensures.
    let mut result_attrs = old.clone();
    result_attrs.remove_entries(|_, path, _| touched.contains(&path.to_owned()));
    // The sparse-checkout loops (unpack-trees.c:2000-2066): every entry the merge produced
    // takes `CE_SKIP_WORKTREE` from the patterns — `mark_new_skip_worktree()` — and
    // `apply_sparse_checkout()` keeps such an entry's file out of the worktree. Without them a
    // switch wrote every changed path outside the cone, and the index lost the bit for it.
    //
    // Outside a sparse checkout neither loop runs: an entry keeps the `CE_SKIP_WORKTREE`
    // `merged_entry()` migrates from the index entry it replaces (unpack-trees.c:2616-2617, or
    // `copy_cache_entry()` when `same()`), and `check_updates()` writes every `CE_UPDATE`
    // entry whatever it carries (:483-498), so the file is checked out and the bit stays.
    let mut written = match &sparse_result {
        Some((result, update)) => {
            let mut written = result.clone();
            written.remove_entries(|_, path, _| !update.contains(path));
            written
        }
        None => {
            super::reset::carry_skip_worktree(&old, &mut subset);
            let mut written = subset.clone();
            for e in written.entries_mut() {
                e.flags.remove(gix::index::entry::Flags::SKIP_WORKTREE);
            }
            written
        }
    };
    if subs.is_some() {
        written.remove_entries(|_, _, e| e.mode == Mode::COMMIT);
    }
    checkout_subset(repo, &mut written, &result_attrs, &should_interrupt, &updating)?;
    if let Some(subs) = subs.as_mut() {
        let wrote_gitmodules = written.entry_by_path(".gitmodules".into()).is_some();
        subs.checkout_gitlinks(&gitlinks, wrote_gitmodules)?;
    }
    updating.stop();

    let untracked_before = super::write_tree::untracked_entry_states(&old);
    // What `unpack_trees()` read, for telling `keep_entry()`'s carried entries from
    // `merged_entry()`'s fresh ones below — needed only when there is a shared half.
    let src = old.split_index().is_some().then(|| old.clone());
    // The index moves with the worktree, one path at a time: the touched entries
    // are replaced by the new tree's, the rest stay exactly as they were.
    let mut index = old;
    index.remove_entries(|_, path, _| touched.contains(&path.to_owned()));
    crate::worktree::carry_written_stat(&written, &mut subset);
    let subset_stats = stats_by_path(&subset);
    {
        let backing = subset.path_backing().to_owned();
        for e in subset.entries() {
            let path = e.path_in(&backing).to_owned();
            let stat = subset_stats
                .get(&path)
                // Only the entry naming the content that was written may take its stat: a stat
                // stamped on an entry naming a different blob says the worktree matches the index
                // when it does not, and `status`, `diff` and `add` all believe it.
                .filter(|(oid, mode, _)| *oid == e.id && *mode == e.mode)
                .map(|(_, _, stat)| *stat)
                .or_else(|| {
                    old_stats
                        .get(&path)
                        .filter(|(oid, mode, _)| *oid == e.id && *mode == e.mode)
                        .map(|(_, _, stat)| *stat)
                })
                .unwrap_or(e.stat);
            index.dangerously_push_entry(stat, e.id, e.flags, e.mode, path.as_ref());
        }
    }
    index.sort_entries();
    // `apply_sparse_checkout()`'s verdict on every entry, and the stat of each file it wrote
    // outside the touched paths.
    if let Some((result, _)) = &sparse_result {
        crate::unpack_sparse::carry_skip_worktree_bits(result, &mut index);
        crate::worktree::carry_written_stat(&written, &mut index);
    }
    // `merged_entry()`'s fresh entries carry no `ce->index` (unpack-trees.c:2567).
    if let Some(src) = &src {
        index.unshare_entries_built_from_trees(src);
    }
    // A sparse directory the switch moved is carried across collapsed, as the new tree's.
    crate::sparse_index::retarget_virtual_sparse_dirs(repo, &mut index, new_tree);
    // `unpack_trees()` ends with `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`
    // (unpack-trees.c:2088-2092), so the index git leaves here carries a cache-tree.
    super::write_tree::invalidate_untracked_changes(untracked_before.as_ref(), &mut index);
    super::write_tree::rebuild_cache_tree(repo, &mut index);
    // `o->internal.result.updated_workdir = 1` (unpack-trees.c:2096), for the
    // `post-index-change` hook.
    crate::index_racy::mark_updated_workdir();
    crate::unpack_sparse::check_updates();
    crate::index_racy::write(repo, &mut index)?;
    // `*o->dst_index = o->internal.result` (unpack-trees.c:2097-2098): the index just written
    // stays `the_repository->index` for `show_local_changes()`.
    crate::held_index::keep_written(index);
    Ok(())
}

/// A tree as `path -> (id, mode)`, through its index representation so nested
/// trees come out as slash-separated paths.
fn flatten_tree(
    repo: &gix::Repository,
    tree: ObjectId,
) -> Result<HashMap<BString, (ObjectId, Mode)>> {
    let index = repo.index_from_tree(&tree)?;
    let backing = index.path_backing();
    Ok(index
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode)))
        .collect())
}

/// `git checkout -f`'s worktree update: git's `reset_tree()`, i.e. a one-tree
/// `unpack_trees` run with `reset = UNPACK_RESET_OVERWRITE_UNTRACKED` and
/// `update = 1`, driven by `oneway_merge`.
///
/// The difference from [`update_worktree_to_tree`] is the whole point of `-f`:
/// every safety check `verify_uptodate()` performs is skipped (`o->reset` returns
/// early from it), so a modified, staged, conflicted or *deleted* worktree file is
/// rewritten from the tree instead of blocking the switch. `oneway_merge` decides
/// per entry: an entry the tree leaves alone is still written when
/// `lstat()` fails or `ie_match_stat()` reports a change, and an entry the tree
/// changes — including a conflicted one, which `same()` never matches — is always
/// written and lands at stage 0.
pub(super) fn reset_worktree_to_tree(repo: &gix::Repository, new_tree: ObjectId) -> Result<()> {
    let should_interrupt = AtomicBool::new(false);

    // A missing index file is an empty index (read-cache.c:2232).
    let old = crate::index_open::or_empty(repo)?;
    let stat_ctx = super::read_tree::StatCtx::new(repo, &old)?;
    // Stage-0 entries only: a conflicted path has no stage-0 entry, so it never
    // matches `same(old, a)` and always ends up rewritten, which is what
    // `oneway_merge` does with a `CE_CONFLICTED` entry.
    let mut old_map: HashMap<BString, (ObjectId, Mode, Stat, super::read_tree::Probe)> =
        HashMap::with_capacity(old.entries().len());
    {
        let backing = old.path_backing();
        for e in old.entries().iter().filter(|e| e.stage_raw() == 0) {
            let path = e.path_in(backing);
            old_map.insert(
                path.to_owned(),
                (e.id, e.mode, e.stat, stat_ctx.probe(repo, e, path)),
            );
        }
    }

    let mut new_index = repo.index_from_tree(&new_tree)?;
    // `o->internal.result.split_index = o->src_index->split_index` (unpack-trees.c:1944-1957):
    // the result stands on the shared half of the index it replaces, except for the entries
    // `merged_entry()` took from the tree, which carry no `ce->index` (:2608-2609).
    new_index.inherit_split_index(&old);
    new_index.unshare_entries_built_from_trees(&old);

    // `merged_entry()` and `deleted_entry()` run `verify_uptodate()` on the entry they
    // replace even under `o->reset`, which only lets an entry without `CE_SKIP_WORKTREE`
    // through unchecked (unpack-trees.c:2235-2239). `reset_tree()` installs no porcelain
    // messages and no `show_all_errors`, so the first refusal is reported as it is met and
    // `unpack_trees()` fails, which `reset_tree()` turns into 128 (builtin/checkout.c:777-789).
    if let Some(path) = super::reset::skip_worktree_refusal(repo, &old, &new_index)? {
        eprintln!("error: Entry '{path}' not uptodate. Cannot merge.");
        return Err(anyhow::Error::new(crate::fatal::Silent(128)));
    }
    // `merged_entry()`'s forced dry run of each submodule the tree moves, with the
    // same plumbing report and 128 (unpack-trees.c:315-333, :2592-2627).
    let mut subs = submodule_recursion(repo)?;
    if let Some(subs) = &subs {
        let protect = !FORCE.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(path) = subs.oneway_reset_refusal(&old, &new_index, protect)? {
            eprintln!("error: Submodule '{path}' cannot checkout new HEAD.");
            return Err(anyhow::Error::new(crate::fatal::Silent(128)));
        }
    }
    // `reset_tree()` installs no porcelain messages, and `-f` is `UNPACK_RESET_OVERWRITE_UNTRACKED`
    // with `preserve_ignored` clear (builtin/checkout.c:763-767).
    let sparse = crate::unpack_sparse::SparseCheckout::begin(
        repo,
        true,
        crate::unpack_sparse::Opts {
            overwrite_untracked: FORCE.load(std::sync::atomic::Ordering::Relaxed),
            reset: true,
            preserve_ignored: reset_preserves_ignored(),
            ..Default::default()
        },
    );
    // `--discard-changes` without `-f` is `UNPACK_RESET_PROTECT_UNTRACKED`
    // (builtin/checkout.c:765-766): `oneway_merge()` hands a path the index does not
    // hold to `merged_entry()` with no `old`, whose `verify_absent(merge,
    // ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN, o)` (unpack-trees.c:2538-2541) refuses a
    // file in its way. `reset_tree()` installs no porcelain messages and no
    // `show_all_errors`, so `add_rejected_path()` reports the first refusal through
    // `error()` and `unpack_trees()` fails, which `reset_tree()` turns into 128
    // (:779-792). In a sparse checkout `CE_NEW_SKIP_WORKTREE` makes `verify_absent()`
    // return at once and the sparse loops above check the entry instead.
    if sparse.is_none() && !FORCE.load(std::sync::atomic::Ordering::Relaxed) {
        let tracked: HashSet<BString> = {
            let backing = old.path_backing();
            old.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
        };
        // `preserve_ignored = !o->force && !o->overwrite_ignore` (:767): unless
        // `--no-overwrite-ignore` cleared it the standard excludes are consulted.
        let mut excludes = match reset_preserves_ignored() {
            true => None,
            false => repo
                .excludes(&old, None, gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped)
                .ok(),
        };
        let backing = new_index.path_backing();
        for e in new_index.entries() {
            let path = e.path_in(backing);
            if tracked.contains(path) {
                continue;
            }
            if let Some(message) = protect_untracked_refusal(repo, &old, &tracked, &mut excludes, path, e.mode) {
                eprintln!("error: {message}");
                return Err(anyhow::Error::new(crate::fatal::Silent(128)));
            }
        }
    }

    // What actually gets written: everything the tree changes, plus every
    // carried-forward entry whose worktree file is missing or stat-dirty. A kept entry
    // with `CE_SKIP_WORKTREE` is never rewritten: `oneway_merge()` asks `!ce_skip_worktree(old)`
    // before it looks at the file (unpack-trees.c:3036-3042).
    let mut subset = repo.index_from_tree(&new_tree)?;
    subset.remove_entries(|_, path, entry| match old_map.get(&path.to_owned()) {
        Some((oid, mode, _, probe)) => {
            *oid == entry.id
                && *mode == entry.mode
                && (*probe == super::read_tree::Probe::Uptodate
                    || old.entry_by_path(path).is_some_and(|e| e.flags.contains(Flags::SKIP_WORKTREE)))
        }
        None => false,
    });
    // Paths the tree drops: `deleted_entry()` removes them from the worktree too
    // (`verify_uptodate` is a no-op under `--reset`). `check_updates()` runs its
    // `CE_WT_REMOVE` loop *before* the checkout loop (unpack-trees.c:443-481), and the
    // order shows: with `GIT_ATTR_CHECKOUT` the worktree's `.gitattributes` is the
    // fallback when the result index has none (attr.c:784-787), so one the target tree
    // drops must be off the disk before any file is written through it.
    let new_paths: HashSet<BString> = {
        let backing = new_index.path_backing();
        new_index
            .entries()
            .iter()
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };
    let dropped = {
        let backing = old.path_backing();
        old.entries().iter().filter(|e| !new_paths.contains(&e.path_in(backing).to_owned())).count()
    };
    // The sparse loops run over the whole result before `check_updates()` (unpack-trees.c:
    // 2035-2075): `keep_entry()`'s entries carry the source entry's stat into them, and what
    // they leave in `update` and `remove` is what is written and unlinked.
    let sparse_result = match &sparse {
        Some(sparse) => {
            let mut result = repo.index_from_tree(&new_tree)?;
            {
                let backing = result.path_backing().to_owned();
                for e in result.entries_mut() {
                    if let Some((oid, mode, stat, _)) = old_map.get(e.path_in(&backing)) {
                        if *oid == e.id && *mode == e.mode {
                            e.stat = *stat;
                        }
                    }
                }
            }
            let mut update: std::collections::BTreeSet<BString> = {
                let backing = subset.path_backing();
                subset.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
            };
            let mut remove: std::collections::BTreeSet<BString> = {
                let backing = old.path_backing();
                old.entries()
                    .iter()
                    .map(|e| e.path_in(backing).to_owned())
                    .filter(|p| !new_paths.contains(p))
                    .collect()
            };
            sparse.apply(repo, &old, &mut result, &mut update, &mut remove)?;
            subset = result.clone();
            subset.remove_entries(|_, path, _| !update.contains(path));
            Some((result, remove))
        }
        None => None,
    };
    // Under `--recurse-submodules` every gitlink of the result is `CE_UPDATE`: a kept one
    // because `verify_uptodate()` passes it under `o->reset` (unpack-trees.c:3045-3047),
    // a moved one as `merged_entry()` leaves it. `checkout_entry()` then moves each
    // submodule, forced, onto its commit (entry.c:517-535).
    let gitlinks = match &subs {
        Some(subs) => {
            let backing = new_index.path_backing();
            let gitlinks = subs.gitlinks(&new_index, new_index.entries().iter().map(|e| e.path_in(backing)));
            subset.remove_entries(|_, _, e| e.mode == Mode::COMMIT);
            gitlinks
        }
        None => Vec::new(),
    };
    let updating = match &sparse_result {
        Some((_, remove)) => unpack_progress(subset.entries().len() + remove.len())?,
        None => unpack_progress(subset.entries().len() + dropped)?,
    };
    match &sparse_result {
        Some((_, remove)) => {
            for path in remove {
                updating.tick();
                let mode = old.entry_by_path(path.as_bstr()).map(|e| e.mode);
                unlink_entry_recursing(repo, path.as_bstr(), mode, subs.as_ref())?;
            }
        }
        None => {
            let backing = old.path_backing();
            for e in old.entries() {
                let path = e.path_in(backing);
                if !new_paths.contains(&path.to_owned()) {
                    updating.tick();
                    unlink_entry_recursing(repo, path, Some(e.mode), subs.as_ref())?;
                }
            }
        }
    }

    // `reset_tree()` (builtin/checkout.c:754-790) leaves `skip_sparse_checkout`
    // clear, so `unpack_trees()` keeps the sparse checkout's `CE_SKIP_WORKTREE`
    // on the result — the same carry `reset --hard` makes. Carried before the
    // checkout, because the worktree writer skips a `SKIP_WORKTREE` entry: without
    // it `checkout -f` materialised every path outside the cone and dropped the
    // bits from the index. Outside a sparse checkout `o->skip_sparse_checkout` is set
    // (unpack-trees.c:1931-1932) and `check_updates()` writes every `CE_UPDATE` entry the
    // merge left, `CE_SKIP_WORKTREE` or not (:483-498), so the bit rides on the index only.
    super::reset::carry_skip_worktree(&old, &mut new_index);
    if let Some((result, _)) = &sparse_result {
        crate::unpack_sparse::carry_skip_worktree_bits(result, &mut new_index);
    }

    // `oneway_merge()` builds `o->result` out of the tree alone, so the index
    // `check_updates()` reads attributes from is the new tree's (unpack-trees.c:399).
    let mut errs = checkout_subset(repo, &mut subset, &new_index, &should_interrupt, &updating)?;
    if let Some(subs) = subs.as_mut() {
        let wrote_gitmodules = subset.entry_by_path(".gitmodules".into()).is_some();
        errs |= subs.checkout_gitlinks(&gitlinks, wrote_gitmodules)?;
    }
    // `reset_tree()`'s `case -2: *writeout_error = 1;` (builtin/checkout.c:780-789).
    if errs {
        WRITEOUT_ERROR.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    updating.stop();

    // "Take the stat information from stage0, take the data from stage1": an entry
    // that was not rewritten keeps the stat cache it already had.
    let subset_stats = stats_by_path(&subset);
    {
        let backing = new_index.path_backing().to_owned();
        for e in new_index.entries_mut() {
            let path = e.path_in(&backing).to_owned();
            if let Some((_, _, stat)) =
                subset_stats.get(&path).filter(|(oid, mode, _)| *oid == e.id && *mode == e.mode)
            {
                e.stat = *stat;
                // `fill_stat_cache_info()` (read-cache.c:193-204) marks what it records.
                e.flags.insert(crate::default_config::written_entry_flags(e.mode));
            } else if let Some((oid, mode, stat, _)) = old_map.get(&path) {
                if *oid == e.id && *mode == e.mode {
                    e.stat = *stat;
                }
            }
        }
    }
    // `o->internal.result.version = o->src_index->version` (unpack-trees.c:1940): an index read
    // off disk is rewritten in the version it had, whatever `index.version` says.
    if !old.version_is_unset() {
        new_index.set_version(old.version());
    }
    // `unpack_trees()` ends with `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`
    // (unpack-trees.c:2088-2092), so the index git leaves here carries a cache-tree.
    super::write_tree::carry_untracked_cache(&old, &mut new_index);
    super::write_tree::rebuild_cache_tree(repo, &mut new_index);
    // `o->internal.result.updated_workdir = 1` (unpack-trees.c:2096), for the
    // `post-index-change` hook.
    crate::index_racy::mark_updated_workdir();
    crate::unpack_sparse::check_updates();
    crate::index_racy::write(repo, &mut new_index)?;
    // The in-progress merge, cherry-pick or revert this abandons is dropped by
    // `update_refs_for_switch()`, after the transition message — not here, where
    // it ran silently and ahead of that message for forced switches only.
    Ok(())
}

/// git's `show_local_changes()`: the `diff-index --name-status` listing a
/// non-forced checkout prints to **stdout** when it does not discard changes.
///
/// `rev` is what git passes as the diff's left side — `new_branch_info->commit`,
/// the commit being switched *to*, not `HEAD`. It runs from `merge_working_tree()`,
/// before `update_refs_for_switch()` moves `HEAD`, so diffing against `HEAD`
/// would name every path the two branches disagree about on top of the local
/// changes it is meant to list.
pub(super) fn show_local_changes(rev: &str, quiet: bool) -> Result<()> {
    // It runs at the tail of `merge_working_tree()`, after the index is written; a switch
    // that moved nothing still writes the index its refresh changed. `run_diff_index()`
    // then diffs that in-memory index, not one read back from disk (builtin/checkout.c:930-931).
    mark_held_switch_result();
    let in_memory = crate::held_index::flush_and_take_in_memory()?;
    if quiet {
        return Ok(());
    }
    let args = ["--name-status".to_string(), rev.to_string()];
    // git hands `show_local_changes()` the object it already resolved
    // (`add_pending_object(&rev, head, NULL)`), so no name is looked up a second
    // time. Reaching it through `diff-index`'s argument parsing would re-run
    // `get_oid()` on the same operand and repeat its ambiguity warning, which
    // stock prints exactly once per operand.
    let _quiet_ambiguity = crate::objname::AmbiguityWarnings::off();
    match in_memory {
        Some(index) => super::diff_index::diff_index_in_memory(&args, index)?,
        None => super::diff_index::diff_index(&args)?,
    };
    Ok(())
}

/// Check out the entries currently held in `index` into the worktree, overwriting
/// existing files (filters, mode and symlink handling applied by gitoxide). An entry
/// that cannot be written is reported and the rest still go out, as the
/// `errs |= checkout_entry(...)` loops do (unpack-trees.c:483-498,
/// builtin/checkout.c:465-491); returns that `errs`.
fn checkout_subset(
    repo: &gix::Repository,
    index: &mut gix::index::File,
    attr_source: &gix::index::State,
    should_interrupt: &AtomicBool,
    updating: &crate::worktree::UpdatingFiles,
) -> Result<bool> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("bare repository has no worktree to update"))?
        .to_owned();
    // `git_attr_set_direction(GIT_ATTR_CHECKOUT)` (unpack-trees.c:438), which
    // `read_attr()` (attr.c:784-787) reads as "the index first, the worktree file
    // only when the index has none":
    //
    // ```c
    // if (direction == GIT_ATTR_CHECKOUT) {
    //         res = read_attr_from_index(istate, path, flags);
    //         if (!res)
    //                 res = read_attr_from_file(path, flags);
    // ```
    //
    // `Source::IdMapping` alone is `GIT_ATTR_INDEX`, which is the direction
    // `check-attr` and `archive` set, not the one a checkout runs under.
    let mut opts = repo
        .checkout_options(gix::worktree::stack::state::attributes::Source::IdMappingThenWorktree)?;
    opts.destination_is_initially_empty = false;
    opts.overwrite_existing = true;
    opts.keep_going_on_write_error = true;
    opts.on_entry = updating.hook();
    let odb = repo.objects.clone().into_arc()?;
    // `state->istate` is the whole index, never the paths being written, so the
    // attribute files of `attr_source` ride along — see
    // [`crate::worktree::checkout_subset_with_attributes`].
    let errors = crate::worktree::checkout_subset_with_attributes(
        index,
        attr_source,
        workdir.as_path(),
        odb,
        &gix::progress::Discard,
        &gix::progress::Discard,
        should_interrupt,
        opts,
    )?;
    Ok(crate::worktree::report_write_errors(&errors))
}

/// `checkout_worktree()`'s loop over the matched entries (builtin/checkout.c:465-491):
/// every entry of `subset` is written and every path of `remove` unlinked, in index
/// (path) order, the writes between two removals going out as one batch. Returns the
/// written entries' fresh stats, as [`stats_by_path`] would over `subset`.
///
/// A removal is `unlink_entry()`, whose `schedule_dir_for_removal()` lets
/// `remove_scheduled_dirs()` take a directory the removal emptied.
///
/// Under `--recurse-submodules` a gitlink that `.gitmodules` names is moved to its commit
/// (`checkout_entry_ca()`, entry.c:517-535) and a removed one is moved to nothing
/// (`unlink_entry()`, entry.c:595-608). The second value is `errs`.
///
/// `removed_gitlinks` names the paths of `remove` that were gitlinks.
pub(super) fn checkout_interleaved(
    repo: &gix::Repository,
    subset: &mut gix::index::File,
    remove: &[BString],
    removed_gitlinks: &HashSet<BString>,
    attr_source: &gix::index::State,
    should_interrupt: &AtomicBool,
) -> Result<(HashMap<BString, (ObjectId, Mode, Stat)>, bool)> {
    let off = crate::worktree::UpdatingFiles::off();
    let mut subs = submodule_recursion(repo)?;
    let gitlinks = match &subs {
        Some(subs) => {
            let backing = subset.path_backing();
            subs.gitlinks(subset, subset.entries().iter().map(|e| e.path_in(backing)))
        }
        None => Vec::new(),
    };
    // A moved submodule's entry keeps the stat data it had: `checkout_entry_ca()` returns
    // ahead of `write_entry()`'s `update_ce_after_write()`.
    let moved: Vec<(BString, (ObjectId, Mode, Stat))> = gitlinks
        .iter()
        .map(|g| {
            let stat = attr_source
                .entry_by_path(g.path.as_bstr())
                .filter(|e| e.id == g.id && e.mode == Mode::COMMIT)
                .map_or_else(Stat::default, |e| e.stat);
            (g.path.clone(), (g.id, Mode::COMMIT, stat))
        })
        .collect();
    if !gitlinks.is_empty() {
        subset.remove_entries(|_, _, e| e.mode == Mode::COMMIT);
    }
    let mut errs = false;
    if remove.is_empty() {
        errs |= checkout_subset(repo, subset, attr_source, should_interrupt, &off)?;
        if let Some(subs) = subs.as_mut() {
            errs |= subs.checkout_gitlinks(&gitlinks, false)?;
        }
        let mut fresh = stats_by_path(subset);
        fresh.extend(moved);
        return Ok((fresh, errs));
    }
    let writes: Vec<BString> = {
        let backing = subset.path_backing();
        subset.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
    };
    let mut removals: Vec<&BString> = remove.iter().collect();
    removals.sort();
    let mut fresh = HashMap::with_capacity(writes.len());
    let mut write_batch = |batch: &[BString], fresh: &mut HashMap<_, _>| -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let keep: HashSet<&BString> = batch.iter().collect();
        let mut part = subset.clone();
        part.remove_entries(|_, path, _| !keep.contains(&path.to_owned()));
        errs |= checkout_subset(repo, &mut part, attr_source, should_interrupt, &off)?;
        fresh.extend(stats_by_path(&part));
        Ok(())
    };
    let mut next_write = 0;
    for path in removals {
        let end = next_write + writes[next_write..].partition_point(|w| w < path);
        write_batch(&writes[next_write..end], &mut fresh)?;
        next_write = end;
        let mode = removed_gitlinks.contains(path).then_some(Mode::COMMIT);
        unlink_entry_recursing(repo, BStr::new(path), mode, subs.as_ref())?;
    }
    write_batch(&writes[next_write..], &mut fresh)?;
    if let Some(subs) = subs.as_mut() {
        errs |= subs.checkout_gitlinks(&gitlinks, false)?;
    }
    fresh.extend(moved);
    Ok((fresh, errs))
}

/// Those of `paths` that `index` holds as gitlinks.
pub(super) fn gitlinks_among<'a>(
    index: &gix::index::State,
    paths: impl IntoIterator<Item = &'a BString>,
) -> HashSet<BString> {
    paths
        .into_iter()
        .filter(|path| index.entry_by_path(path.as_bstr()).is_some_and(|e| e.mode == Mode::COMMIT))
        .cloned()
        .collect()
}

/// `unlink_entry()`'s removal (entry.c:200-203, unpack-trees.c:350-374): `remove_or_warn()`
/// rmdirs a gitlink and unlinks anything else, `warn_if_unremovable()` (wrapper.c:518-527)
/// reports a failure other than `ENOENT`, and only a removal that worked goes on to
/// `schedule_dir_for_removal()`. A submodule directory that still holds its checkout is
/// therefore `warning: unable to rmdir '<path>': Directory not empty` and stays.
pub(super) fn unlink_entry(repo: &gix::Repository, path: &BStr, mode: Option<Mode>) {
    let _ = unlink_entry_recursing(repo, path, mode, None);
}

/// [`unlink_entry`] whole (entry.c:594-607): under `--recurse-submodules` a gitlink
/// naming a submodule is first moved to nothing,
/// `submodule_move_head(ce->name, super_prefix, "HEAD", NULL, SUBMODULE_MOVE_HEAD_FORCE)`,
/// which empties the directory the `rmdir` then takes.
pub(super) fn unlink_entry_recursing(
    repo: &gix::Repository,
    path: &BStr,
    mode: Option<Mode>,
    subs: Option<&super::submodule_move::Recursion>,
) -> Result<()> {
    let Some(full) = repo.workdir_path(path) else {
        return Ok(());
    };
    if let (Some(subs), Some(Mode::COMMIT)) = (subs, mode) {
        subs.unlink_entry(path)?;
    }
    if repo.workdir().is_some_and(|workdir| crate::worktree::has_no_real_parent(workdir, path)) {
        return Ok(());
    }
    let (op, removed) = if mode == Some(Mode::COMMIT) {
        ("rmdir", std::fs::remove_dir(&full))
    } else {
        ("unlink", std::fs::remove_file(&full))
    };
    if let Err(err) = removed {
        if err.kind() != std::io::ErrorKind::NotFound {
            eprintln!("warning: unable to {op} '{path}': {}", crate::external::strerror(&err));
            return Ok(());
        }
    }
    if let Some(workdir) = repo.workdir() {
        crate::worktree::prune_empty_dirs(workdir, &full);
    }
    Ok(())
}

/// Set `HEAD` to point symbolically at `branch` (attached), logging the move.
///
/// `from`/`to` are the object ids `HEAD` resolved to before and after; they exist
/// only for [`record_head_move`], which repairs the `.git/logs/HEAD` line the
/// vendored `gix-ref` cannot write correctly for a symbolic-target update.
fn set_head_symbolic(
    repo: &gix::Repository,
    branch: FullName,
    message: &str,
    from: Option<ObjectId>,
    to: Option<ObjectId>,
) -> Result<()> {
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            expected: PreviousValue::Any,
            new: Target::Symbolic(branch),
        },
        name: "HEAD"
            .try_into()
            .map_err(|e| anyhow!("invalid ref name HEAD: {e}"))?,
        deref: false,
    })?;
    append_head_log(repo, from, to, message);
    Ok(())
}

/// Make the last `.git/logs/HEAD` entry the one `refs_update_ref`/
/// `refs_update_symref` would have written for this move.
///
/// Two things the vendored `gix-ref` gets wrong for a `HEAD` update made with
/// `deref: false`, both visible in `git reflog`:
///
///  * a **symbolic** new target drops the reflog entry entirely
///    (`gix-ref/src/store/file/transaction/commit.rs`), so no line is written;
///  * `PreviousValue::Any` leaves the *old* field as the null id even when `HEAD`
///    resolved to a commit, because the previous value is a symref it does not
///    peel.
///
/// Rewriting the trailing line — or appending it when none was written — is
/// confined to the entry this command just made: the line is only replaced when
/// its message is the one passed in.
pub(super) fn record_head_move(
    repo: &gix::Repository,
    from: Option<ObjectId>,
    to: Option<ObjectId>,
    message: &str,
) {
    write_head_log(repo, from, to, message, true);
}

/// [`record_head_move`] without the replace-the-identical-tail rule, for the callers
/// that legitimately log the same message twice — a branch rename mirrors both the
/// removal and the creation of the branch `HEAD` points at.
pub(super) fn append_head_log(
    repo: &gix::Repository,
    from: Option<ObjectId>,
    to: Option<ObjectId>,
    message: &str,
) {
    write_head_log(repo, from, to, message, false);
}

fn write_head_log(
    repo: &gix::Repository,
    from: Option<ObjectId>,
    to: Option<ObjectId>,
    message: &str,
    dedup: bool,
) {
    if crate::refstore::is_reftable(repo) {
        reftable_head_log(repo, from, to, message);
        return;
    }
    // `log_all_ref_updates` is on by default for a repository with a worktree,
    // and git creates `logs/HEAD` on the first update there.
    let path = repo.git_dir().join("logs").join("HEAD");
    if !path.exists()
        && (repo.workdir().is_none()
            || repo.config_snapshot().boolean("core.logAllRefUpdates") == Some(false))
    {
        return;
    }
    let null = ObjectId::null(repo.object_hash());
    let now = gix::date::Time::now_local_or_utc().format_or_unix(gix::date::time::Format::Raw);
    let sig = match repo.committer() {
        Some(Ok(sig)) => sig,
        _ => gix::actor::SignatureRef {
            name: b"zvcs".as_bstr(),
            email: b"zvcs@localhost".as_bstr(),
            time: &now,
        },
    };
    // A `NULL` reflog message — `update_ref(NULL, "HEAD", …)`, which is how
    // `submodule_move_head()` detaches a submodule — writes no tab either, so the
    // line ends at the timestamp. `log_ref_write_fd()` (refs/files-backend.c:1770)
    // appends `"\t%s"` only for a message it was given.
    let tail = if message.is_empty() {
        String::new()
    } else {
        format!("\t{message}")
    };
    let line = format!(
        "{} {} {} <{}> {}{}\n",
        from.unwrap_or(null),
        to.unwrap_or(null),
        sig.name,
        sig.email,
        sig.time,
        tail
    );

    let mut body = std::fs::read_to_string(&path).unwrap_or_default();
    let tail_is_ours = dedup
        && body
            .lines()
            .next_back()
            .is_some_and(|last| last.ends_with(&format!("\t{message}")));
    if tail_is_ours {
        let cut = body.trim_end_matches('\n').rfind('\n').map_or(0, |i| i + 1);
        body.truncate(cut);
    }
    body.push_str(&line);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, body);
}

/// [`write_head_log`] in a reftable repository. The store logs every `HEAD`
/// update it makes itself, as git's reftable backend does
/// (`write_transaction_table()`, refs/reftable-backend.c:1463-1664), so the
/// entry this helper describes is usually there already: the newest `HEAD`
/// entry with the same ids and message. Only when the caller moved nothing
/// through the store — `reset: moving to HEAD` re-logging the commit `HEAD`
/// is already on — is the entry added, as git's `refs_update_ref()` of `HEAD`
/// to its own value adds it: a log-only update of `HEAD`, whose old value the
/// store reads as the commit `HEAD` resolves to.
fn reftable_head_log(repo: &gix::Repository, from: Option<ObjectId>, to: Option<ObjectId>, message: &str) {
    let null = ObjectId::null(repo.object_hash());
    let (from, to) = (from.unwrap_or(null), to.unwrap_or(null));
    let mut logged = false;
    let _ = crate::refstore::for_each_reflog_entry(repo, "HEAD", true, |entry| {
        logged = entry.old_oid == from && entry.new_oid == to && entry.message.trim_end_with(|c| c == '\n') == message.as_bytes();
        std::ops::ControlFlow::Break(())
    });
    if logged || to.is_null() {
        return;
    }
    let Ok(name) = FullName::try_from("HEAD") else { return };
    let _ = repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::Only,
                force_create_reflog: false,
                message: message.into(),
            },
            expected: PreviousValue::Any,
            new: Target::Object(to),
        },
        name,
        deref: false,
    });
}

/// Detach `HEAD` at object `id`, logging the move.
///
/// ```c
/// if (!(update->flags & REF_FORCE_CREATE_REFLOG) &&
///     oideq(&lock->old_oid, &update->new_oid)) {
///         /*
///          * The reference already has the desired
///          * value, so we don't need to write it.
///          */
/// } else if (write_ref_to_lockfile(...)) {
///         …
///         update->flags |= REF_NEEDS_COMMIT;
/// }
/// ```
///
/// (`lock_ref_for_update()`, refs/files-backend.c.) An update that writes the
/// value the reference already holds is dropped whole: the ref file is not
/// rewritten and — because the reflog is appended from the same
/// `REF_NEEDS_COMMIT` path — **no reflog line is written either**. So
/// `git checkout <hex>` while `HEAD` is already detached at that object leaves
/// `logs/HEAD` untouched, where writing an entry would record a move that did not
/// happen and renumber every older `HEAD@{n}`.
///
/// The comparison is against the ref's *own* value, so this can only fire on an
/// already-detached `HEAD`: an attached one holds `ref: refs/heads/<name>`, which
/// is never equal to an object id, and detaching it is a real update.
///
/// `git bisect` is where it is load-bearing — `bisect_replay` runs
/// `bisect_auto_next()` once for its `start` line and once more at the end, so
/// the same commit is checked out twice in a row.
pub(super) fn set_head_detached(
    repo: &gix::Repository,
    id: ObjectId,
    message: &str,
    from: Option<ObjectId>,
) -> Result<()> {
    let unchanged = matches!(
        repo.head(),
        Ok(head) if head.is_detached() && head.id().map(|i| i.detach()) == Some(id)
    );
    if unchanged {
        return Ok(());
    }
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            expected: PreviousValue::Any,
            new: Target::Object(id),
        },
        name: "HEAD"
            .try_into()
            .map_err(|e| anyhow!("invalid ref name HEAD: {e}"))?,
        deref: false,
    })?;
    record_head_move(repo, from, Some(id), message);
    Ok(())
}

/// Human label for the current `HEAD` used in reflog "moving from …" messages.
///
/// `update_refs_for_switch()`:
///
/// ```c
/// old_desc = old_branch_info->name;
/// if (!old_desc && old_branch_info->commit)
///         old_desc = oid_to_hex(&old_branch_info->commit->object.oid);
/// ```
///
/// so a detached `HEAD` contributes the **full** id, not the abbreviation the
/// `Previous HEAD position was …` line carries.
fn head_label(repo: &gix::Repository, head: &gix::Head<'_>) -> String {
    // ```c
    // old_branch_info.path = refs_resolve_refdup(…, "HEAD", 0, &rev, &flag);
    // if (old_branch_info.path)
    //         old_branch_info.commit = lookup_commit_reference_gently(r, &rev, 1);
    // if (!(flag & REF_ISSYMREF))
    //         FREE_AND_NULL(old_branch_info.path);
    // if (old_branch_info.path) {
    //         const char *const prefix = "refs/heads/";
    //         const char *p;
    //         if (skip_prefix(old_branch_info.path, prefix, &p))
    //                 old_branch_info.name = xstrdup(p);
    // }
    // …
    // old_desc = old_branch_info->name;
    // if (!old_desc && old_branch_info->commit)
    //         old_desc = oid_to_hex(&old_branch_info->commit->object.oid);
    // strbuf_addf(&msg, "checkout: moving from %s to %s",
    //             old_desc ? old_desc : "(invalid)", new_branch_info->name);
    // ```
    // (builtin/checkout.c:1172-1185, 994-1000.) Three shapes, all measured
    // against git 2.55.0:
    //
    //   * `HEAD` symbolic under `refs/heads/` → the short branch name.
    //   * anything else that still peels to a commit — a detached `HEAD`, or a
    //     symref to `refs/tags/…`/`refs/foo/bar` — → the **peeled commit's** full
    //     hex. Not the name, and not `HEAD`'s raw target: detaching at an
    //     annotated tag's own id records the commit the tag points at.
    //   * `HEAD` peeling to no commit at all — a detached `HEAD` holding a blob's
    //     id, or an id this repository does not have → `(invalid)`.
    if let Some(name) = head.referent_name() {
        if let Some(short) = name.as_bstr().strip_prefix(b"refs/heads/") {
            return short.to_str_lossy().into_owned();
        }
    }
    match peeled_head_commit(repo, head) {
        Some(id) => id.to_string(),
        None => "(invalid)".to_string(),
    }
}

/// The tree the two-way merge starts from:
/// `old_commit_oid = old_branch_info->commit ? &…->object.oid : the_hash_algo->empty_tree;`
/// (builtin/checkout.c:904-906).
///
/// A `HEAD` that peels to no commit is the **empty tree**, not an error — the
/// same "gently" rule as [`peeled_head_commit`]. `head_tree_id_or_empty()` only
/// forgives an *unborn* `HEAD`, so a detached `HEAD` holding a blob's id or an
/// id this repository lacks reached the caller as a gix type error and stopped
/// the checkout that was the way out of it.
fn head_tree_or_empty(repo: &gix::Repository) -> Result<ObjectId> {
    let head = repo.head()?;
    Ok(match peeled_head_commit(repo, &head) {
        Some(id) => repo.find_object(id)?.peel_to_commit()?.tree_id()?.detach(),
        None => repo.empty_tree().id().detach(),
    })
}

/// `lookup_commit_reference_gently(the_repository, &rev, 1)` on whatever `HEAD`
/// resolves to: the commit it peels to, or `None` — never an error.
///
/// Everything `git checkout` reads out of the old `HEAD` goes through this
/// "gently" lookup, which is why stock can switch *away* from a `HEAD` holding a
/// blob's id or an id the object database does not have. Peeling strictly
/// instead turns that recoverable state into a wall the user cannot get past.
fn peeled_head_commit(repo: &gix::Repository, head: &gix::Head<'_>) -> Option<ObjectId> {
    let id = head.id()?;
    Some(repo.find_object(id).ok()?.peel_to_commit().ok()?.id)
}

/// Abbreviated hash + commit summary for `HEAD is now at …` / `Previous HEAD …`.
fn describe(repo: &gix::Repository, id: ObjectId) -> Result<(String, String)> {
    let abbrev = id.attach(repo).shorten_or_id().to_string();
    let commit = repo.find_object(id)?.peel_to_commit()?;
    let summary = commit.message()?.summary().into_owned().to_string();
    Ok((abbrev, summary))
}

// --- Pathspec / index helpers ----------------------------------------------

/// `report_path_error()` (dir.c:642-680) as `checkout_paths()` reaches it, which then
/// returns 1 (builtin/checkout.c:642-643): every element that matched nothing is named,
/// not just the first, and an exclusion is among them when no name matched positively.
/// `hit(si)` answers for each positive element, `any_name` whether `ce_path_match()` was
/// offered any entry at all (what the `.` item an all-exclusion pathspec gains matches).
fn report_unmatched(paths: &[&str], hit: impl Fn(usize) -> bool, any_name: bool) -> Option<ExitCode> {
    let unmatched = crate::pathspec::report_path_error_items(paths, hit, any_name);
    for item in &unmatched {
        let spec = item.map_or(".", |si| paths[si]);
        eprintln!("error: pathspec '{spec}' did not match any file(s) known to git");
    }
    (!unmatched.is_empty()).then(|| ExitCode::from(1))
}

/// The `-- <pathspec>…` list, parsed by `parse_pathspec()`'s gate and then by the
/// engine the rest of the binary matches with.
///
/// `cmd_checkout()` parses its pathspec with `parse_pathspec(&opts->pathspec, 0,
/// …)` (builtin/checkout.c:2016-2018) — a mask of `0`, so every magic keyword is
/// accepted — and this verb honoured none of it: the whole element, `:(literal)`
/// and `:(bogus)` alike, was taken as a literal path and reported as
/// `error: pathspec '…' did not match any file(s) known to git` at exit 1, where
/// a malformed one is `fatal:` at 128 and a well-formed one selects files.
struct Specs {
    /// Every element as one set, which is the only form in which an exclusion
    /// means anything: `:(exclude)`/`:!` subtracts from what the positive
    /// elements select, so "does any single element match" is the wrong
    /// question to ask of the list.
    set: super::log::PathspecMatcher,
    /// One matcher per element, for `report_path_error()`'s per-element "did
    /// this one match anything" bookkeeping (dir.c:640-673). `None` for an
    /// exclusion, which `do_match_pathspec()` marks seen once any name matched
    /// positively (dir.c:557-563); [`report_unmatched`] decides that.
    per_element: Vec<Option<super::log::PathspecMatcher>>,
}

impl Specs {
    /// Parse `specs` for `repo`, raising `parse_pathspec()`'s `die()`s first.
    ///
    /// The elements are handed to the engine *raw*: it applies the repository
    /// prefix itself, so a spec pre-resolved against the prefix would have it
    /// applied twice and match nothing from a subdirectory.
    fn new(repo: &gix::Repository, specs: &[&str]) -> Result<Self> {
        if let Some(msg) = crate::pathspec::parse_pathspec_fatal(repo, specs) {
            crate::git_fatal!("{msg}");
        }
        let set = super::log::PathspecMatcher::new(repo, specs)?;
        let mut per_element = Vec::with_capacity(specs.len());
        for spec in specs {
            per_element.push(match super::ls_files::is_exclude_pathspec(spec) {
                true => None,
                false => {
                    Some(super::log::PathspecMatcher::new(repo, std::slice::from_ref(spec))?)
                }
            });
        }
        Ok(Self { set, per_element })
    }

    /// Whether the set selects this repo-root-relative path.
    fn matches(&self, path: &[u8]) -> bool {
        self.set.matches(path)
    }
}

/// The entries of `index` matching any pathspec, plus a per-spec "did it match
/// anything" flag. This never fails, so callers that must
/// consider several indexes (e.g. no-overlay's tree ∪ index) can decide the
/// "did not match" error against their own union.
fn matches_in(index: &gix::index::File, norm: &Specs) -> (Vec<BString>, Vec<bool>) {
    matches_in_excluding(index, norm, &HashSet::new())
}

/// [`matches_in`] over the entries that are not in `exclude`. `norm` is the
/// pathspec set already put through [`normalize_specs`] — normalised once, not
/// per entry, because this is O(entries x specs).
fn matches_in_excluding(
    index: &gix::index::File,
    norm: &Specs,
    exclude: &HashSet<BString>,
) -> (Vec<BString>, Vec<bool>) {
    let mut matched: Vec<BString> = Vec::new();
    let mut seen: HashSet<BString> = HashSet::new();
    // An exclusion has no matcher of its own: [`report_unmatched`] judges it
    // from the positive elements, so its flag is never read.
    let mut hit: Vec<bool> = norm.per_element.iter().map(Option::is_none).collect();

    let backing = index.path_backing();
    for e in index.entries() {
        // `PS_IGNORE_SKIP_WORKTREE`: `mark_ce_for_checkout_*()` (builtin/checkout.c:392, :426)
        // returns before matching for an entry the sparse-checkout definition keeps out of the
        // worktree, so such a path cannot satisfy a pathspec — naming one is git's
        // `did not match any file(s) known to git`, not a checkout of a file that should not be
        // there. `--ignore-skip-worktree-bits` is the caller's way past that, and it filters the
        // index before calling here.
        let path = e.path_in(backing);
        if !exclude.is_empty() && exclude.contains(&path.to_owned()) {
            continue;
        }
        let bytes: &[u8] = path.as_ref();
        // What is *selected* is the set's answer, so an exclusion subtracts
        // here; what is *reported* is each element's own answer, so an element
        // that only ever matched a path another element excluded still counts
        // as having matched.
        if norm.matches(bytes) {
            let owned = path.to_owned();
            if seen.insert(owned.clone()) {
                matched.push(owned);
            }
        }
        for (si, spec) in norm.per_element.iter().enumerate() {
            if !hit[si] && spec.as_ref().is_some_and(|spec| spec.matches(bytes)) {
                hit[si] = true;
            }
        }
    }
    (matched, hit)
}

/// Reduce `index` to only the entries whose path is in `keep`.
fn keep_only(index: &mut gix::index::File, keep: &[BString]) {
    index.remove_entries(|_, path, _| !keep.iter().any(|k| BStr::new(k) == path));
}

/// Map path → (id, mode, stat) for every entry of `index` (post-checkout stats).
fn stats_by_path(index: &gix::index::File) -> HashMap<BString, (ObjectId, Mode, Stat)> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode, e.stat)))
        .collect()
}

/// `report_tracking()`: the ahead/behind summary for the branch `HEAD` now points at,
/// printed after the switch line. Nothing at all when the branch has no upstream.
///
/// The text comes from the same renderer `status` uses, which appends the blank line
/// that separates it from the file lists there; a switch has nothing to separate from.
pub(crate) fn print_tracking_status(repo: &gix::Repository) -> Result<()> {
    // `branch_get()` reads the remote configuration before anything is reported.
    crate::cmd_config::read_remote_config(repo).map_err(|r| r.into_error())?;
    let block = super::status::tracking_block(repo);
    print!("{}", block.strip_suffix('\n').unwrap_or(&block));
    Ok(())
}

/// `compute_default_attr_source()`'s `die(_("bad --attr-source or GIT_ATTR_SOURCE"))`, raised by
/// the first attribute lookup of a worktree checkout — which only happens once a regular file is
/// actually written or compared ([`crate::index_racy::first_attribute_lookup`]).
pub(super) fn die_on_bad_attr_source_for_writes(
    repo: &gix::Repository,
    cur: &gix::index::File,
    subset: &gix::index::File,
) -> Result<()> {
    let Some(message) = super::bad_default_attr_source(repo) else { return Ok(()) };
    match crate::index_racy::first_attribute_lookup(repo, cur, subset) {
        None => Ok(()),
        Some(lookup) => {
            if let crate::index_racy::AttributeLookup::AfterUnlink(path) = lookup {
                let _ = std::fs::remove_file(path);
            }
            Err(crate::fatal::die(message.to_owned()))
        }
    }
}

/// `checkout_worktree()` (builtin/checkout.c:465-491) hands each entry of `subset` to
/// `checkout_entry()` with `state.istate` the whole index (:451), under the `GIT_ATTR_CHECKIN`
/// nothing in `checkout_paths()` changes: every regular file it writes or compares runs
/// `convert_attrs()` ([`crate::index_racy::attribute_lookups`]), whose `.gitattributes` reads
/// fall back to the index and load its sparse patterns there (attr.c:821, :857-865,
/// dir.c:1557-1574).
pub(super) fn checkout_worktree_convert_attrs(
    repo: &gix::Repository,
    cur: &gix::index::File,
    subset: &gix::index::File,
) {
    for (path, _) in crate::index_racy::attribute_lookups(repo, cur, subset) {
        crate::unpack_sparse::convert_attrs(
            repo,
            path,
            crate::unpack_sparse::Istate::Current,
            crate::unpack_sparse::Direction::Checkin,
        );
    }
}

/// The reflog message `update_refs_for_switch()` writes for `HEAD`: `checkout: moving from
/// <old> to <new>`, unless `GIT_REFLOG_ACTION` is set, which replaces the whole line.
///
/// ```c
/// reflog_msg = getenv("GIT_REFLOG_ACTION");
/// if (!reflog_msg)
///         strbuf_addf(&msg, "checkout: moving from %s to %s", …);
/// else
///         strbuf_insertstr(&msg, 0, reflog_msg);
/// ```
pub(super) fn moving_message(old_label: &str, new_name: &str) -> String {
    std::env::var("GIT_REFLOG_ACTION")
        .unwrap_or_else(|_| format!("checkout: moving from {old_label} to {new_name}"))
}
