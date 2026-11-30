//! `git switch` — move `HEAD` to a branch, backed by the vendored gitoxide
//! ref store and worktree-state checkout.
//!
//! Supported invocations, reproduced from git 2.55.0 rather than inferred:
//! ```text
//!   * `git switch <branch>`                    → attach `HEAD` to an existing
//!                                                local branch and update the
//!                                                worktree/index to its tip.
//!   * `git switch <remote-only-name>`          → DWIM (`--guess`, the default):
//!                                                when exactly one remote has the
//!                                                branch, create a local tracking
//!                                                branch from it and switch.
//!   * `git switch -c|--create <new> [<start>]` → create `refs/heads/<new>` at
//!                                                `<start>` (default `HEAD`),
//!                                                attach `HEAD`, set up tracking
//!                                                when the start-point warrants.
//!   * `git switch -C|--force-create <n> [<s>]` → create-or-reset `<n>` at `<s>`.
//!   * `git switch -d|--detach [<commit>]`      → detach `HEAD` at a commit
//!                                                (default `HEAD`).
//!   * `git switch --orphan <new>`              → unborn branch, cleared worktree.
//!   * `git switch -|@{-N}`                      → the previous-branch shorthand,
//!                                                resolved from the `HEAD` reflog.
//!   * `-t`/`--track[=(direct|inherit)]` / `--no-track`, `--guess`/`--no-guess`,
//!     `-f`/`--force`/`--discard-changes`, `-q`/`--quiet`.
//! ```
//!
//! Stream and exit-code conventions: the informational messages (`Switched to
//! branch '<b>'`, `Switched to a new branch '<b>'`, `Switched to and reset branch
//! '<b>'`, `Reset branch '<b>'`, `Already on '<b>'`, `HEAD is now at …`,
//! `Previous HEAD position was …`) all go to **stderr**. The tracking notice
//! (`branch '<b>' set up to track '<u>'.`) goes to **stdout**. Failures print
//! `fatal: <reason>` on stderr and exit 128; option-parsing failures print
//! `error: <reason>` (with the usage block for unknown options) and exit 129.
//!
//! The worktree move is `checkout`'s, because git's is: both commands run the
//! same two-way `unpack_trees()` from the tree `HEAD` holds to the target's, so
//! a local modification to a file the two branches agree on is carried across
//! (and listed as `<status>\t<path>` on stdout), one to a file they disagree on
//! refuses the switch in `checkout`'s wording, and `--force`/`--discard-changes`
//! resets instead. See [`move_worktree`].
//!
//! The listing runs for every switch that names an operand, whether or not the
//! two trees differ — `merge_working_tree()` is entered unconditionally and the
//! call sits at its end, outside the merge. A switch with *no* operand
//! (`git switch -c <new>`, a bare `git switch --detach`) sets git's
//! `do_merge = 0` and prints nothing.
//!
//! `-m`/`--merge` and the `--conflict=<style>` that implies it are `checkout`'s
//! too, through the same [`super::checkout::move_worktree`]: git 2.55 answers a
//! refused two-way merge by autostashing the local changes, switching clean, and
//! re-applying the stash with a three-way merge. `-f`/`--discard-changes`
//! collide with it — `'-f' cannot be used with '-m'` and `'--discard-changes'
//! cannot be used with '--merge'`, two flags with two messages.
//!
//! Known divergences from git that are *not* fixable from this file:
//! ```text
//!   * No `.git/logs/HEAD` reflog line is written for the symbolic `HEAD` move —
//!     see [`attach_head`].
//!   * The "you are leaving N commit behind" orphaned-commit warning printed when
//!     abandoning a detached HEAD with unreachable commits is not reproduced
//!     (consistent with `checkout.rs`).
//! ```

use anyhow::{anyhow, Result};
// Every `print!`/`println!` below goes through git's stdout buffer; see
// `crate::cstdio` and the `defer()` call in `switch()`.
use crate::cstdio::println;
use std::process::ExitCode;

use gix::bstr::ByteSlice;
use gix::hash::ObjectId;
use gix::prelude::ObjectIdExt;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

use super::checkout::{unique_remote_branch, Dwim, TreeIsh};
use super::{Arg, LongOpt};

/// `cmd_switch()`'s option table (builtin/checkout.c:2148), in the order
/// `parse_options_concat()` builds it: `switch_options[]`, then
/// `add_common_options()`, then `add_common_switch_branch_options()`.
///
/// `add_checkout_path_options()` is *not* concatenated here, which is why
/// `--patch`, `--ours`, `--unified` and `--pathspec-from-file` are unknown to
/// `git switch` even though `git checkout` takes all four.
const LONG_OPTS: &[LongOpt] = &[
    // switch_options[] (builtin/checkout.c:2148)
    LongOpt { name: "create",                      neg: true,  arg: Arg::Required },
    LongOpt { name: "force-create",                neg: true,  arg: Arg::Required },
    LongOpt { name: "guess",                       neg: true,  arg: Arg::None },
    LongOpt { name: "discard-changes",             neg: true,  arg: Arg::None },
    // add_common_options() (builtin/checkout.c:1767)
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "recurse-submodules",          neg: true,  arg: Arg::Optional },
    LongOpt { name: "progress",                    neg: true,  arg: Arg::None },
    LongOpt { name: "merge",                       neg: true,  arg: Arg::None },
    LongOpt { name: "conflict",                    neg: true,  arg: Arg::Required },
    // add_common_switch_branch_options() (builtin/checkout.c:1787)
    LongOpt { name: "detach",                      neg: true,  arg: Arg::None },
    LongOpt { name: "track",                       neg: true,  arg: Arg::Optional },
    LongOpt { name: "force",                       neg: true,  arg: Arg::None },
    LongOpt { name: "orphan",                      neg: true,  arg: Arg::Required },
    LongOpt { name: "overwrite-ignore",            neg: true,  arg: Arg::None },
    LongOpt { name: "ignore-other-worktrees",      neg: true,  arg: Arg::None },
];
/// Stock git's `git switch` usage block, byte-for-byte (git 2.55.0). Printed to
/// stdout on `-h`, and to stderr after the `error:` line on an unknown option.
const USAGE: &str = "\
usage: git switch [<options>] [<branch>]

    -c, --[no-]create <branch>
                          create and switch to a new branch
    -C, --[no-]force-create <branch>
                          create/reset and switch to a branch
    --[no-]guess          second guess 'git switch <no-such-branch>'
    --[no-]discard-changes
                          throw away local modifications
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

";

/// git's fatal error convention: `fatal: <msg>` on stderr, exit 128.
fn fatal(msg: impl std::fmt::Display) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    Ok(ExitCode::from(128))
}

/// git's option-parsing error convention: `error: <msg>` on stderr, exit 129,
/// with no usage block (matching parse-options' `optbug`/`requires a value`).
fn usage_error(msg: impl std::fmt::Display) -> Result<ExitCode> {
    eprintln!("error: {msg}");
    Ok(ExitCode::from(129))
}

/// git's unknown-option convention: `error: <msg>` then the usage block on
/// stderr, exit 129.
fn unknown_option(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("error: {msg}");
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// Parsed command line.
struct Parsed<'a> {
    create: Option<&'a str>,
    force_create: Option<&'a str>,
    orphan: Option<&'a str>,
    detach: bool,
    /// `-f`/`--force` → `opts->force`. Kept apart from `--discard-changes`
    /// because git refuses each against `--merge` with its own wording
    /// (builtin/checkout.c:1685-1689) before folding `force` into
    /// `discard_changes` (checkout.c:1921).
    force: bool,
    discard_changes: bool,
    /// `-m`/`--merge` → `opts->merge`, and the `--conflict=<style>` that implies it.
    merge: bool,
    conflict_style: Option<String>,
    quiet: bool,
    /// `--[no-]progress` → `opts->show_progress`; `None` until given.
    progress: Option<bool>,
    /// `None` default, `Some(true)` for `--track`, `Some(false)` for `--no-track`.
    track: Option<bool>,
    /// `--track=inherit`: `BRANCH_TRACK_INHERIT`, which copies the start-point branch's own
    /// upstream rather than making the start-point itself the upstream (branch.c:217).
    track_inherit: bool,
    /// `None` = unset on the CLI (fall back to `checkout.guess`, default on);
    /// `Some(true)` for `--guess`, `Some(false)` for `--no-guess`.
    guess: Option<bool>,
    /// `--ignore-other-worktrees` → `opts->ignore_other_worktrees`, which turns
    /// off the `die_if_checked_out()` guard.
    ignore_other_worktrees: bool,
    /// `--[no-]recurse-submodules[=<bool>]`, the worktree updater's switch;
    /// `None` leaves `submodule.recurse` to decide.
    /// `--[no-]overwrite-ignore` → `opts->overwrite_ignore`, on by default
    /// (builtin/checkout.c:1818, :1897).
    overwrite_ignore: bool,
    recurse_submodules: Option<bool>,
    positionals: Vec<&'a str>,
}

/// Either a fully parsed command line, or the exit code of an option-parsing
/// failure that has already been reported on stderr.
enum Parse<'a> {
    Ok(Parsed<'a>),
    Failed(ExitCode),
}

/// Parse `switch`'s command line the way git's parse-options does.
fn parse<'a>(args: &'a [String]) -> Result<Parse<'a>> {
    let mut p = Parsed {
        create: None,
        force_create: None,
        orphan: None,
        detach: false,
        force: false,
        discard_changes: false,
        merge: false,
        conflict_style: None,
        quiet: false,
        progress: None,
        track: None,
        track_inherit: false,
        guess: None,
        ignore_other_worktrees: false,
        overwrite_ignore: true,
        recurse_submodules: None,
        positionals: Vec::new(),
    };
    let mut only_positional = false;
    let mut i = 0;

    while i < args.len() {
        let a = args[i].as_str();

        if only_positional {
            p.positionals.push(a);
            i += 1;
            continue;
        }
        if a == "--" {
            only_positional = true;
            i += 1;
            continue;
        }
        // `-` is the previous-branch shorthand (git treats it as `@{-1}`); pass
        // it through as a positional to be resolved against the HEAD reflog.
        // `@{-N}` does not start with `-`, so it is already a positional.
        if a == "-" {
            p.positionals.push(a);
            i += 1;
            continue;
        }

        // Respell a unique abbreviation as the name it resolves to, so `--disc`
        // dispatches where `--discard-changes` dispatches. Short options and names
        // no entry claims come back untouched, so the refusals below still quote
        // what was typed.
        let canonical;
        if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
            return Ok(Parse::Failed(code));
        }
        let resolved = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(Parse::Failed(super::ambiguous_option(
                    a, &first, &second, USAGE,
                )))
            }
        };

        // Long options, with or without an attached `=value`.
        if let Some(long) = a.strip_prefix("--") {
            // The *value* is taken from the token as typed. The resolver copies it
            // through verbatim, so the two spell the same bytes — but only this one
            // borrows from `args`, which is what the parsed options hold on to.
            let attached = long.split_once('=').map(|(_, v)| v);
            // The *name* is the resolved spelling, and is only ever matched and
            // formatted, never stored, so it may borrow from `canonical`.
            let name = resolved.strip_prefix("--").unwrap_or(resolved);
            let name = name.split_once('=').map_or(name, |(n, _)| n);
            macro_rules! take_value {
                ($optname:literal) => {
                    match attached {
                        Some(v) => v,
                        None => {
                            i += 1;
                            match args.get(i) {
                                Some(v) => v.as_str(),
                                None => {
                                    return usage_error(concat!(
                                        "option `",
                                        $optname,
                                        "' requires a value"
                                    ))
                                    .map(Parse::Failed)
                                }
                            }
                        }
                    }
                };
            }
            match name {
                "create" => p.create = Some(take_value!("create")),
                "force-create" => p.force_create = Some(take_value!("force-create")),
                "orphan" => p.orphan = Some(take_value!("orphan")),
                // The unset half of the three `OPT_STRING`s: parse-options writes
                // NULL over the slot (parse-options.c:200-202), so a later
                // `--no-create` discards an earlier `--create=<branch>`.
                "no-create" => p.create = None,
                "no-force-create" => p.force_create = None,
                "no-orphan" => p.orphan = None,
                "quiet" => p.quiet = true,
                "no-quiet" => p.quiet = false,
                "detach" => p.detach = true,
                "no-detach" => p.detach = false,
                "force" => p.force = true,
                "no-force" => p.force = false,
                "discard-changes" => p.discard_changes = true,
                "no-discard-changes" => p.discard_changes = false,
                "guess" => p.guess = Some(true),
                "no-guess" => p.guess = Some(false),
                "track" => {
                    if let Some(v) = attached {
                        if v != "direct" && v != "inherit" {
                            return usage_error(
                                "option `--track' expects \"direct\" or \"inherit\"",
                            )
                            .map(Parse::Failed);
                        }
                    }
                    p.track_inherit = attached == Some("inherit");
                    p.track = Some(true);
                }
                "no-track" => p.track = Some(false),
                "merge" => p.merge = true,
                // `--no-merge` is the `OPT_BOOL` unset (0). `--no-conflict` is
                // `parse_opt_conflict()`'s unset arm (builtin/checkout.c:1750,
                // `conflict_style = -1`), which NULLs the style without clearing
                // the `merge` an earlier `--conflict` set.
                "no-merge" => p.merge = false,
                "no-conflict" => p.conflict_style = None,
                "conflict" => {
                    let v = take_value!("conflict");
                    if !matches!(v, "merge" | "diff3" | "zdiff3") {
                        return Ok(Parse::Failed(unknown_option(format!(
                            "unknown style '{v}' given for '--conflict'"
                        ))));
                    }
                    p.conflict_style = Some(v.to_string());
                }
                "progress" => p.progress = Some(true),
                "no-progress" => p.progress = Some(false),
                "overwrite-ignore" => p.overwrite_ignore = true,
                "no-overwrite-ignore" => p.overwrite_ignore = false,
                "no-recurse-submodules" => p.recurse_submodules = Some(false),
                // `option_parse_recurse_submodules_worktree_updater()`
                // (submodule.c:2093) reads the optional value with
                // `git_parse_maybe_bool` and dies on anything else, before the
                // command has looked at the repository.
                "recurse-submodules" => {
                    p.recurse_submodules = match attached {
                        Some(v) => match crate::optint::maybe_bool(v) {
                            Some(on) => Some(on),
                            None => {
                                return fatal(format!("bad recurse-submodules argument: {v}"))
                                    .map(Parse::Failed)
                            }
                        },
                        None => Some(true),
                    };
                }
                "ignore-other-worktrees" => p.ignore_other_worktrees = true,
                "no-ignore-other-worktrees" => p.ignore_other_worktrees = false,
                // The message names the argument as typed, `=<value>` and all
                // (parse-options.c:1215-1216), so it quotes `long` whole.
                _ => {
                    return Ok(Parse::Failed(unknown_option(format!(
                        "unknown option `{long}'"
                    ))))
                }
            }
            i += 1;
            continue;
        }

        // Short option cluster: booleans, plus `c`/`C` which take a value.
        if let Some(shorts) = a.strip_prefix('-') {
            let mut off = 0;
            while off < shorts.len() {
                let ch = shorts[off..].chars().next().expect("in-bounds");
                let next_off = off + ch.len_utf8();
                match ch {
                    'q' => p.quiet = true,
                    'd' => p.detach = true,
                    'f' => p.force = true,
                    't' => {
                        p.track_inherit = false;
                        p.track = Some(true);
                    }
                    'c' | 'C' => {
                        let rest = &shorts[next_off..];
                        let value = if rest.is_empty() {
                            i += 1;
                            match args.get(i) {
                                Some(v) => v.as_str(),
                                None => {
                                    return usage_error(format!("switch `{ch}' requires a value"))
                                        .map(Parse::Failed)
                                }
                            }
                        } else {
                            rest
                        };
                        if ch == 'c' {
                            p.create = Some(value);
                        } else {
                            p.force_create = Some(value);
                        }
                        off = shorts.len();
                        continue;
                    }
                    'm' => p.merge = true,
                    _ => {
                        return Ok(Parse::Failed(unknown_option(format!(
                            "unknown switch `{ch}'"
                        ))))
                    }
                }
                off = next_off;
            }
            i += 1;
            continue;
        }

        // A non-option argument is handed back unchanged by the resolver, so the
        // argv slice itself is pushed and the operand keeps `args`' lifetime.
        p.positionals.push(args[i].as_str());
        i += 1;
    }

    Ok(Parse::Ok(p))
}

pub fn switch(args: &[String]) -> Result<ExitCode> {
    let result = switch_main(args);
    super::checkout::settle_refreshed_index(&result)?;
    result
}

fn switch_main(args: &[String]) -> Result<ExitCode> {
    // Same split as `checkout`: the worktree-change listing is stdout, the
    // `Switched to …` line is stderr, and stdio's buffering of the first is what
    // orders them for a caller capturing both. See `crate::cstdio`.
    crate::cstdio::defer();
    // `-h` as any argument prints usage on stdout and exits 0.
    //
    // `--help-all` prints the same block. parse_options_step() tests it with a
    // `strcmp()` of its own, ahead of parse_long_opt(), so the name never
    // abbreviates and never takes an `=<value>` — it is deliberately not a
    // [`LONG_OPTS`] entry. That test sits inside the argv loop *after* the `--`
    // and `--end-of-options` breaks, so unlike `-h` it is not seen past either
    // terminator, which is what the `take_while` reproduces. switch's option
    // table has no `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` is this block.
    let help_all = args
        .iter()
        .take_while(|a| a.as_str() != "--" && a.as_str() != "--end-of-options")
        .any(|a| a == "--help-all");
    if help_all || args.iter().any(|a| a == "-h") {
        return Ok(super::show_usage(USAGE));
    }

    let p = match parse(args)? {
        Parse::Ok(p) => p,
        Parse::Failed(code) => return Ok(code),
    };

    // `if (opts->merge == -1) opts->merge = opts->conflict_style >= 0;`
    // (builtin/checkout.c:1918-1919): `--conflict=<style>` implies `--merge`,
    // and a later `--no-conflict` takes the implication with it because it
    // NULLs the style before this runs.
    let merge = p.merge || p.conflict_style.is_some();
    // Absent the option the style is `merge.conflictStyle`'s, which implies
    // nothing on its own.
    let conflict_style_cli = p.conflict_style.clone();

    // git's mutual-exclusion checks, in its order.
    let create_modes =
        p.create.is_some() as u8 + p.force_create.is_some() as u8 + p.orphan.is_some() as u8;
    if create_modes > 1 {
        return fatal("options '-c', '-C', and '--orphan' cannot be used together");
    }
    // `if (opts->force && opts->merge) die(_("'%s' cannot be used with '%s'"), "-f", "-m");`
    // and the `--discard-changes`/`--merge` pairing right after it
    // (builtin/checkout.c:1684-1689) — two separate flags with two separate
    // messages, so `switch` cannot fold them into one.
    if p.force && merge {
        return fatal("'-f' cannot be used with '-m'");
    }
    if p.discard_changes && merge {
        return fatal("'--discard-changes' cannot be used with '--merge'");
    }
    if p.detach && create_modes >= 1 {
        return fatal("'--detach' cannot be used with '-b/-B/--orphan'");
    }

    // Every ref this moves carries a reflog line, and git writes those with an
    // identity it synthesizes from the OS when `user.*` is unset — only a
    // `commit` with nothing determinable is refused. Without this a bare runner,
    // a container or a `sudo` shell cannot switch branches at all, and a
    // recursive submodule walk aborts on the first one it reaches.
    let mut repo = crate::setup::discover()?;
    crate::ensure_reflog_identity(&mut repo);

    // DWIM default: `--[no-]guess` on the CLI wins, else `checkout.guess`
    // (git's default is on).
    let guess = p
        .guess
        .unwrap_or_else(|| repo.config_snapshot().boolean("checkout.guess") != Some(false));

    // `if (opts->force) { opts->discard_changes = 1; … }` (builtin/checkout.c:1921)
    // — `merge_working_tree()` reads only `discard_changes`, so from here on the
    // two flags are one.
    let discard = p.force || p.discard_changes;

    // `--conflict=<style>`'s effective value: the flag, else `merge.conflictStyle`,
    // else git's built-in `merge`.
    let conflict_style = conflict_style_cli
        .or_else(|| {
            repo.config_snapshot()
                .string("merge.conflictStyle")
                .map(|v| v.to_string())
        })
        .unwrap_or_else(|| "merge".to_string());

    // `opts->merge` for the call sites below: `Some(<style>)` when `-m` is in
    // effect, `None` otherwise. Only the style travels — the other half of
    // [`super::checkout::MergeOpt`], the switch target as the user spelled it, is
    // what each call site knows and this one does not.
    let merge_style: Option<&str> = merge.then_some(conflict_style.as_str());

    // The `--track` DWIM (builtin/checkout.c:1964-1975), shared verbatim with
    // `checkout` except for the branch-creating option it names: `cb_option` is
    // `'c'` for `switch`, so the hint reads `try -c`. It runs before either
    // half's own gates, and `--orphan` suppresses it because `opts->new_branch`
    // has already absorbed the orphan name.
    let create_from_track = if p.track.is_some() && create_modes == 0 {
        let Some(argv0) = p.positionals.first().copied() else {
            return fatal("--track needs a branch name");
        };
        let stem = argv0.strip_prefix("refs/").unwrap_or(argv0);
        let stem = stem.strip_prefix("remotes/").unwrap_or(stem);
        match stem.split_once('/') {
            Some((_, rest)) if !rest.is_empty() => Some(rest.to_string()),
            _ => return fatal("missing branch name; try -c"),
        }
    } else {
        None
    };

    // `switch` clears `can_switch_when_in_progress`, so `checkout_branch()` stops every form of it
    // at `die_if_some_operation_in_progress()` — after the argument checks, which each mode
    // makes first; see [`operation_gate`].
    let plain_form = p.orphan.is_none()
        && p.create.is_none()
        && p.force_create.is_none()
        && create_from_track.is_none()
        && !p.detach;
    if plain_form && p.positionals.is_empty() {
        return fatal("missing branch or commit argument");
    }

    // `opts->show_progress`: the flag when given, else `!quiet && isatty(2)`
    // (builtin/checkout.c:1909-1913), as `checkout` resolves it.
    super::checkout::set_show_progress(
        p.progress.unwrap_or_else(|| !p.quiet && std::io::IsTerminal::is_terminal(&std::io::stderr())),
    );
    // `opts->force` apart from `--discard-changes`, for `reset_tree()`.
    super::checkout::set_force(p.force);
    // `opts->overwrite_ignore`, for both unpacks.
    super::checkout::set_overwrite_ignore(p.overwrite_ignore);
    // `should_update_submodules()`: the unpack moves the submodules it touches.
    super::checkout::set_recurse_submodules(super::submodule_move::should_update_submodules(
        &repo,
        p.recurse_submodules,
    ));

    if let Some(name) = p.orphan {
        if p.track.is_some() {
            return fatal("'--orphan' cannot be used with '-t'");
        }
        return switch_orphan(&repo, name, &p.positionals, discard, p.quiet);
    }
    if p.detach {
        if create_from_track.is_some() {
            return fatal("'--detach' cannot be used with '-b/-B/--orphan'");
        }
        return switch_detach(&repo, &p.positionals, discard, p.quiet, merge_style, guess);
    }
    let track = resolve_track(&repo, p.track, p.track_inherit);
    if let Some(name) = p.force_create {
        // `-C` resets the branch, and `create_branch()` refuses to move one that
        // another worktree has checked out (branch.c:400, through
        // `validate_new_branchname()`).
        if let Some(code) =
            super::checkout::refuse_branch_in_other_worktree(&repo, name, p.ignore_other_worktrees)
        {
            return Ok(code);
        }
        return switch_create(&repo, name, true, &p.positionals, None, p.quiet, discard, track,
            merge_style);
    }
    if let Some(name) = p.create.map(str::to_string).or(create_from_track) {
        return switch_create(
            &repo,
            &name,
            false,
            &p.positionals,
            None,
            p.quiet,
            discard,
            track,
            merge_style,
        );
    }
    if p.positionals.is_empty() {
        return fatal("missing branch or commit argument");
    }
    switch_existing(&repo, &p.positionals, p.quiet, guess, discard,
        merge_style, p.ignore_other_worktrees)
}


/// `die_if_some_operation_in_progress()` (builtin/checkout.c:1743-1744), which `checkout_branch()`
/// reaches only after `parse_branchname_arg()` (`invalid reference`, `only one reference
/// expected`), the new branch's name checks (`a branch named '<b>' already exists`) and
/// `die_expecting_a_branch()` have had their say: an unfinished merge, am, rebase, cherry-pick or
/// revert stops the switch here, before the worktree is looked at. A bisect only earns a warning.
fn operation_gate(repo: &gix::Repository) -> Option<ExitCode> {
    match super::status::switch_blocked_by_operation(repo) {
        Some(super::status::SwitchBlocker::Die(message)) => {
            eprintln!("fatal: {message}");
            Some(ExitCode::from(128))
        }
        Some(super::status::SwitchBlocker::WarnBisecting) => {
            eprintln!("warning: you are switching branch while bisecting");
            None
        }
        None => None,
    }
}

/// `git switch <branch>` — attach `HEAD` to an existing local branch, with DWIM
/// (`--guess`) fallback to a remote-tracking branch.
#[allow(clippy::too_many_arguments)]
fn switch_existing(
    repo: &gix::Repository,
    positionals: &[&str],
    quiet: bool,
    guess: bool,
    force: bool,
    merge_style: Option<&str>,
    ignore_other_worktrees: bool,
) -> Result<ExitCode> {
    if positionals.len() > 1 {
        return fatal("only one reference expected");
    }
    // `old_branch_info.commit`, for the post-checkout hook every
    // `switch_branches()` ends with (see [`super::checkout::run_post_checkout`]).
    let old_head = super::checkout::head_commit_id(repo);

    // Resolve the `-`/`@{-N}` previous-branch shorthand to a concrete name.
    let raw = positionals[0];
    let resolved;
    let branch: &str = if raw == "-" || raw.starts_with("@{-") {
        let expanded = if raw == "-" { "@{-1}" } else { raw };
        match resolve_prev_branch(repo, expanded) {
            Some(name) => {
                resolved = name;
                &resolved
            }
            None => return fatal(format!("invalid reference: {expanded}")),
        }
    } else {
        raw
    };

    // `parse_branchname_arg()` resolves the name through `get_oid_mb()`, so the
    // `core.warnAmbiguousRefs` warning `get_oid_basic()` emits lands here, before
    // anything else switch prints. `--quiet` does not suppress it: git's
    // `GET_OID_QUIETLY` is a rev-parse concept, and stock still warns under
    // `git switch -q`.
    super::rev_parse::warn_ambiguous_refname(repo, branch, false);

    let full = format!("refs/heads/{branch}");

    // Already on the requested branch → git reports it and exits 0 untouched.
    // `merge_working_tree()` still runs (the branch *is* named, so `do_merge`
    // stays set), and its listing of local changes comes before the message.
    //
    // `update_refs_for_switch()` still runs too: its `refs_update_symref("HEAD",
    // new_branch_info->path, msg.buf)` is unconditional for a named branch and
    // only *then* does it choose between `Reset branch` / `Already on` / the two
    // `Switched to` wordings (builtin/checkout.c:1017-1032). So a no-op
    // `git switch <current>` appends `checkout: moving from <b> to <b>` to
    // `logs/HEAD` every time, exactly as `git checkout <current>` does.
    //
    // `!strcmp(old_branch_info->path, new_branch_info->path)` (builtin/checkout.c:1022)
    // compares two branch paths, so a detached `HEAD` (no `old_branch_info->path`) is never
    // "already on" anything: `git switch HEAD~1` there is `a branch is expected`.
    //
    // `parse_branchname_arg()` resolves the operand before any of that (builtin/checkout.c:
    // 1495-1539), so the unborn branch `HEAD` names is no branch to be on: it takes the
    // not-a-local-branch path below, and is `invalid reference: <b>` unless a remote DWIMs it.
    let head_name = repo.head_name()?;
    if head_name.is_some()
        && head_name.as_ref().map(|n| n.as_bstr())
            == FullName::try_from(full.as_str()).ok().as_ref().map(|n| n.as_bstr())
        && repo.try_find_reference(full.as_str())?.is_some()
    {
        if let Some(code) = operation_gate(repo) {
            return Ok(code);
        }
        if let Some(code) = unmerged_gate(repo, force)? {
            return Ok(code);
        }
        // `merge_working_tree()` runs here too, and with `--discard-changes`/`-f` that is
        // `reset_tree()` — the worktree and index are rewritten from the target tree even when
        // the branch does not move, which is how `git switch -f <current>` throws local changes
        // away. The listing is skipped on that path (builtin/checkout.c:930).
        if force {
            let target = repo
                .try_find_reference(full.as_str())?
                .expect("just matched HEAD's own branch")
                .into_fully_peeled_id()?
                .detach();
            let target_tree = repo.find_object(target)?.peel_to_commit()?.tree_id()?.detach();
            super::checkout::reset_worktree_to_tree(repo, target_tree)?;
        } else {
            // The two-way `unpack_trees()` between `HEAD`'s tree and itself, which
            // [`move_worktree`] skips unless its sparse loops or an unborn index have work,
            // then the listing.
            let tree = head_tree(repo)?.unwrap_or_else(|| repo.empty_tree().id().detach());
            let merge = merge_style.map(|style| super::checkout::MergeOpt { style, name: branch });
            if let Err(code) = move_worktree(repo, tree, tree, false, quiet, branch, merge)? {
                return Ok(code);
            }
        }
        if let Ok(name) = FullName::try_from(full.as_str()) {
            let from_desc = describe_head(repo)?;
            attach_head(repo, &name, &from_desc, branch)?;
        }
        if !quiet {
            eprintln!("Already on '{branch}'");
        }
        // `remove_branch_state(the_repository, !opts->quiet)` (builtin/checkout.c:1044).
        super::reset::remove_branch_state(repo, !quiet)?;
        if !quiet {
            // `update_refs_for_switch()` ends with
            //
            // ```c
            // if (!opts->quiet &&
            //     (new_branch_info->path ||
            //      (!opts->force_detach && !strcmp(new_branch_info->name, "HEAD"))))
            //         report_tracking(new_branch_info);
            // ```
            //
            // — outside the block that chose between `Already on` and the two `Switched to`
            // wordings, so the ahead/behind summary follows all three. Only the `Switched to`
            // arm below had it, which left `git switch <current-branch>` one line short of
            // `git checkout <current-branch>`.
            super::checkout::print_tracking_status(repo)?;
        }
        return Ok(super::checkout::run_post_checkout(
            repo,
            old_head,
            super::checkout::head_commit_id(repo),
            true,
        ));
    }

    // `refs/heads/<arg>` being an illegal refname is not itself an error: git never
    // validates the name, it just leaves `new_branch_info->path` NULL and lets
    // `die_expecting_a_branch()` speak (builtin/checkout.c:1712-1719). So `feature^`
    // and `HEAD~1` land on `a branch is expected, got commit '<arg>'` with the detach
    // hint, and only a name that resolves to no object at all is `invalid reference`.
    let full_name = match FullName::try_from(full.as_str()) {
        Ok(n) => n,
        Err(_) => return branch_expected(repo, branch),
    };

    // Not a local branch: DWIM to a remote-tracking branch, else classify.
    if repo.try_find_reference(full.as_str())?.is_none() {
        // `parse_branchname_arg()` resolves and DWIMs the `@{-N}` spelling itself
        // (builtin/checkout.c:1495-1531): a previous branch since deleted is
        // `invalid reference: @{-1}`, and no remote-tracking branch is guessed for it.
        if raw == "-" || raw.starts_with("@{-") {
            let spelled = if raw == "-" { "@{-1}" } else { raw };
            if super::branch::get_oid_mb(repo, spelled).is_none() {
                return fatal(format!("invalid reference: {spelled}"));
            }
            return branch_expected(repo, branch);
        }
        if guess {
            match unique_remote_branch(repo, branch)? {
                Dwim::One(remote_short) => {
                    let sp = [remote_short.as_str()];
                    let full_remote = format!("refs/remotes/{remote_short}");
                    return switch_create(
                        repo, branch, false, &sp, Some(&full_remote), quiet, force,
                        resolve_track(repo, None, false),
                        merge_style,
                    );
                }
                Dwim::Many { remotes } => {
                    crate::advice::ambiguous_remote_branch_name(repo, "switch", branch, &remotes);
                    return fatal(format!(
                        "'{branch}' matched multiple ({}) remote tracking branches",
                        remotes.len()
                    ));
                }
                Dwim::None => {}
            }
        }
        return branch_expected(repo, branch);
    }

    if let Some(code) = operation_gate(repo) {
        return Ok(code);
    }
    // `die_if_checked_out(new_branch_info->path, 1)`: a branch belongs to one
    // worktree at a time. Reached only for a branch that exists locally — the
    // DWIM arm above creates a new one, which nobody can have checked out.
    if let Some(code) =
        super::checkout::refuse_branch_in_other_worktree(repo, branch, ignore_other_worktrees)
    {
        return Ok(code);
    }

    let target = repo
        .try_find_reference(full.as_str())?
        .expect("just checked present")
        .into_fully_peeled_id()?
        .detach();

    let from_desc = describe_head(repo)?;
    // The commit a detached `HEAD` is about to leave, read before the ref moves.
    let leaving_detached = detached_head_id(repo);

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // Entered unconditionally: `switch <branch>` always names an operand, so
    // git's `do_merge` stays 1 and `merge_working_tree()` — listing and all —
    // runs even when the two branches point at the same tree.
    if let Some(code) = unmerged_gate(repo, force)? {
        return Ok(code);
    }
    let target_tree = repo.find_object(target)?.peel_to_commit()?.tree_id()?.detach();
    let cur_tree = head_tree(repo)?.unwrap_or_else(|| repo.empty_tree().id().detach());
    let merge = merge_style.map(|style| super::checkout::MergeOpt { style, name: branch });
    let autostashed = match move_worktree(
        repo,
        cur_tree,
        target_tree,
        force,
        quiet,
        &target.to_string(),
        merge,
    )? {
        Err(code) => return Ok(code),
        Ok(stashed) => stashed,
    };

    attach_head(repo, &full_name, &from_desc, branch)?;
    if !quiet {
        // `orphaned_commit_warning()` (builtin/checkout.c:1150): leaving a detached `HEAD` for a
        // branch reports the position being abandoned, exactly as leaving it for another commit
        // does. `checkout` already did this; `switch` said nothing.
        if let Some(id) = leaving_detached.filter(|id| *id != target) {
            let (abbrev, summary) = describe(repo, id)?;
            eprintln!("Previous HEAD position was {abbrev} {summary}");
        }
        super::checkout::autostash_conflict_gap(autostashed == Some(true), quiet);
        eprintln!("Switched to branch '{branch}'");
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    if !quiet {
        // `report_tracking()`, which `cmd_switch` reaches through the same
        // `update_refs_for_switch()` `checkout` does.
        super::checkout::print_tracking_status(repo)?;
    }
    if autostashed.is_some() {
        show_autostash_listing(&target.to_string(), quiet)?;
    }
    Ok(super::checkout::run_post_checkout(
        repo,
        old_head,
        super::checkout::head_commit_id(repo),
        true,
    ))
}

/// `git switch -c|-C <new> [<start>]` — create (or, for `-C`, create-or-reset) a
/// local branch, attach `HEAD`, and optionally set up upstream tracking.
fn switch_create(
    repo: &gix::Repository,
    branch: &str,
    reset: bool,
    positionals: &[&str],
    // The start-point spelling the branch reflog records, when it differs from what the
    // caller typed (the `--guess` path, which git rewrites to the full remote-tracking ref).
    start_reflog: Option<&str>,
    quiet: bool,
    force: bool,
    // `opts->track`, already resolved against `branch.autoSetupMerge`; see [`resolve_track`].
    track: super::branch::Track,
    merge_style: Option<&str>,
) -> Result<ExitCode> {
    // `old_branch_info.commit`, for the post-checkout hook at the tail.
    let old_head = super::checkout::head_commit_id(repo);
    if positionals.len() > 1 {
        return fatal("only one reference expected");
    }
    // `setup_branch_path()` expands `@{-N}` into the branch (or id) it names, and that is the
    // spelling the branch reflog and the merge labels carry.
    let typed = positionals.first().copied().map(dash_is_previous_branch);
    let expanded: Option<String> =
        typed.map(|t| super::checkout::expand_prev_branch(repo, t).unwrap_or_else(|| t.to_string()));
    let start = expanded.as_deref();
    let full = format!("refs/heads/{branch}");

    if let Some(code) = reject_invalid_branch_name(repo, branch) {
        return Ok(code);
    }
    let full_name: FullName = full
        .as_str()
        .try_into()
        .map_err(|e| anyhow!("invalid branch name '{branch}': {e}"))?;

    let mut head = repo.head()?;
    let old_detached = head.is_detached();
    let current_commit = head.try_peel_to_id()?.map(|id| id.detach());
    let already_on = head
        .referent_name()
        .map(|n| n.shorten() == branch)
        .unwrap_or(false);

    // `switch` shares `checkout`'s `parse_branchname_arg()`, so the start-point is
    // resolved by `get_oid_mb()` — where a full-length hex name is the id itself,
    // odb untouched — and only then looked up. An absent id therefore reaches
    // `unable to read tree`, not `invalid reference`, and a tag is peeled to the
    // commit the branch is actually created at.
    let start_commit: Option<ObjectId> = match start {
        Some(s) => {
            let Some(id) = super::branch::get_oid_mb(repo, s) else {
                return fatal(format!("invalid reference: {s}"));
            };
            // `setup_new_branch_info_and_source_tree()`: a second resolution, and a
            // `refs/heads/<s>` that exists wins over whatever `id` named.
            let id = super::checkout::setup_new_branch_info_rev(repo, s, id);
            let commit = match super::checkout::classify_tree_ish(repo, id)? {
                TreeIsh::Commit(commit) => Some(commit.id),
                TreeIsh::Tree(_) => {
                    return fatal(format!("Cannot switch branch to a non-commit '{s}'"))
                }
            };
            // The second resolution — `create_branch()`'s `dwim_branch_start()`,
            // with its second ambiguity warning and its `ambiguous object name`
            // die — happens after the worktree has moved; see below.
            commit
        }
        None => current_commit,
    };
    let from_desc = describe_head(repo)?;

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    let existed = repo.try_find_reference(full.as_str())?.is_some();
    if existed && !reset {
        return fatal(format!("a branch named '{branch}' already exists"));
    }
    if let Some(code) = operation_gate(repo) {
        return Ok(code);
    }

    // Unborn HEAD with no start-point: point HEAD at the new branch; the ref
    // materialises with the first commit. `switch_unborn_to_new_branch()`
    // (builtin/checkout.c:1551-1567) only repoints `HEAD`: no `create_branch()`,
    // so no tracking is set up whatever `--track` says.
    let Some(start_commit) = start_commit else {
        attach_head(repo, &full_name, &from_desc, branch)?;
        if !quiet {
            eprintln!("Switched to a new branch '{branch}'");
        }
        super::reset::remove_branch_state(repo, !quiet)?;
        return Ok(super::checkout::run_post_checkout(
            repo,
            old_head,
            super::checkout::head_commit_id(repo),
            true,
        ));
    };

    // ```c
    // if (!new_branch_info->name) {
    //         new_branch_info->name = xstrdup("HEAD");
    //         new_branch_info->commit = old_branch_info.commit;
    //         …
    //         if (opts->only_merge_on_switching_branches)
    //                 do_merge = 0;
    // }
    // ```
    // (builtin/checkout.c:1195-1203.) `only_merge_on_switching_branches` is set
    // for `switch`, so `merge_working_tree()` is skipped only when **no operand
    // was given at all** — not when the operand happens to resolve to the commit
    // `HEAD` already holds. `switch -c <new> <start>` therefore still runs the
    // merge, and still prints its closing listing, even where `<start>` is the
    // current commit.
    let needs_worktree = start.is_some();
    let mut autostashed = None;
    let trees = if needs_worktree {
        let target_tree = repo.find_object(start_commit)?.peel_to_commit()?.tree_id()?.detach();
        let cur_tree = head_tree(repo)?.unwrap_or_else(|| repo.empty_tree().id().detach());
        // Refuse before the branch is created, so a blocked switch leaves no ref
        // behind — git's `merge_working_tree()` runs before `update_refs_for_switch()`.
        if let Some(code) = unmerged_gate(repo, force)? {
            return Ok(code);
        }
        // `-m` is exempt: it has an answer for the paths the two-way merge
        // rejects, so the refusal it would raise here is not the final one.
        if let Some(code) = if force || merge_style.is_some() {
            None
        } else {
            super::checkout::ensure_clean(repo, cur_tree, target_tree)?
        } {
            return Ok(code);
        }
        Some((cur_tree, target_tree))
    } else {
        None
    };

    if let Some((cur_tree, target_tree)) = trees {
        // The `-m` labels come from `new_branch_info->name`, which for `-c`/`-C` is the
        // start-point as `parse_branchname_arg()` left it, not the branch being created:
        // `apply_autostash_ref(…, new_branch_info->name, "local", …)` and the
        // `autostash while switching to '%s'` message (builtin/checkout.c:1218-1242).
        // `trees` is only `Some` when a start-point was given.
        let label = start_reflog.or(start).unwrap_or("HEAD");
        let merge = merge_style.map(|style| super::checkout::MergeOpt { style, name: label });
        match move_worktree(
            repo,
            cur_tree,
            target_tree,
            force,
            quiet,
            &start_commit.to_string(),
            merge,
        )? {
            Err(code) => return Ok(code),
            Ok(stashed) => autostashed = stashed,
        }
    }

    // `orphaned_commit_warning()` runs between `merge_working_tree()` and
    // `update_refs_for_switch()` (builtin/checkout.c:1251-1252), so it is out
    // before `create_branch()` can die.
    if !quiet && old_detached {
        if let Some(id) = current_commit.filter(|id| *id != start_commit) {
            let (abbrev, summary) = describe(repo, id)?;
            eprintln!("Previous HEAD position was {abbrev} {summary}");
        }
    }
    super::checkout::autostash_conflict_gap(autostashed == Some(true), quiet);

    // `update_refs_for_switch()` → `create_branch()` (branch.c:596-650), which
    // resolves the start-point a second time through `dwim_branch_start()` — the
    // second ambiguity warning, `ambiguous object name`, and under `--track` the
    // `starting point '<x>' is not a branch` refusal all land here, after the
    // worktree has moved and before the branch exists. `new_branch_info->name` is
    // `HEAD` when no start-point was given (builtin/checkout.c:1195-1197).
    let start_name = start_reflog.or(start).unwrap_or("HEAD");
    let real_ref = match super::branch::dwim_branch_start(repo, start_name, track)? {
        super::branch::Start::Resolved(_, real_ref) => real_ref,
        super::branch::Start::Stop(code) => return Ok(code),
    };

    // Create fresh, or force-move an existing branch for -C.
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                // `create_branch()` logs the start-point as the caller spelled it, and
                // `HEAD` when none was given — not the branch `HEAD` happens to be on. A `-C`
                // over a branch that is already there is `forcing` (branch.c:615-631), which
                // logs `Reset to` instead of `Created from`.
                //
                // `--guess` is the one case where "as the caller spelled it" is not the
                // argument: `unique_tracking_name()` (checkout.c:50-74) answers with the full
                // `refs/remotes/<remote>/<name>` and `parse_branchname_arg()` overwrites the
                // argument with it (`arg = remote;`, builtin/checkout.c:1505), so the log
                // reads `Created from refs/remotes/origin/x` rather than `origin/x`.
                message: {
                    let logged = start_reflog.or(start).unwrap_or("HEAD");
                    match existed {
                        true => format!("branch: Reset to {logged}"),
                        false => format!("branch: Created from {logged}"),
                    }
                }
                .into(),
            },
            expected: if existed {
                PreviousValue::Any
            } else {
                PreviousValue::MustNotExist
            },
            new: Target::Object(start_commit),
        },
        name: full_name.clone(),
        deref: false,
    })?;

    // `if (real_ref && track) setup_tracking(ref.buf + 11, real_ref, track, quiet);`
    // (branch.c:645-646). Its `install_branch_config()` notice follows
    // `merge_working_tree()`'s listing on stdout; a refusal inside it exits with
    // the branch created and `HEAD` not yet moved.
    if let Some(real_ref) = real_ref.filter(|_| track != super::branch::Track::Never) {
        if let Some(code) =
            super::branch::setup_tracking(repo, branch, real_ref.as_bstr(), track, quiet)?
        {
            return Ok(code);
        }
    }

    attach_head(repo, &full_name, &from_desc, branch)?;

    if !quiet {
        if existed && already_on {
            eprintln!("Reset branch '{branch}'");
        } else if existed {
            eprintln!("Switched to and reset branch '{branch}'");
        } else {
            eprintln!("Switched to a new branch '{branch}'");
        }
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    if autostashed.is_some() {
        show_autostash_listing(&start_commit.to_string(), quiet)?;
    }
    Ok(super::checkout::run_post_checkout(
        repo,
        old_head,
        super::checkout::head_commit_id(repo),
        true,
    ))
}

/// `git switch -d|--detach [<commit>]` — detach `HEAD` at a commit.
fn switch_detach(
    repo: &gix::Repository,
    positionals: &[&str],
    force: bool,
    quiet: bool,
    merge_style: Option<&str>,
    // `--guess`, resolved: `parse_branchname_arg()` still DWIMs under `--detach`.
    guess: bool,
) -> Result<ExitCode> {
    if positionals.len() > 1 {
        return fatal("only one reference expected");
    }
    // `old_branch_info.commit`, for the post-checkout hook at the tail.
    let old_head = super::checkout::head_commit_id(repo);

    let target_id: ObjectId = match positionals.first().copied() {
        // Same `get_oid_mb()` ordering as the `-c` path above: a full-length hex
        // name resolves without the odb, so `git switch --detach <absent-sha>` is
        // git's `unable to read tree`, not `invalid reference`.
        Some(s) => {
            let s = dash_is_previous_branch(s);
            let Some(id) = super::branch::get_oid_mb(repo, s) else {
                // `--detach` does not turn the `--guess` DWIM off: `dwim_ok` is
                // `!patch_mode && dwim_new_local_branch && track == UNSPECIFIED &&
                // !new_branch` (builtin/checkout.c) with no mention of `force_detach`, so
                // `parse_branchname_arg()` still resolves a bare name to its unique
                // remote-tracking branch and sets `*new_branch = arg` for it. Only then
                // does `if (opts->force_detach && opts->new_branch)` fire
                // (builtin/checkout.c:1690-1692) — which is why `git switch --detach <b>`,
                // for a `<b>` that exists only on a remote, answers with a message about
                // `-b/-B/--orphan` the command line never mentioned. `--no-guess` (or
                // `checkout.guess=false`) skips the DWIM and leaves the plain refusal.
                if guess && matches!(unique_remote_branch(repo, s)?, Dwim::One(_)) {
                    return fatal("'--detach' cannot be used with '-b/-B/--orphan'");
                }
                return fatal(format!("invalid reference: {s}"));
            };
            // `setup_new_branch_info_and_source_tree()` (`builtin/checkout.c:1311`)
            // resolves the operand a second time through `setup_branch_path()` —
            // so stock 2.55.0 prints `warning: log for 'HEAD' only goes back to …`
            // twice for `git switch --detach 'HEAD@{<old date>}'` — and lets an
            // existing `refs/heads/<name>` override the revision parser, so
            // `switch --detach <name>` detaches at the *branch* for a name that is
            // also a tag. See [`super::checkout::setup_new_branch_info_rev`].
            let id = super::checkout::setup_new_branch_info_rev(repo, s, id);
            match super::checkout::classify_tree_ish(repo, id)? {
                TreeIsh::Commit(commit) => commit.id,
                TreeIsh::Tree(_) => {
                    return fatal(format!("Cannot switch branch to a non-commit '{s}'"))
                }
            }
        }
        None => {
            let mut head = repo.head()?;
            match head.try_peel_to_id()? {
                Some(id) => id.detach(),
                None => return fatal("You are on a branch yet to be born"),
            }
        }
    };
    if let Some(code) = operation_gate(repo) {
        return Ok(code);
    }
    let target_tree = repo
        .find_object(target_id)?
        .peel_to_commit()?
        .tree_id()?
        .detach();

    let mut head = repo.head()?;
    let old_detached = head.is_detached();
    let old_id = head.try_peel_to_id()?.map(|id| id.detach());
    let from_desc = describe_head(repo)?;
    let cur_tree = head_tree(repo)?;

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // Same `do_merge` rule as [`switch_create`]: a bare `switch --detach` names no
    // operand, so `merge_working_tree()` never runs; with one it always does,
    // whatever the trees turn out to be.
    let mut autostashed = None;
    if !positionals.is_empty() {
        if let Some(code) = unmerged_gate(repo, force)? {
            return Ok(code);
        }
        let from_tree = cur_tree.unwrap_or_else(|| repo.empty_tree().id().detach());
        // The `ours` label and the autostash message name the target as typed —
        // `git switch -m --detach HEAD~1` writes `HEAD~1`, not the id.
        let name = positionals.first().copied().unwrap_or("HEAD");
        let merge = merge_style.map(|style| super::checkout::MergeOpt { style, name });
        match move_worktree(
            repo,
            from_tree,
            target_tree,
            force,
            quiet,
            &target_id.to_string(),
            merge,
        )? {
            Err(code) => return Ok(code),
            Ok(stashed) => autostashed = stashed,
        }
    }

    // git logs the name the caller typed, not the id it resolved to — `switch
    // --detach HEAD~1` records `to HEAD~1`, and a bare `--detach` (which detaches
    // where `HEAD` already is) records `to HEAD`.
    // `setup_branch_path()` has by then run `@{-N}` through `strbuf_branchname()`, so the log
    // names the branch (or the id) the shorthand stood for.
    let to_desc = match positionals.first().copied() {
        Some(typed) => super::checkout::expand_prev_branch(repo, typed).unwrap_or_else(|| typed.to_string()),
        None => "HEAD".to_string(),
    };
    set_head_detached(
        repo,
        target_id,
        &super::checkout::moving_message(&from_desc, &to_desc),
        old_id,
    )?;

    if !quiet {
        // git reports the abandoned detached position only when moving from one
        // detached commit to a different one.
        if old_detached {
            if let Some(id) = old_id.filter(|id| *id != target_id) {
                let (abbrev, summary) = describe(repo, id)?;
                eprintln!("Previous HEAD position was {abbrev} {summary}");
            }
        }
        super::checkout::autostash_conflict_gap(autostashed == Some(true), quiet);
        let (abbrev, summary) = describe(repo, target_id)?;
        eprintln!("HEAD is now at {abbrev} {summary}");
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    if autostashed.is_some() {
        show_autostash_listing(&target_id.to_string(), quiet)?;
    }
    Ok(super::checkout::run_post_checkout(
        repo,
        old_head,
        Some(target_id),
        true,
    ))
}

/// `parse_branchname_arg()` reads a lone `-` as `@{-1}`, the branch checked out before this one,
/// for the start-point of `-c`/`-C`, the commit of `--detach` and the refused one of `--orphan`
/// alike (builtin/checkout.c: `if (!strcmp(arg, "-")) arg = "@{-1}";`); the diagnostics name
/// the argument as rewritten.
fn dash_is_previous_branch(arg: &str) -> &str {
    if arg == "-" { "@{-1}" } else { arg }
}

/// `git switch --orphan <new>` — point `HEAD` at an unborn branch and clear the
/// tracked worktree and index.
fn switch_orphan(
    repo: &gix::Repository,
    branch: &str,
    positionals: &[&str],
    force: bool,
    quiet: bool,
) -> Result<ExitCode> {
    // `--orphan` takes no start-point; a resolvable extra arg is a start-point
    // error, an unresolvable one is a bad reference (git's evaluation order).
    if let Some(p) = positionals.first().copied().map(dash_is_previous_branch) {
        let Some(id) = super::branch::get_oid_mb(repo, p) else {
            return fatal(format!("invalid reference: {p}"));
        };
        let id = super::checkout::setup_new_branch_info_rev(repo, p, id);
        // `parse_branchname_arg()` still has to read the object it resolved, and
        // fails first when it cannot: `--orphan <absent-full-hex>` is git's
        // `unable to read tree`, while `--orphan <tree>` reaches the refusal below.
        super::checkout::classify_tree_ish(repo, id)?;
        return fatal("'--orphan' cannot take <start-point>");
    }

    let full = format!("refs/heads/{branch}");
    if let Some(code) = reject_invalid_branch_name(repo, branch) {
        return Ok(code);
    }
    let full_name: FullName = full
        .as_str()
        .try_into()
        .map_err(|e| anyhow!("invalid branch name '{branch}': {e}"))?;

    let from_desc = describe_head(repo)?;

    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    if repo.try_find_reference(full.as_str())?.is_some() {
        return fatal(format!("a branch named '{branch}' already exists"));
    }
    if let Some(code) = operation_gate(repo) {
        return Ok(code);
    }

    if let Some(code) = unmerged_gate(repo, force)? {
        return Ok(code);
    }
    // A missing index file is an empty index (read-cache.c:2232), on an unborn branch too.
    let old = crate::index_open::or_empty(repo)?;
    if !old.entries().is_empty() {
        // `orphan_from_empty_tree`: the target tree is the empty one, so the same
        // two-way pass every switch runs decides this — and refuses in the same
        // words. No listing follows: `new_branch_info->commit` is NULL, which is
        // what `show_local_changes()` is guarded on.
        if !force {
            let cur_tree = head_tree(repo)?.unwrap_or_else(|| repo.empty_tree().id().detach());
            let empty = repo.empty_tree().id().detach();
            if let Some(code) = super::checkout::ensure_clean(repo, cur_tree, empty)? {
                return Ok(code);
            }
        }
        // Without `-f` this is `merge_working_tree()`'s `twoway_merge()` from `HEAD`'s tree to
        // the empty one (builtin/checkout.c:842-851): an entry `HEAD` does not have is in
        // neither tree and is kept, staged file and all, so `git switch --orphan` on an unborn
        // branch or over a staged new file leaves it in place. `-f` is `reset_tree()`'s
        // `oneway_merge()`, which drops every entry.
        let head = if force { None } else { head_tree(repo)? };
        clear_tracked_worktree(repo, &old, force, head)?;
    }

    attach_head(repo, &full_name, &from_desc, branch)?;
    if !quiet {
        eprintln!("Switched to a new branch '{branch}'");
    }
    super::reset::remove_branch_state(repo, !quiet)?;
    Ok(ExitCode::SUCCESS)
}

// --- DWIM / tracking -------------------------------------------------------

/// `opts->track` as `checkout_main()` hands it to `create_branch()`: the
/// command-line value `parse_opt_tracking_mode()` stored (parse-options-cb.c:305-318
/// — `--no-track` is `NEVER`, bare `--track`/`direct` is `EXPLICIT`, `inherit` is
/// `INHERIT`), or `cfg->branch_track` from `branch.autoSetupMerge` when neither was
/// given (builtin/checkout.c:1702-1703).
pub(super) fn resolve_track(repo: &gix::Repository, track: Option<bool>, inherit: bool) -> super::branch::Track {
    use super::branch::Track;
    match track {
        Some(false) => Track::Never,
        Some(true) if inherit => Track::Inherit,
        Some(true) => Track::Explicit,
        None => super::branch::config_branch_track(repo),
    }
}

// --- Ref / worktree helpers ------------------------------------------------

/// git's rejection for a non-branch target: `fatal: a branch is expected, got
/// <kind> '<x>'` plus the detach hint, exit 128.
fn branch_expected(repo: &gix::Repository, branch: &str) -> Result<ExitCode> {
    // `die_expecting_a_branch()` first asks `repo_dwim_ref()` whether the name
    // resolves to exactly one ref, and names *that ref* — short of its
    // `refs/tags/` or `refs/remotes/` prefix — rather than an object id. Only a
    // name that is no ref at all (a raw commit id, `HEAD^`, …) falls through to
    // the `got commit '<name>'` wording, and that one echoes the *argument*.
    let code = match dwim_ref(repo, branch) {
        Some(full) => {
            if let Some(tag) = full.strip_prefix("refs/tags/") {
                eprintln!("fatal: a branch is expected, got tag '{tag}'");
            } else if let Some(rb) = full.strip_prefix("refs/remotes/") {
                eprintln!("fatal: a branch is expected, got remote branch '{rb}'");
            } else {
                eprintln!("fatal: a branch is expected, got '{full}'");
            }
            ExitCode::from(128)
        }
        None => {
            let Some(id) = super::branch::get_oid_mb(repo, branch) else {
                return fatal(format!("invalid reference: {branch}"));
            };
            // `parse_branchname_arg()` reads the object before `switch` gets to
            // complain that the name is not a branch, so an id this repository does
            // not have is `unable to read tree` and a tree is the non-commit
            // refusal. Neither carries the detach hint below.
            if let TreeIsh::Tree(_) = super::checkout::classify_tree_ish(repo, id)? {
                return fatal(format!("Cannot switch branch to a non-commit '{branch}'"));
            }
            eprintln!("fatal: a branch is expected, got commit '{branch}'");
            ExitCode::from(128)
        }
    };
    // git checks `advice_enabled()` itself and then calls plain `advise()`, so
    // there is no `Disable this message with …` trailer on this one.
    crate::advice::Advice::SuggestDetachingHead.advise_plain_in(
        repo,
        "If you want to detach HEAD at the commit, try again with the --detach option.",
    );
    Ok(code)
}

/// `repo_dwim_ref()` for the `die_expecting_a_branch` case: the ref git treats as
/// *the* match for `name`, or `None` when it names no ref. `HEAD` is in the rules
/// and is resolved through, so `git switch HEAD` reports the branch HEAD points
/// at rather than an object id.
fn dwim_ref(repo: &gix::Repository, name: &str) -> Option<String> {
    super::rev_parse::dwim_ref_matches(repo, name).into_iter().next()
}

/// Validate a name as a local branch, reporting git's fatal + advice on failure.
/// Returns `Some(exit)` when rejected, `None` when the name is valid.
fn reject_invalid_branch_name(repo: &gix::Repository, branch: &str) -> Option<ExitCode> {
    if super::branch::valid_branch_name(branch) {
        return None;
    }
    eprintln!("fatal: '{branch}' is not a valid branch name");
    crate::advice::Advice::RefSyntax.advise_in(repo, "See 'git help check-ref-format'");
    Some(ExitCode::from(128))
}

/// Resolve `@{-N}` to the branch that was left N checkouts ago, from the HEAD
/// reflog — `object-name.c::interpret_nth_prior_checkout`, shared with every
/// other verb that expands the shorthand.
///
/// `None` covers both of the C's negative answers here, because `switch` has one
/// message for them: not `@{-N}` syntax at all, and syntax whose reflog does not
/// go back that far.
fn resolve_prev_branch(repo: &gix::Repository, expanded: &str) -> Option<String> {
    crate::objname::nth_prior_checkout(repo, expanded)?.map(|(branch, _used)| branch)
}

/// The tree of the current `HEAD` commit, or `None` on an unborn HEAD.
fn head_tree(repo: &gix::Repository) -> Result<Option<ObjectId>> {
    let mut head = repo.head()?;
    match head.try_peel_to_id()? {
        Some(id) => Ok(Some(
            repo.find_object(id.detach())?
                .peel_to_commit()?
                .tree_id()?
                .detach(),
        )),
        None => Ok(None),
    }
}

/// `merge_working_tree()` for a switch: move the worktree and index from the
/// tree `HEAD` holds now onto `target_tree`, then list what was carried across.
///
/// This is `checkout`'s path verbatim, because git's is: both commands run the
/// same two-way `unpack_trees()`, so a local change to a file the two branches
/// agree on comes along, one to a file they disagree on refuses the switch (in
/// `checkout`'s wording — `git switch` does not have its own), and `--force` /
/// `--discard-changes` resets instead.
///
/// Returns the exit code of a refusal, or, when the worktree moved, whether `-m`
/// autostashed and if so whether the re-apply conflicted.
///
/// `cur_tree`/`target_tree` may be equal: `merge_working_tree()` is entered for
/// every switch, and its closing `show_local_changes()` runs whether or not the
/// two-way merge had anything to do. Moving that listing inside a
/// "the trees differ" guard silently drops it for the common case of switching
/// between two branches that point at the same tree.
///
/// The gate, the write-out and the `-m` autostash/re-apply are
/// [`super::checkout::move_worktree`]'s, not a second copy: git has one
/// `merge_working_tree()` and both commands call it, so `git switch -m` carries
/// local changes across exactly as `git checkout -m` does, `--conflict=<style>`
/// included.
fn move_worktree(
    repo: &gix::Repository,
    cur_tree: ObjectId,
    target_tree: ObjectId,
    discard: bool,
    quiet: bool,
    listing_rev: &str,
    merge: Option<super::checkout::MergeOpt<'_>>,
) -> Result<Result<Option<bool>, ExitCode>> {
    if discard {
        // `opts->discard_changes` → `reset_tree()`, and the listing is skipped:
        // `if (!opts->discard_changes && !opts->quiet && …)` (checkout.c:930).
        super::checkout::reset_worktree_to_tree(repo, target_tree)?;
        return Ok(Ok(None));
    }
    let mut autostashed = None;
    // An unborn index moves even onto the same tree: `initial_checkout` sends every path to
    // `merged_entry()` (builtin/checkout.c:829, unpack-trees.c:2977-2987); so does a sparse
    // checkout, whose loops re-judge the kept entries (see `same_tree_unpacks()`).
    if cur_tree != target_tree || super::checkout::same_tree_unpacks(repo)? {
        match super::checkout::move_worktree(repo, cur_tree, target_tree, merge)? {
            super::checkout::Moved::Refused(code) => return Ok(Err(code)),
            super::checkout::Moved::Autostashed { conflicted } => autostashed = Some(conflicted),
            super::checkout::Moved::Clean => {}
        }
    }
    if autostashed.is_none() {
        super::checkout::show_local_changes(listing_rev, quiet)?;
    }
    Ok(Ok(autostashed))
}

/// `merge_working_tree()`'s opening gate, which `switch` shares with `checkout`
/// (builtin/checkout.c:883-889): the quiet index refresh, then the refusal of an
/// unmerged index with `error: you need to resolve your current index first`.
/// `--discard-changes`/`-f` takes `reset_tree()` instead (builtin/checkout.c:871-876)
/// and never reaches it. Every switch that runs `merge_working_tree()` runs this
/// first — before the two-way pass could answer with its own "would be
/// overwritten" refusal, and before any branch is created.
fn unmerged_gate(repo: &gix::Repository, discard: bool) -> Result<Option<ExitCode>> {
    if discard {
        return Ok(None);
    }
    super::checkout::refuse_unmerged_index(repo)
}

/// The second, headed listing an autostashed switch prints once `HEAD` has moved
/// (builtin/checkout.c:1265-1271). Kept next to [`move_worktree`] so the two
/// halves of git's one `created_autostash` branch stay together.
fn show_autostash_listing(listing_rev: &str, quiet: bool) -> Result<()> {
    if quiet {
        return Ok(());
    }
    println!("The following paths have local changes:");
    super::checkout::show_local_changes(listing_rev, quiet)
}

/// Point `HEAD` symbolically at `branch_ref`, logging the `checkout: moving from
/// <from> to <to>` entry git writes.
///
/// The vendored `gix-ref` drops the reflog entry for a symbolic-target update
/// (see `gix-ref/src/store/file/transaction/commit.rs`), so the line is written
/// afterwards by [`super::checkout::record_head_move`] — the same repair
/// `git checkout` makes.
fn attach_head(
    repo: &gix::Repository,
    branch_ref: &FullName,
    from_desc: &str,
    to_short: &str,
) -> Result<()> {
    let from = repo.head().ok().and_then(|mut h| {
        h.try_peel_to_id()
            .ok()
            .flatten()
            .map(|id| id.detach())
    });
    let message = super::checkout::moving_message(from_desc, to_short);
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.clone().into(),
            },
            expected: PreviousValue::Any,
            new: Target::Symbolic(branch_ref.clone()),
        },
        name: "HEAD"
            .try_into()
            .map_err(|e| anyhow!("invalid ref name HEAD: {e}"))?,
        deref: false,
    })?;
    let to = repo
        .find_reference(branch_ref.as_ref())
        .ok()
        .and_then(|mut r| r.peel_to_id_in_place().ok().map(|id| id.detach()));
    // `parse_and_write_reflog()` (refs/files-backend.c:3101-3115) resolves the new symref target
    // and *returns without logging* when it does not resolve: "currently we skip creating
    // reflogs for dangling symref updates". `switch --orphan` is exactly that, and logging it
    // left a `<old> <null>` line in `logs/HEAD` that stock never writes.
    if let Some(to) = to {
        super::checkout::append_head_log(repo, from, Some(to), &message);
    }
    Ok(())
}

/// Detach `HEAD` at `id`, logging the move — `checkout`'s own writer, so a `HEAD`
/// already detached at `id` is neither rewritten nor logged (refs/files-backend.c:2857-2866):
/// a bare `git switch --detach` on a detached `HEAD` leaves `logs/HEAD` alone.
fn set_head_detached(
    repo: &gix::Repository,
    id: ObjectId,
    message: &str,
    from: Option<ObjectId>,
) -> Result<()> {
    super::checkout::set_head_detached(repo, id, message, from)
}

/// Human description of where `HEAD` currently is, for the reflog `from` field.
fn describe_head(repo: &gix::Repository) -> Result<String> {
    if let Some(name) = repo.head_name()? {
        return Ok(name.shorten().to_string());
    }
    let mut head = repo.head()?;
    match head.try_peel_to_id()? {
        // `update_refs_for_switch()` (builtin/checkout.c:993-995): with no branch name to use,
        // `old_desc` is `oid_to_hex()` — the full id, not an abbreviation. The reflog line has to
        // carry it in full, since that is what the entry is read back as.
        Some(id) => Ok(id.detach().to_hex().to_string()),
        None => Ok("HEAD".to_string()),
    }
}

/// The commit a detached `HEAD` names, or `None` when `HEAD` is on a branch.
fn detached_head_id(repo: &gix::Repository) -> Option<ObjectId> {
    if repo.head_name().ok().flatten().is_some() {
        return None;
    }
    repo.head().ok()?.try_peel_to_id().ok().flatten().map(|id| id.detach())
}

/// Abbreviated hash + commit summary for `HEAD is now at …` / `Previous HEAD …`.
fn describe(repo: &gix::Repository, id: ObjectId) -> Result<(String, String)> {
    let abbrev = id.attach(repo).shorten_or_id().to_string();
    let commit = repo.find_object(id)?.peel_to_commit()?;
    let summary = commit.message()?.summary().into_owned().to_string();
    Ok((abbrev, summary))
}

/// Remove the tracked files a `--orphan` switch drops from the worktree (pruning emptied
/// parent dirs) and from the index: every entry under `force`, else only those `head_tree` has.
fn clear_tracked_worktree(
    repo: &gix::Repository,
    old: &gix::index::File,
    force: bool,
    head_tree: Option<ObjectId>,
) -> Result<()> {
    let in_head: std::collections::HashSet<gix::bstr::BString> = match head_tree {
        Some(tree) if !force => {
            let index = repo.index_from_tree(&tree)?;
            let backing = index.path_backing();
            index.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
        }
        _ => Default::default(),
    };
    let dropped = |path: &gix::bstr::BStr| force || in_head.contains(path);
    // The refresh behind the clean-gate holds the pre-clear index; this step supersedes it, and
    // the final flush must not write it back over the emptied one.
    let _ = crate::held_index::take();
    {
        let backing = old.path_backing();
        for e in old.entries() {
            let path = e.path_in(backing);
            if dropped(path) {
                super::checkout::unlink_entry(repo, path, Some(e.mode));
            }
        }
    }
    let mut idx = repo.index_or_load_from_head()?.into_owned();
    idx.remove_entries(|_, path, _| dropped(path));
    // `unpack_trees()` ends with `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`
    // (unpack-trees.c:2088-2092), so the index git leaves here carries a cache-tree.
    super::write_tree::rebuild_cache_tree(repo, &mut idx);
    // `o->internal.result.updated_workdir = 1` (unpack-trees.c:2096), for the
    // `post-index-change` hook.
    crate::index_racy::mark_updated_workdir();
    crate::unpack_sparse::check_updates();
    crate::index_racy::write(repo, &mut idx)?;
    Ok(())
}

