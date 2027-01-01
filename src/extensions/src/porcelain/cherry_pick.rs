//! `git cherry-pick <commit>...` — replay the change each commit introduces on
//! top of `HEAD`, recording a new commit for each.
//!
//! ## Order of operations
//!
//! git's `builtin/revert.c` runs a fixed pipeline, and the exit code a given
//! command line produces depends entirely on which stage it dies in. This port
//! reproduces that pipeline stage for stage, because a great many command lines
//! never reach the pick itself:
//!
//! 1. **Option parsing**, left to right. `--cleanup` is stored raw and only its
//!    *final* value is validated once parsing finishes (last-wins;
//!    `--no-cleanup` clears it), so `--cleanup=bogus --cleanup=default` is fine
//!    and `--cleanup=default --cleanup=bogus` dies. A bad final `--cleanup` mode
//!    dies with `fatal: Invalid cleanup mode <v>` and status 128 *here*, before
//!    anything else — including before the sequencer verbs, so
//!    `--cleanup=bogus --quit` is a failure even though `--quit` alone succeeds.
//!    `--empty` and `-m`, by contrast, validate *eagerly* per value as git's
//!    parse-options callbacks do, so a bad one of those (status 129) outranks a
//!    later bad `--cleanup`. A missing or malformed option value prints only its
//!    `error:` line and exits 129 without the usage block. Options git does not
//!    know are *kept*, not rejected (`PARSE_OPT_KEEP_UNKNOWN_OPT`), and only turn
//!    into an error in stage 5.
//!    The four sequencer verbs share one `OPT_CMDMODE` slot, so a *second,
//!    different* verb is rejected the instant parsing reaches it, with
//!    `error: options '<this>' and '<earlier>' cannot be used together` and
//!    status 129 — before the `--cleanup` validation above, and outranked only
//!    by an in-parse error that came earlier in the argument list. Repeating one
//!    verb is fine.
//! 2. **Sequencer verbs** (`--quit`, `--continue`, `--abort`, `--skip`). Options
//!    that would have no meaning alongside a verb are rejected with
//!    `fatal: cherry-pick: <opt> cannot be used with <verb>` and status 128.
//!    `--quit` with nothing in progress is a silent success; the other three
//!    report `no cherry-pick[ or revert] in progress` and exit 128.
//! 3. **No revisions given** → the usage block on stderr, status 129.
//! 4. **Revision resolution**, in argument order — `setup_revisions()`, run by
//!    [`crate::sequencer::prepare_revs`]. The first spec that does not resolve
//!    dies with `fatal: bad revision '<spec>'` and status 128. This is why
//!    `--strategy=nonexistent-strategy README.md` reports the *revision*, not
//!    the strategy: nothing validates a strategy name before this point.
//! 5. **Leftover unknown options** → usage, status 129. A bad revision in stage 4
//!    outranks this, matching `setup_revisions`, which dies on the revision as it
//!    walks the argument list and only reports leftovers once it finishes.
//! 6. **The selection itself**: an operand naming something that is not
//!    commit-ish is `error: <name>: can't cherry-pick a <type>`, and a selection
//!    that names no commit at all — an empty range — is
//!    `error: empty commit set passed`; both then `fatal: cherry-pick failed`
//!    with status 128, before any sequencer state is written.
//! 7. **Dirty worktree** → `fatal: cherry-pick failed`, status 128.
//! 8. The picks themselves.
//!
//! ## What is served
//!
//! ## Merge strategies
//!
//! `do_pick_commit` branches on the strategy *name* alone, and validates none of
//! it beforehand. No `--strategy`, `--strategy=recursive` and `--strategy=ort`
//! all take the in-process three-way merge described below; every other name is
//! handed to `try_merge_command`, which runs `git merge-<name>` as a child with
//! `merge-<name> [--<xopt>...] <base> -- <HEAD> <commit>` and adopts its exit
//! status. That is why `--strategy=octopus` fails with status 2 and *no* hints
//! (`git merge-octopus` refuses a two-head merge), `--strategy=resolve` succeeds
//! after printing `Trying simple merge.`, and `--strategy=nonexistent-strategy`
//! reaches the child and dies as an unknown git subcommand with status 1 — the
//! status that means "conflict", so that one *does* print the resolution hints.
//!
//! `-X`/`--strategy-option` values accumulate (`OPT_STRVEC`, so
//! `--no-strategy-option` clears the whole list) and are passed straight through
//! to a strategy child. On the built-in path git feeds each one to
//! `parse_merge_opt()` and throws the answer away, so an unrecognised `-X` is
//! silently ignored rather than fatal.
//!
//! Each pick is a three-way tree merge with *base* = the picked commit's
//! mainline parent (`-m`, default the first), *ours* = the current `HEAD` tree
//! and *theirs* = the picked commit's tree. A commit with no parents is replayed
//! against the empty tree, exactly as `do_pick_commit` does, and `-m` is not
//! consulted for it at all. The merge itself is `gix`'s tree merge, so renames
//! and hunk-level content merges are served rather than approximated.
//!
//! A pick that cannot be resolved stops the way git's does: the merge result —
//! conflict markers included — is checked out, the conflicting paths are given
//! stage 1/2/3 index entries, `CHERRY_PICK_HEAD`, `AUTO_MERGE` and a `MERGE_MSG`
//! carrying git's `# Conflicts:` hint are written, an `Auto-merging` and a
//! `CONFLICT (...)` line go to stdout, and the exit status is 1.
//!
//! ## The sequencer
//!
//! `sequencer_pick_revisions()` splits on the command line, not on how many
//! commits it ends up replaying: exactly one plain `<commit>` operand takes
//! `single_pick()`, which writes no `.git/sequencer` at all, and anything else —
//! a second operand, a `<a>..<b>` range, a `^<commit>` exclusion — creates the
//! directory and runs `pick_commits()`. Both shapes are served here, and which
//! one a command line takes is [`crate::sequencer::prepare_revs`]'s `sequencer`
//! answer. A range walks, and a walked pick replays *oldest first*
//! (`prepare_revs()` flips `revs->reverse` for a pick), which is the only order
//! in which the replayed commits apply to each other. The on-disk state is
//! [`crate::sequencer`]'s:
//! `head`, `opts`, `abort-safety` written at the start, `todo` rewritten before
//! every instruction, the whole directory removed once the last one lands.
//!
//! That state is what the four verbs consume:
//!
//! * **`--continue`** commits the stopped pick (`continue_single_pick()`) and
//!   then replays the rest of the todo, resuming at the instruction *after* the
//!   one that stopped.
//! * **`--abort`** rewinds to `sequencer/head` with `git reset --merge`, but
//!   only when `abort-safety` still matches `HEAD`; a commit the user made by
//!   hand instead earns `warning: You seem to have moved HEAD.` and no rewind.
//! * **`--skip`** resets the stopped pick away and continues, which is why
//!   `git reset` must not delete a todo list with instructions still in it.
//! * **`--quit`** drops the state and leaves the worktree alone.
//!
//! With no sequence live each of these reduces to its single-pick form, which is
//! also where the `no cherry-pick or revert in progress` refusals come from.
//!
//! ## Empty results
//!
//! A pick whose merged tree equals the `HEAD` tree is *empty*, and git splits
//! that into two cases governed by different flags:
//!
//! - **Initially empty** (the picked commit and its parent have the same tree):
//!   committed when `--allow-empty` or `--empty=keep` is given, otherwise the
//!   pick stops. `--empty=drop` does *not* drop these.
//! - **Became empty** (the change is already upstream): committed under
//!   `--empty=keep` / `--keep-redundant-commits`, skipped with a
//!   `dropping <oid> <subject> -- patch contents already upstream` line on
//!   stderr under `--empty=drop`, and stops under the default `--empty=stop`.
//!
//! Stopping writes `CHERRY_PICK_HEAD` and `MERGE_MSG`, prints git's
//! cherry-pick-in-progress status block on stdout and its advice on stderr, and
//! exits 1 — matching stock git, whose worktree is necessarily clean at that
//! point, so the `nothing to commit, working tree clean` tail is unconditional.
//! The stop also runs `repo_rerere()` (`do_pick_commit()`'s call right after
//! `print_advice()`), so `MERGE_RR` and the `.git/rr-cache` preimage are written
//! when `rerere.enabled` is on, and a resolution already recorded there is
//! replayed into the worktree.
//!
//! ## `AUTO_MERGE`
//!
//! `merge_switch_to_result()` (merge-ort.c) records the merged tree as
//! `AUTO_MERGE` for every result it checks out — clean or conflicted, committed
//! or not — so stock leaves `.git/AUTO_MERGE` behind after a *successful*
//! `git cherry-pick <commit>` and `git rev-parse AUTO_MERGE` resolves there.
//! Only the in-process merge goes through merge-ort, which is why a
//! `--strategy=<name>` child leaves none, and why a true `--ff` pick (which
//! never merges at all) leaves none either. `allow_empty() == 2` — the
//! `--empty=drop` case — deletes it again along with `CHERRY_PICK_HEAD` and
//! `MERGE_MSG`.
//!
//! ## Supported flags
//!
//! `-x`, `-m`/`--mainline`, `--ff`/`--no-ff`, `--allow-empty`,
//! `--allow-empty-message`, `--empty=stop|drop|keep`,
//! `--keep-redundant-commits`, `-s`/`--signoff`, `--cleanup=<mode>`,
//! `-e`/`--edit`, `--no-edit`, `--commit`, `-S`/`--gpg-sign[=<key-id>]` and
//! `--no-gpg-sign`, the `--no-` forms of the above, `--quit`, the no-op `-r`, and
//! `--[no-]rerere-autoupdate`, which is handed to the `repo_rerere()` a
//! conflicted pick runs.
//!
//! `-S` carries the same three-state `opts->gpg_sign` git does: absent, empty
//! (`-S` alone, or `commit.gpgSign` — which `sequencer_init_config()` reads before
//! the command line, so the flag overrides it), or a key id. It reaches
//! `commit_tree_extended()` on the in-process path (sequencer.c:1685) and is
//! respelled as `-S<key>` for the editor path (sequencer.c:1157-1160), and
//! `save_opts()` persists it as `options.gpg-sign`. A `--continue` after a stopped
//! pick is signed by `commit.gpgSign` alone, because `continue_single_pick()`
//! spawns `git commit` with no `-S` (sequencer.c:5232-5257).
//!
//! `-e` is not a cleanup switch: `should_edit()` (sequencer.c:2203-2212) is
//! *never* true for a cherry-pick unless it was given — the tty default belongs
//! to revert alone — and when it is, `do_commit()` stops writing the object here
//! and hands the commit to `git commit -e` (sequencer.c:1728,1750-1754) through
//! [`super::replay_commit`]. `CHERRY_PICK_HEAD` is written first so the child
//! recovers the original author, the `You are currently cherry-picking commit …`
//! status block, and the cherry-pick warning, exactly as stock's does.
//!
//! ## Revision arguments
//!
//! Everything `setup_revisions()` accepts for the sequencer:
//! `<commit>`, `^<commit>`, `<a>..<b>`, `<a>...<b>`, `<a>^!`, `<a>^@`,
//! `<a>^-[<n>]`, a leading `-` for `@{-1}`, and any mix of them in one command
//! line — [`crate::sequencer::prepare_revs`] resolves the whole list through one
//! revision walk, exactly as git's does.
//!
//! The pseudo-revisions `handle_revision_pseudo_opt()` claims out of the same
//! list are served too: `--not`, `--all`, `--branches[=<pattern>]`,
//! `--tags[=<pattern>]`, `--remotes[=<pattern>]`, `--glob=<pattern>`,
//! `--exclude=<pattern>`, `--single-worktree`, `--no-walk[=<mode>]` and
//! `--do-walk`, and `setup_revisions()`'s own `--stdin`. So is
//! the part of `handle_revision_opt()` that shapes the selection — `--reverse`,
//! `--max-count`, `-<n>`, `-n<n>` and `--skip`. `--bisect`, `--reflog`,
//! `--indexed-objects`, `--alternate-refs`, `--exclude-hidden=<section>`,
//! `--filter=<spec>` and the rest of `handle_revision_opt()`'s walk options are
//! not, so those reach stage 5 as unknown options where stock walks them.
//!
//! The `-X` values `gix-merge` cannot express are refused by the shared
//! `merge_tree::StrategyOptions`, at the point the merge would have used them.
//! `-Xrenormalize` is applied as `merge.renormalize` on a private copy of the repository.
//!
//! Repository state for a successful pick matches git: the author signature
//! (name, email and time) is preserved from the picked commit, the committer
//! comes from configuration, and the reflog entry is `cherry-pick: <subject>`
//! (or `cherry-pick: fast-forward`) — the sequencer's own wording, from
//! `sequencer_reflog_action()`. A pick that *stopped* and is finished by
//! `--continue` is logged differently, `commit (cherry-pick): <subject>`,
//! because `continue_single_pick()` hands the commit to a plain `git commit`
//! that names itself (`continue_single_pick()` runs that `git commit` in process).
//! Mailmap is not applied to the printed
//! identities, so a repository that rewrites the picked author via `.mailmap`
//! would see a different ` Author:`. The detached-HEAD status header names the
//! current commit rather than the reflog-recorded detach point.
//!
//! The worktree-update helper below is a verbatim port of the one in
//! `porcelain::merge`; it cannot be shared because that module is private and
//! this port may only add a single file.

use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;
use gix::index::entry::{Mode, Stat};
use gix::objs::tree::EntryMode;
use gix::prelude::ObjectIdExt;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

/// git's own `cherry-pick` usage block, verbatim, including the trailing blank
/// line. Printed on stderr for every 129 exit that is not a value error.
const USAGE: &str = "\
usage: git cherry-pick [--edit] [-n] [-m <parent-number>] [-s] [-x] [--ff]
                       [-S[<keyid>]] <commit>...
   or: git cherry-pick (--continue | --skip | --abort | --quit)

    --quit                end revert or cherry-pick sequence
    --continue            resume revert or cherry-pick sequence
    --abort               cancel revert or cherry-pick sequence
    --skip                skip current commit and continue
    --[no-]cleanup <mode> how to strip spaces and #comments from message
    -n, --no-commit       don't automatically commit
    --commit              opposite of --no-commit
    -e, --[no-]edit       edit the commit message
    -s, --[no-]signoff    add a Signed-off-by trailer
    -m, --[no-]mainline <parent-number>
                          select mainline parent
    --[no-]rerere-autoupdate
                          update the index with reused conflict resolution if possible
    --[no-]strategy <strategy>
                          merge strategy
    -X, --[no-]strategy-option <option>
                          option for merge strategy
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG sign commit
    -x                    append commit name
    --[no-]ff             allow fast-forward
    --[no-]allow-empty    preserve initially empty commits
    --[no-]allow-empty-message
                          allow commits with empty messages
    --[no-]keep-redundant-commits
                          deprecated: use --empty=keep instead
    --empty (stop|drop|keep)
                          how to handle commits that become empty

";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `-r`.
/// Captured byte-for-byte from stock git 2.55.0's `git cherry-pick --help-all`.
const USAGE_ALL: &str = r#"usage: git cherry-pick [--edit] [-n] [-m <parent-number>] [-s] [-x] [--ff]
                       [-S[<keyid>]] <commit>...
   or: git cherry-pick (--continue | --skip | --abort | --quit)

    --quit                end revert or cherry-pick sequence
    --continue            resume revert or cherry-pick sequence
    --abort               cancel revert or cherry-pick sequence
    --skip                skip current commit and continue
    --[no-]cleanup <mode> how to strip spaces and #comments from message
    -n, --no-commit       don't automatically commit
    --commit              opposite of --no-commit
    -e, --[no-]edit       edit the commit message
    -r                    no-op (backward compatibility)
    -s, --[no-]signoff    add a Signed-off-by trailer
    -m, --[no-]mainline <parent-number>
                          select mainline parent
    --[no-]rerere-autoupdate
                          update the index with reused conflict resolution if possible
    --[no-]strategy <strategy>
                          merge strategy
    -X, --[no-]strategy-option <option>
                          option for merge strategy
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG sign commit
    -x                    append commit name
    --[no-]ff             allow fast-forward
    --[no-]allow-empty    preserve initially empty commits
    --[no-]allow-empty-message
                          allow commits with empty messages
    --[no-]keep-redundant-commits
                          deprecated: use --empty=keep instead
    --empty (stop|drop|keep)
                          how to handle commits that become empty

"#;

/// The usage block on stderr, status 129 — git's `usage_with_options`.
fn usage() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// A single `error:` line on stderr, status 129 — git's `error()` returns from
/// an option callback, and `parse_options` exits without reprinting usage.
fn opt_error(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(129)
}

/// `fatal: <message>`, status 128 — git's `die()`.
fn fatal(message: &str) -> ExitCode {
    eprintln!("fatal: {message}");
    ExitCode::from(128)
}

/// git's sequencer failure shape: the specific `error:` line, then the generic
/// `fatal: cherry-pick failed`, status 128.
fn sequencer_failed(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    eprintln!("fatal: cherry-pick failed");
    ExitCode::from(128)
}

/// What to do with a pick whose result is empty (`--empty`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Empty {
    Stop,
    Drop,
    Keep,
}

/// `--cleanup` modes. `Default` behaves as `Strip`: `builtin/revert.c:189`
/// resolves the argument with `get_cleanup_mode(cleanup_arg, 1)`, and the `1` is
/// a literal, so whether an editor runs never enters into it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cleanup {
    Verbatim,
    Whitespace,
    Strip,
    Scissors,
    Default,
}

impl Cleanup {
    /// git's `describe_cleanup_mode()` (sequencer.c), the spelling `save_opts`
    /// records. `Default` resolves through `get_cleanup_mode(arg, use_editor=1)`
    /// — `builtin/revert.c` always passes `1` — so it names `strip`, not the
    /// `whitespace` this port's non-editor picks behave as.
    fn name(self) -> &'static str {
        match self {
            Cleanup::Verbatim => "verbatim",
            Cleanup::Whitespace => "whitespace",
            Cleanup::Strip | Cleanup::Default => "strip",
            Cleanup::Scissors => "scissors",
        }
    }
}

/// The four sequencer verbs, carrying the spelling git uses in diagnostics.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Quit,
    Continue,
    Abort,
    Skip,
}

impl Verb {
    fn name(self) -> &'static str {
        match self {
            Verb::Quit => "--quit",
            Verb::Continue => "--continue",
            Verb::Abort => "--abort",
            Verb::Skip => "--skip",
        }
    }
}

/// Everything the command line established, in the shape the pipeline consumes.
#[derive(Default)]
struct Opts<'a> {
    /// The operand list `setup_revisions()` gets, in command-line order.
    ///
    /// `PARSE_OPT_KEEP_UNKNOWN_OPT` keeps an option git's table does not contain
    /// *in argv* rather than rejecting it, so an unknown dash argument lands
    /// here beside the revisions. That placement is load-bearing:
    /// `setup_revisions()` is what claims the pseudo-revisions (`--all`,
    /// `--not`, …) out of this list, and only what it leaves behind is fatal, at
    /// stage 5.
    specs: Vec<&'a str>,
    verb: Option<Verb>,
    record_origin: bool,
    allow_ff: bool,
    allow_empty: bool,
    allow_empty_message: bool,
    no_commit: bool,
    edit: bool,
    /// `opts->edit` as git's tri-state, kept alongside [`Opts::edit`] because
    /// `save_opts` writes the key for an explicit `--no-edit` and omits it when
    /// the option was never given. `-e` is refused before any pick runs, so
    /// `Some(true)` never reaches `sequencer/opts`.
    edit_given: Option<bool>,
    signoff: bool,
    mainline: Option<u32>,
    empty: Option<Empty>,
    /// The raw, unvalidated `--cleanup` value (last-wins; `None` after
    /// `--no-cleanup`). git stores the string and validates only this final
    /// value once parsing is over, so a bad mode overwritten by a later good one
    /// never errors.
    cleanup: Option<&'a str>,
    /// `--strategy=<name>`, last-wins (`OPT_STRING`); `None` after
    /// `--no-strategy`. `None`, `recursive` and `ort` all mean the built-in
    /// three-way merge; anything else is run as a `git merge-<name>` child.
    strategy: Option<&'a str>,
    /// `-X`/`--strategy-option` values in order (`OPT_STRVEC`, so they
    /// accumulate and `--no-strategy-option` clears the whole list).
    xopts: Vec<&'a str>,
    /// `opts->gpg_sign`, git's one `char *` with three states: `None` is NULL
    /// (do not sign), `Some("")` is what a bare `-S` and `commit.gpgSign` leave
    /// (`.defval = ""`, builtin/revert.c:144), and `Some(key)` is `-S<key>`.
    gpg_sign: Option<&'a str>,
    /// Whether either spelling of the flag appeared, so `commit.gpgSign` applies
    /// only as a default — `sequencer_init_config()` runs before `parse_args()`.
    gpg_sign_given: bool,
    /// `--keep-redundant-commits` / `--no-keep-redundant-commits` on their own
    /// (`OPT_BOOL` on `opts->keep_redundant_commits`), kept apart from
    /// [`Opts::empty`] because `verify_opt_compatible` reads the two separately:
    /// `--no-keep-redundant-commits --quit` is fine while `--empty=stop --quit`
    /// is not.
    keep_redundant_flag: bool,
    /// Whether `--empty=<action>` was given at all — git's `empty_opt !=
    /// EMPTY_COMMIT_UNSPECIFIED`. Not implied by `--keep-redundant-commits`,
    /// which leaves `empty_opt` alone.
    empty_given: bool,
    /// `opts->allow_rerere_auto`: `Some(true)` for `--rerere-autoupdate`,
    /// `Some(false)` for `--no-rerere-autoupdate`, `None` for neither. Both
    /// spellings are no-ops for the pick itself and differ only here.
    rerere_auto: Option<bool>,
}

impl Opts<'_> {
    /// `allow_empty()`'s order for a commit that became empty (sequencer.c:1813-1818):
    /// `keep_redundant_commits` is tested before `drop_redundant_commits`, so
    /// `--keep-redundant-commits --empty=drop` keeps the commit.
    fn empty_action(&self) -> Empty {
        if self.keep_redundant_commits() {
            Empty::Keep
        } else if self.empty == Some(Empty::Drop) {
            Empty::Drop
        } else {
            Empty::Stop
        }
    }

    /// `opts->keep_redundant_commits` as `run_sequencer` leaves it: the flag,
    /// or `--empty=keep`, which `builtin/revert.c` folds into it for a pick.
    fn keep_redundant_commits(&self) -> bool {
        self.keep_redundant_flag || self.empty == Some(Empty::Keep)
    }
}

/// Parse `--cleanup`'s value the way git's `get_cleanup_mode` does: an unknown
/// mode is fatal (128) on the spot, not a usage error.
fn parse_cleanup(value: &str) -> Result<Cleanup, ExitCode> {
    match value {
        "verbatim" => Ok(Cleanup::Verbatim),
        "whitespace" => Ok(Cleanup::Whitespace),
        "strip" => Ok(Cleanup::Strip),
        "scissors" => Ok(Cleanup::Scissors),
        "default" => Ok(Cleanup::Default),
        other => Err(fatal(&format!("Invalid cleanup mode {other}"))),
    }
}

fn parse_empty(value: &str) -> Result<Empty, ExitCode> {
    match value {
        "stop" => Ok(Empty::Stop),
        "drop" => Ok(Empty::Drop),
        "keep" => Ok(Empty::Keep),
        other => Err(opt_error(&format!("invalid value for '--empty': '{other}'"))),
    }
}

/// `-m`'s value must be a positive integer; git rejects everything else with one
/// message regardless of whether it was unparsable or zero.
///
/// git reads it with `strtol()`, which *skips leading whitespace* and then
/// requires the remainder of the string to be consumed. That is load-bearing:
/// `-m 1` arriving as a single argument gives the callback `" 1"`, which stock
/// git accepts as 1. A plain `str::parse` rejects it.
fn parse_mainline(value: &str) -> Result<u32, ExitCode> {
    let trimmed = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let digits = trimmed.strip_prefix('+').unwrap_or(trimmed);
    match digits.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(opt_error("option `mainline' expects a number greater than zero")),
    }
}

/// git's `OPT_CMDMODE` conflict check: the four sequencer verbs share one
/// `cmd` slot, so a *second, different* verb is rejected the moment
/// `parse_options` reaches it — before the post-parse `--cleanup` validation and
/// before anything else in the pipeline. Repeating the same verb is fine.
///
/// The message names the option being parsed first and the one already stored
/// second, which is why `--abort --skip` and `--skip --abort` print the pair in
/// opposite orders. `error()` + `return -1` prints no usage block here; the exit
/// status is 129.
fn set_verb(current: &mut Option<Verb>, new: Verb) -> Result<(), ExitCode> {
    match *current {
        Some(prev) if prev != new => Err(opt_error(&verb_conflict(new, prev))),
        _ => {
            *current = Some(new);
            Ok(())
        }
    }
}

/// The `error:` line [`set_verb`] prints, split out so its wording and argument
/// order can be pinned by a test.
fn verb_conflict(new: Verb, prev: Verb) -> String {
    format!(
        "options '{}' and '{}' cannot be used together",
        new.name(),
        prev.name()
    )
}

/// `do_get_value()`'s `takes no value` refusals (parse-options.c:138-143) over
/// `builtin/revert.c`'s option table: `--<name>=<value>` on an entry carrying
/// `PARSE_OPT_NOARG`, or on the `--no-` spelling of any negatable entry, is an
/// `error:` at 129 with no usage block. `pick` selects the cherry-pick half of
/// the table over the revert half. `--commit` is the negation of the table's
/// `no-commit`, so `optname()` names it `no-no-commit`.
pub(super) fn attached_value_refused(arg: &str, pick: bool) -> Option<ExitCode> {
    use crate::parseopt::{takes_no_value, OptName};
    let (name, _) = arg.strip_prefix("--")?.split_once('=')?;
    // `OPT_CMDMODE`s and `OPT_BOOL`s (builtin/revert.c:121-167).
    const NOARG: &[&str] = &[
        "quit",
        "continue",
        "abort",
        "skip",
        "no-commit",
        "edit",
        "signoff",
        "rerere-autoupdate",
    ];
    const PICK_NOARG: &[&str] = &["ff", "allow-empty", "allow-empty-message", "keep-redundant-commits"];
    const REVERT_NOARG: &[&str] = &["reference"];
    // The negatable entries that take a value; `--empty` is `PARSE_OPT_NONEG`.
    const NEG_VALUED: &[&str] = &["cleanup", "mainline", "strategy", "strategy-option", "gpg-sign"];
    const NEG_BOOL: &[&str] = &["edit", "signoff", "rerere-autoupdate"];
    let own = if pick { PICK_NOARG } else { REVERT_NOARG };
    if NOARG.contains(&name) || own.contains(&name) {
        return Some(takes_no_value(OptName::Long(name)));
    }
    if name == "commit" {
        return Some(takes_no_value(OptName::Unset("no-commit")));
    }
    let stem = name.strip_prefix("no-")?;
    let negatable = NEG_VALUED.contains(&stem) || NEG_BOOL.contains(&stem) || own.contains(&stem);
    negatable.then(|| takes_no_value(OptName::Unset(stem)))
}

/// `optname()` for a long option, spelled as `builtin/revert.c`'s table spells
/// it — the two shorthands keep the call sites below on one line each.
fn long(name: &str) -> crate::parseopt::OptName<'_> {
    crate::parseopt::OptName::Long(name)
}

/// `optname()` for a short option, named by the character `parse_short_opt()`
/// matched.
fn short(c: char) -> crate::parseopt::OptName<'static> {
    crate::parseopt::OptName::Short(c)
}

/// An option's value: either attached (`--opt=v`, `-Xv`) or the next argument.
/// Advances `i` when it consumes that next argument, like `parse_options` does.
///
/// `name` is `optname()`'s rendering, and it follows the spelling that was
/// typed rather than the table entry: `git cherry-pick -m` is ``switch `m'``
/// while `--mainline` is ``option `mainline'``. Passing the long name for both
/// is what made the short forms report the wrong half.
fn take_value<'a>(
    attached: Option<&'a str>,
    args: &'a [String],
    i: &mut usize,
    name: crate::parseopt::OptName<'_>,
) -> Result<&'a str, ExitCode> {
    match attached {
        Some(v) => Ok(v),
        None => {
            *i += 1;
            match args.get(*i) {
                Some(v) => Ok(v.as_str()),
                None => Err(crate::parseopt::requires_value(name)),
            }
        }
    }
}

/// Walk the command line once, left to right, exactly like `parse_options`.
///
/// Returns `Err(code)` for the errors that abort parsing immediately; an
/// unknown option is appended to [`Opts::specs`] instead, exactly where
/// `PARSE_OPT_KEEP_UNKNOWN_OPT` leaves it in argv, so `setup_revisions()` gets
/// its chance at it and a later bad revision can still outrank what is left.
fn parse<'a>(args: &'a [String]) -> Result<Opts<'a>, ExitCode> {
    let mut o = Opts::default();
    let mut only_specs = false;
    let mut i = 0;

    while i < args.len() {
        let arg = args[i].as_str();
        if only_specs {
            o.specs.push(arg);
            i += 1;
            continue;
        }

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): tested on the token as typed, ahead of the
        // `=<value>` split below, because it is a `strcmp` — `--help-all=x` is
        // an unknown option, not a help request. It renders `USAGE_FULL`, which
        // for the `cherry-pick`/`revert` table keeps the hidden `-r`.
        if arg == "--help-all" {
            return Err(super::show_usage(USAGE_ALL));
        }

        if let Some(code) = attached_value_refused(arg, true) {
            return Err(code);
        }
        // Split `--name=value` once so both spellings share a match arm.
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v)),
            _ => (arg, None),
        };

        match name {
            "--" => only_specs = true,
            // parse_options_step() stops at `--end-of-options` and, under
            // PARSE_OPT_KEEP_UNKNOWN_OPT (builtin/revert.c:173-174), leaves it in argv
            // (parse-options.c:1119-1124), so setup_revisions() reads every later
            // word as an operand.
            "--end-of-options" if inline.is_none() => {
                o.specs.push(arg);
                only_specs = true;
            }

            "--quit" => set_verb(&mut o.verb, Verb::Quit)?,
            "--continue" => set_verb(&mut o.verb, Verb::Continue)?,
            "--abort" => set_verb(&mut o.verb, Verb::Abort)?,
            "--skip" => set_verb(&mut o.verb, Verb::Skip)?,

            // Stored raw; the final value is validated post-parse, not here.
            "--cleanup" => {
                o.cleanup = Some(take_value(inline, args, &mut i, long("cleanup"))?);
            }
            "--no-cleanup" => o.cleanup = None,
            "--empty" => {
                o.empty = Some(parse_empty(take_value(inline, args, &mut i, long("empty"))?)?);
                o.empty_given = true;
            }
            "--mainline" => {
                o.mainline = Some(parse_mainline(take_value(inline, args, &mut i, long("mainline"))?)?);
            }
            "--no-mainline" => o.mainline = None,
            "--strategy" => {
                o.strategy = Some(take_value(inline, args, &mut i, long("strategy"))?);
            }
            "--no-strategy" => o.strategy = None,
            "--strategy-option" => {
                let v = take_value(inline, args, &mut i, long("strategy-option"))?;
                o.xopts.push(v);
            }
            // `OPT_STRVEC`'s unset arm is `strvec_clear()`, so the negation drops
            // every `-X` seen so far rather than merely the last one.
            "--no-strategy-option" => o.xopts.clear(),
            // `PARSE_OPT_OPTARG`: a long option takes a value only when it is
            // attached with `=`, so `--gpg-sign <rev>` signs with the default key
            // and leaves `<rev>` an operand.
            "--gpg-sign" => {
                o.gpg_sign = Some(inline.unwrap_or(""));
                o.gpg_sign_given = true;
            }
            "--no-gpg-sign" => {
                o.gpg_sign = None;
                o.gpg_sign_given = true;
            }

            "--commit" => o.no_commit = false,
            "--no-commit" => o.no_commit = true,
            "--edit" => {
                o.edit = true;
                o.edit_given = Some(true);
            }
            "--no-edit" => {
                o.edit = false;
                o.edit_given = Some(false);
            }
            "--signoff" => o.signoff = true,
            "--no-signoff" => o.signoff = false,
            "--ff" => o.allow_ff = true,
            "--no-ff" => o.allow_ff = false,
            "--allow-empty" => o.allow_empty = true,
            "--no-allow-empty" => o.allow_empty = false,
            "--allow-empty-message" => o.allow_empty_message = true,
            "--no-allow-empty-message" => o.allow_empty_message = false,
            // `OPT_BOOL(0, "keep-redundant-commits", &opts->keep_redundant_commits, ...)`
            // (builtin/revert.c:156) leaves `empty_opt` alone: `run_sequencer` only
            // ORs `--empty=keep` into it afterwards (builtin/revert.c:180-181), so
            // `--empty=drop --no-keep-redundant-commits` still drops.
            "--keep-redundant-commits" => o.keep_redundant_flag = true,
            "--no-keep-redundant-commits" => o.keep_redundant_flag = false,
            // rerere only ever participates in conflict resolution, and every
            // conflicted pick is refused below, so both spellings are no-ops for
            // the pick — but `verify_opt_compatible` still reads which was given.
            "--rerere-autoupdate" => o.rerere_auto = Some(true),
            "--no-rerere-autoupdate" => o.rerere_auto = Some(false),

            // `PARSE_OPT_KEEP_UNKNOWN_OPT`: kept in argv for `setup_revisions()`.
            _ if name.starts_with("--") => o.specs.push(arg),

            // Short options, including clusters like `-xn` and attached values
            // like `-Xtheirs` / `-m1` / `-S<keyid>`. A non-ASCII argument cannot
            // be a cluster of git's short options, so it goes straight to the
            // unknown pile rather than being sliced at a non-char boundary.
            _ if name.len() > 1 && name.starts_with('-') && name.is_ascii() => {
                let bytes = name.as_bytes();
                let mut c = 1;
                while c < bytes.len() {
                    let rest = &name[c + 1..];
                    let attached = (!rest.is_empty()).then_some(rest);
                    match bytes[c] {
                        b'x' => o.record_origin = true,
                        b'n' => o.no_commit = true,
                        b'e' => {
                            o.edit = true;
                            o.edit_given = Some(true);
                        }
                        // `OPT_NOOP_NOARG('r', NULL)` — builtin/revert.c's
                        // `base_options[]`, between `--edit` and `--signoff`.
                        // Hidden, no long form, and it accepts nothing: it is
                        // swallowed and the rest of the cluster keeps parsing,
                        // which is why `-rn` and `-rx` behave as `-n` and `-x`.
                        // An attached value (`-r=1`) is left to fall through the
                        // cluster as the unknown `=`, and `--no-r` never matches
                        // an option with no long name — both reach stage 5 and
                        // come back out as the usage error.
                        b'r' => {}
                        b's' => o.signoff = true,
                        b'm' => {
                            let v = take_value(attached, args, &mut i, short('m'))?;
                            o.mainline = Some(parse_mainline(v)?);
                            break;
                        }
                        b'X' => {
                            let v = take_value(attached, args, &mut i, short('X'))?;
                            o.xopts.push(v);
                            break;
                        }
                        // `-S` takes an *optional* key id, so a bare `-S` never
                        // reaches into the next argument; anything attached to it
                        // — `-Skeyid`, and the rest of a cluster like `-nSkeyid`
                        // — is the key.
                        b'S' => {
                            o.gpg_sign = Some(attached.unwrap_or(""));
                            o.gpg_sign_given = true;
                            break;
                        }
                        // parse_options_step() tests `internal_help` inside the
                        // short-option loop and answers at once, on stdout —
                        // never through `usage()`, whose stderr belongs to
                        // rejections. `revert` shares this table.
                        b'h' => return Err(super::show_usage(USAGE)),
                        _ => {
                            // The whole cluster is kept as typed, letters
                            // already consumed above included.
                            o.specs.push(arg);
                            break;
                        }
                    }
                    c += 1;
                }
            }

            // Any other dashed argument: unknown, so kept for stage 5.
            _ if name.len() > 1 && name.starts_with('-') => o.specs.push(arg),

            _ => o.specs.push(arg),
        }
        i += 1;
    }

    Ok(o)
}

pub fn cherry_pick(args: &[String]) -> Result<ExitCode> {
    // `sequencer_init_config()` comes before `parse_args()` (builtin/revert.c:313):
    // its `commit.cleanup` warnings print whatever the command line says.
    let config_cleanup = crate::sequencer::init_config_cleanup(crate::setup::discover().ok().as_ref());
    let mut opts = match parse(args) {
        Ok(o) => o,
        Err(code) => return Ok(code),
    };

    // --- stage 1 (tail): validate the final `--cleanup` value -------------
    // git's `parse_args` stores `--cleanup` raw and runs `get_cleanup_mode` on
    // the final value right after option parsing — before the sequencer verbs,
    // before revision resolution, before the no-revision usage error. A bad mode
    // dies `fatal: Invalid cleanup mode <v>` (128) here and nowhere later.
    let cleanup: Option<Cleanup> = match opts.cleanup {
        Some(raw) => match parse_cleanup(raw) {
            Ok(mode) => Some(mode),
            Err(code) => return Ok(code),
        },
        // No `--cleanup`: `commit.cleanup` from `git_sequencer_config()` stands, as
        // an explicit mode (sequencer.c:281-295).
        None => config_cleanup.as_deref().and_then(|v| parse_cleanup(v).ok()),
    };

    // --- stage 2: sequencer verbs ----------------------------------------
    if let Some(verb) = opts.verb {
        return handle_verb(verb, &opts);
    }

    // --- stage 2b: `--ff`'s own incompatibility list -----------------------
    //
    // `if (opts->allow_ff) verify_opt_compatible(me, "--ff", …)` — the second
    // `verify_opt_compatible` in `run_sequencer`, in its declaration order:
    // `--signoff`, `--no-commit`, `-x`, `--edit`. `--ff` replays the commit by
    // moving `HEAD`, so none of the four — which all want a *new* commit
    // object — can be honoured.
    //
    // Placed between the verb check above and the no-revision usage below
    // because git's sits there: `git cherry-pick --ff -n` reports the conflict
    // (128) rather than usage (129), while `--ff -n --quit` is caught one step
    // earlier and blames `--quit`. `--edit` is git's `opts->edit > 0`, i.e.
    // given as `--edit`/`-e` — `--no-edit` leaves it 0 and passes.
    if opts.allow_ff {
        for (name, given) in [
            ("--signoff", opts.signoff),
            ("--no-commit", opts.no_commit),
            ("-x", opts.record_origin),
            ("--edit", opts.edit),
        ] {
            if given {
                return Ok(fatal(&format!("cherry-pick: {name} cannot be used with --ff")));
            }
        }
    }

    // --- stage 3: nothing to pick ----------------------------------------
    if opts.specs.is_empty() {
        return Ok(usage());
    }

    let mut repo = crate::setup::discover()?;
    // Every pick writes its commit through `commit_tree()`, whose strict identity
    // lookups (commit.c:1709-1714) are judged before the defaults are injected.
    crate::settle_commit_identity(&mut repo);
    let repo = repo;
    // ```c
    // if (!strcmp(k, "commit.gpgsign")) {
    //         free(opts->gpg_sign);
    //         opts->gpg_sign = git_config_bool(k, v) ? xstrdup("") : NULL;
    //         return 0;
    // }
    // ```
    //
    // (sequencer.c:302-306.) `sequencer_init_config()` runs before `parse_args()`,
    // so this is the default that either spelling of `-S` overrides. Skipping it
    // was a silent divergence rather than a missing flag: a repository configured
    // to sign got unsigned cherry-picks at exit 0 with no diagnostic.
    if !opts.gpg_sign_given && repo.config_snapshot().boolean("commit.gpgSign") == Some(true) {
        opts.gpg_sign = Some("");
    }
    // `pull.twohead` is the sequencer's `default_strategy` (sequencer.c:308-320):
    // the first value only, cut at its first space. `run_sequencer()` adopts it
    // when no `--strategy` was given (builtin/revert.c:222-225), so
    // `-c pull.twohead=bogus cherry-pick X` runs `git merge-bogus` and fails.
    let default_strategy = crate::sequencer::default_strategy(&repo);
    if opts.strategy.is_none() {
        opts.strategy = default_strategy.as_deref();
    }
    // The whole sequence (tree build, commit, HEAD move, worktree update) is one
    // logical write; hold the coordinator lock across all of it, like `merge`.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // --- stage 4: resolve every revision, in order ------------------------
    //
    // `setup_revisions` walks the whole argument list and dies on the *first*
    // spec that fails to resolve, regardless of what comes after it, so a bad
    // revision outranks every later diagnosis: `main..feature does-not-exist`
    // must report `bad revision 'does-not-exist'` (128) rather than anything
    // stage 5 or 6 would have said. Ranges, `^` exclusions and mixed lists all
    // go through the one walk [`crate::sequencer::prepare_revs`] runs, which is
    // also where a pick's oldest-first replay order comes from.
    let revs = crate::sequencer::prepare_revs(&repo, &opts.specs, crate::sequencer::Action::Pick)?;
    if let Some(message) = revs.setup_revisions_fatal() {
        eprint!("{message}");
        return Ok(ExitCode::from(128));
    }

    // --- stage 5: options git kept but never consumed ----------------------
    //
    // `run_sequencer`'s `if (argc > 1) usage_with_options(...)` fires on what
    // `setup_revisions` handed back, so it outranks everything the sequencer
    // itself diagnoses below — an unknown option with an empty commit set is a
    // usage error (129), not `empty commit set passed` (128).
    if matches!(revs, crate::sequencer::Revs::UnknownOption) {
        return Ok(usage());
    }

    // --- stage 6: pending objects that are not commit-ish ------------------
    let (picks, sequence) = match revs {
        crate::sequencer::Revs::Picks { commits, sequencer } => (commits, sequencer),
        crate::sequencer::Revs::NotACommit { name, kind } => {
            return Ok(sequencer_failed(&format!("{name}: can't cherry-pick a {kind}")));
        }
        // All handled above; `prepare_revs` returns each exactly once.
        crate::sequencer::Revs::BadRevision(_)
        | crate::sequencer::Revs::BadObject(_)
        | crate::sequencer::Revs::InvalidRange { .. }
        | crate::sequencer::Revs::Fatal(_)
        | crate::sequencer::Revs::Died(_)
        | crate::sequencer::Revs::UnknownOption => {
            unreachable!("stage 4 and stage 5 return on these")
        }
    };
    // `walk_revs_populate_todo`'s tail: a selection that named no commit at all
    // — an empty range, or nothing but exclusions — is refused before any
    // sequencer state is written.
    if picks.is_empty() {
        return Ok(sequencer_failed("empty commit set passed"));
    }

    // `unborn = repo_get_oid(r, "HEAD", &head)` and, for an unborn branch,
    // `oidcpy(&head, the_hash_algo->empty_tree)` (sequencer.c:2317-2326): the picks
    // go onto the empty tree and the first commit is a root commit.
    let head = repo.head()?;
    let unborn = head.is_unborn();
    let head_id = match head.id() {
        Some(id) => id.detach(),
        None if unborn => ObjectId::empty_tree(repo.object_hash()),
        None => anyhow::bail!("HEAD does not point to a commit"),
    };
    drop(head);

    // --- stage 7: start the sequence ---------------------------------------
    //
    // `sequencer_pick_revisions` splits on the command line rather than on how
    // many commits it ends up replaying: exactly one plain `<commit>` operand
    // takes `single_pick`, which never touches `.git/sequencer` (git's own
    // comment: that is what makes it "possible to cherry-pick in the middle of a
    // cherry-pick sequence"). Anything else — a second operand, a range, a `^`
    // exclusion — creates the directory and runs `pick_commits`, which is the
    // `sequence` flag `prepare_revs` returned.
    //
    // This runs *before* the index refusal in `pick_one` because git's does:
    // `create_seq_dir()`/`save_head()`/`save_opts()` are all in
    // `sequencer_pick_revisions`, and the refusal comes out of the first
    // `do_pick_commit` inside `pick_commits` — which `pick_commits` reaches only
    // after `save_todo()` has written the instruction it is about to run. So a
    // multi-commit pick turned away for a dirty index still leaves the whole
    // sequencer state — todo list included — behind, and a *second* one is then
    // refused as "already in progress".
    let todo = build_todo(&repo, &picks)?;

    if sequence {
        let git_dir = repo.git_dir();
        // `create_seq_dir` refuses over a live sequence; `cmd_cherry_pick` turns
        // that `-1` into `die(_("cherry-pick failed"))`.
        if crate::sequencer::create(&repo)?.is_err() {
            return Ok(sequencer_failed_tail());
        }
        // `save_head(oid_to_hex(&oid))` after a `repo_get_oid(r, "HEAD", &oid)` that
        // failed on an unborn branch (sequencer.c:5746-5751) writes an `oid` nothing
        // initialised; the null id stands in for it here.
        crate::sequencer::save_head(git_dir, if unborn { ObjectId::null(repo.object_hash()) } else { head_id })?;
        crate::sequencer::save_opts(git_dir, &saved_opts(&opts, cleanup))?;
        crate::sequencer::update_abort_safety_file(&repo)?;
    }

    // Committer identity, shared by every pick in the sequence.
    let committer = repo
        .committer()
        .ok_or_else(|| anyhow::anyhow!("committer identity is not configured"))??;
    let committer_ident = format!("{} <{}>", committer.name, committer.email);

    let env = PickEnv {
        repo: &repo,
        opts: &opts,
        cleanup,
        committer,
        committer_ident: &committer_ident,
        should_interrupt: AtomicBool::new(false),
    };
    let mut state = PickState {
        // The index as it stands — `pick_one` is what refuses an unmerged or
        // dirty one, as `do_pick_commit` does. Carried forward across picks so
        // filesystem stats are reused and a later `status` stays cheap.
        index: repo.index_or_load_from_head()?.into_owned(),
        head_id,
        unborn,
    };
    read_and_refresh_cache(&repo, &mut state.index, false)?;
    run_todo(&env, &mut state, &todo, 0, sequence)
}

/// `read_and_refresh_cache()` (sequencer.c:2612-2639), which `sequencer_pick_revisions()` runs
/// first (sequencer.c:5677): `refresh_index(r->index, REFRESH_QUIET|REFRESH_UNMERGED, ...)` and
/// the index written back under `COMMIT_LOCK | SKIP_IF_UNCHANGED`. An entry the refresh hashes
/// reads its attributes, and with them the index's sparse patterns (attr.c:821). The refresh
/// `pick_commits()` repeats (sequencer.c:5134) finds the index it just wrote and moves nothing.
///
/// `cache_changed` is the flag the in-core index already carries: `SKIP_IF_UNCHANGED` tests
/// `istate->cache_changed`, which no write clears (read-cache.c:3333-3337), so an index an
/// earlier `unpack_trees()` built in the same process is written whatever the refresh finds.
pub(super) fn read_and_refresh_cache(
    repo: &gix::Repository,
    index: &mut gix::index::File,
    cache_changed: bool,
) -> Result<bool> {
    if repo.workdir().is_none() {
        return Ok(cache_changed);
    }
    // A refresh that dies on its first hashed entry dies before anything is refreshed.
    super::read_tree::StatCtx::refresh_or_die(repo, index)?;
    let flags = super::update_index::RefreshFlags { quiet: true, allow_unmerged: true, ..Default::default() };
    let before: Vec<Stat> = index.entries().iter().map(|e| e.stat).collect();
    super::update_index::refresh_index(repo, index, flags, None, None)?;
    // `SKIP_IF_UNCHANGED` writes only what `refresh_cache_ent()` replaced: an entry whose stat
    // data it renewed. A racily clean entry it verified is marked `CE_UPTODATE` in core only
    // (read-cache.c:1406-1420), and unlike `update-index` (builtin/update-index.c:740-750) the
    // sequencer does not rewrite an index over a racy timestamp.
    let changed = crate::index_racy::split_index_tweaked(repo, index)
        || index.entries().len() != before.len()
        || index.entries().iter().zip(&before).any(|(e, stat)| e.stat != *stat);
    if changed || cache_changed {
        crate::index_racy::write(repo, index)?;
    }
    Ok(changed || cache_changed)
}

/// `verify_uptodate()` of each entry `twoway_merge()` hands `merged_entry()` or
/// `deleted_entry()` — the index at `old_tree`'s entry, which `new_tree` changes or drops
/// (unpack-trees.c:2944-2993, :2224-2286) — in the `unpack_trees()` merge-ort's `checkout()`
/// and `checkout_fast_forward()` run: `ie_match_stat()` of a racily clean regular file hashes
/// it with its attributes read from `o->src_index` (attr.c:821, dir.c:1557-1574).
fn twoway_uptodate_attr_reads(
    repo: &gix::Repository,
    index: &gix::index::File,
    old_tree: ObjectId,
    new_tree: ObjectId,
) -> Result<()> {
    let Some(workdir) = repo.workdir() else {
        return Ok(());
    };
    let flat = |tree: ObjectId| -> Result<HashMap<BString, (ObjectId, Mode)>> {
        let state = repo.index_from_tree(&tree)?;
        let backing = state.path_backing();
        Ok(state.entries().iter().map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode))).collect())
    };
    let (old, new) = (flat(old_tree)?, flat(new_tree)?);
    let backing = index.path_backing();
    for e in index.entries() {
        let path = e.path_in(backing);
        if e.stage_raw() != 0 || e.flags.intersects(gix::index::entry::Flags::UPTODATE | gix::index::entry::Flags::SKIP_WORKTREE) {
            continue;
        }
        let at_old = old.get(path).filter(|o| **o == (e.id, e.mode));
        if at_old.is_none() || new.get(path) == at_old {
            continue;
        }
        if crate::index_racy::ie_match_stat_compares_data(repo, index, e, &workdir.join(gix::path::from_bstr(path))) {
            crate::unpack_sparse::convert_attrs(
                repo,
                path,
                crate::unpack_sparse::Istate::Source,
                crate::unpack_sparse::Direction::Checkin,
            );
        }
    }
    Ok(())
}

/// `walk_revs_populate_todo`: one `pick <abbrev> <subject>` instruction per
/// commit, in the order they will be replayed.
///
/// The abbreviation is `short_commit_name()`, taken once here — the todo file
/// records what the abbreviation was when the sequence started, while the
/// diagnostics a stopped pick prints re-abbreviate against the repository as it
/// stands then.
fn build_todo(
    repo: &gix::Repository,
    picks: &[ObjectId],
) -> Result<Vec<crate::sequencer::TodoItem>> {
    picks
        .iter()
        .map(|id| {
            let commit = repo.find_commit(*id)?;
            let subject = gix::objs::commit::MessageRef::from_bytes(commit.message_raw()?)
                .summary()
                .to_str_lossy()
                .into_owned();
            Ok(crate::sequencer::TodoItem {
                action: crate::sequencer::Action::Pick,
                oid: *id,
                abbrev: id.attach(repo).shorten_or_id().to_string(),
                subject,
            })
        })
        .collect()
}

/// `save_opts`'s view of the command line: which options a `--continue` would
/// have to restore.
///
/// `--empty=drop` is git's `drop_redundant_commits` and `--empty=keep` folds
/// into `keep_redundant_commits`, which in turn "implies allow_empty"
/// (`builtin/revert.c`) — so `--empty=keep` alone writes both keys, exactly as
/// stock does.
fn saved_opts<'a>(opts: &'a Opts<'a>, cleanup: Option<Cleanup>) -> crate::sequencer::SavedOpts<'a> {
    // `keep_redundant_commits ||= (empty_opt == KEEP_EMPTY_COMMIT)` and
    // `drop_redundant_commits = (empty_opt == DROP_EMPTY_COMMIT)`
    // (builtin/revert.c:180-181) are set independently, so both keys can be saved.
    let keep_redundant = opts.keep_redundant_commits();
    crate::sequencer::SavedOpts {
        no_commit: opts.no_commit,
        edit: opts.edit_given,
        allow_empty: opts.allow_empty || keep_redundant,
        allow_empty_message: opts.allow_empty_message,
        drop_redundant_commits: opts.empty == Some(Empty::Drop),
        keep_redundant_commits: keep_redundant,
        signoff: opts.signoff,
        record_origin: opts.record_origin,
        allow_ff: opts.allow_ff,
        mainline: opts.mainline.unwrap_or(0),
        strategy: opts.strategy,
        // `save_opts()` writes `options.gpg-sign` only for a set `opts->gpg_sign`
        // (sequencer.c:3711-3713), so an unsigned sequence records no key at all.
        gpg_sign: opts.gpg_sign,
        xopts: &opts.xopts,
        allow_rerere_auto: opts.rerere_auto,
        default_msg_cleanup: cleanup.map(Cleanup::name),
    }
}

/// Everything a pick reads that does not change between picks in a sequence.
struct PickEnv<'a> {
    repo: &'a gix::Repository,
    opts: &'a Opts<'a>,
    cleanup: Option<Cleanup>,
    committer: gix::actor::SignatureRef<'a>,
    committer_ident: &'a str,
    should_interrupt: AtomicBool,
}

/// What one pick hands to the next.
struct PickState {
    index: gix::index::File,
    /// `head` in `do_pick_commit()`: the empty tree while `unborn`.
    head_id: ObjectId,
    /// `HEAD` names a branch with no commit yet; cleared by the first commit.
    unborn: bool,
}

/// Whether a pick landed or stopped the sequence.
enum PickOutcome {
    Done,
    /// git printed the refusal itself; this is the status to exit with.
    Stopped(ExitCode),
}

/// `pick_commits`: replay `todo[start..]`.
///
/// When a sequence is live the todo list is rewritten at the *top* of every
/// iteration — keeping the instruction about to run, so a stop leaves the file
/// beginning with the pick that stopped — and the abort-safety marker is
/// refreshed at the bottom of each one, which is `do_pick_commit`'s `leave:`
/// label and therefore happens whether the pick landed or not.
fn run_todo(
    env: &PickEnv<'_>,
    state: &mut PickState,
    todo: &[crate::sequencer::TodoItem],
    start: usize,
    sequence: bool,
) -> Result<ExitCode> {
    let git_dir = env.repo.git_dir();
    for (i, item) in todo.iter().enumerate().skip(start) {
        if sequence {
            crate::sequencer::save_todo(git_dir, todo, i)?;
        }
        let outcome = pick_one(env, state, item);
        if sequence {
            crate::sequencer::update_abort_safety_file(env.repo)?;
        }
        match outcome? {
            PickOutcome::Done => {}
            PickOutcome::Stopped(code) => return Ok(code),
        }
    }
    // "Sequence of picks finished successfully; cleanup by removing the
    // .git/sequencer directory."
    if sequence {
        crate::sequencer::remove_state(git_dir);
    }
    Ok(ExitCode::SUCCESS)
}

/// `do_pick_commit` for one instruction.
fn pick_one(
    env: &PickEnv<'_>,
    state: &mut PickState,
    item: &crate::sequencer::TodoItem,
) -> Result<PickOutcome> {
    let PickEnv {
        repo,
        opts,
        cleanup,
        committer,
        committer_ident,
        should_interrupt,
    } = env;
    let (repo, opts, cleanup) = (*repo, *opts, *cleanup);
    let committer = *committer;
    let committer_ident: &str = committer_ident;
    let hash = repo.object_hash();
    let pick_id = item.oid;
    let head_id = state.head_id;
    let pick = repo.find_commit(pick_id)?;

    // `do_pick_commit()` refreshes the index before it merges, and the first entry whose stat data
    // cannot vouch for it is hashed from the work tree: an unreadable `core.bigFileThreshold` or a
    // bad `--attr-source` dies there.
    super::read_tree::StatCtx::refresh_or_die(repo, &state.index)?;

    // --- the index gate, and with it the *ours* side ------------------
    //
    // `do_pick_commit` inspects the index before it so much as looks at the
    // picked commit's parents, so an unmerged or dirty index outranks "is a
    // merge but no -m option was given". Being here rather than once before the
    // sequence is what leaves `.git/sequencer/todo` behind on the refusal:
    // `pick_commits` writes the instruction it is about to run first.
    let head_tree = if opts.no_commit {
        // `write_index_as_tree`: under `--no-commit` the *ours* side is the
        // index written out as a tree, so a staged change is merged through and
        // repeated picks stack on what the previous one left staged. The only
        // demand is that the index be merged — `cache_tree_update()` names every
        // conflicted entry on its way out.
        if let Some(unmerged) = unmerged_entries(&state.index) {
            // `verify_cache()` (cache-tree.c:171-184) caps the list at ten
            // lines and a bare `...`; the shared reporter carries that cap.
            super::write_tree::report_tree_build_failure(
                &gix::index::extension::tree::update::Error::Unmerged(unmerged),
            );
            eprintln!("error: your index file is unmerged.");
            return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
        }
        // `write_index_as_tree(&head, r->index, r->index_file, 0, NULL)` (sequencer.c:2314) reads
        // the index file again and, when its cache-tree is not fully valid, writes the trees
        // `cache_tree_update()` builds and the index with them (cache-tree.c:810-844): an empty
        // index leaves the empty tree in the odb and a TREE extension in the file even when
        // the merge after it fails.
        let mut on_disk = super::write_tree::open_index_for_update(&repo)?;
        match super::write_tree::refresh_cache_tree(&repo, &mut on_disk, false)? {
            Ok(id) => id,
            Err(err) => {
                super::write_tree::report_tree_build_failure(&err);
                eprintln!("error: your index file is unmerged.");
                return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
            }
        }
    } else {
        let head_tree = if state.unborn {
            // `index_differs_from(r, unborn ? empty_tree_oid_hex() : "HEAD", ...)`
            // (sequencer.c:2327).
            head_id
        } else {
            repo.find_commit(head_id)?.tree_id()?.detach()
        };
        if unmerged_entries(&state.index).is_some() {
            // `error_dirty_index`'s first move is `repo_read_index_unmerged()`,
            // which hands an unmerged index to `error_resolve_conflict`: that
            // prints the error unconditionally and the two-line direction only
            // under `advice.resolveConflict`.
            eprintln!("error: Cherry-picking is not possible because you have unmerged files.");
            crate::advice::Advice::ResolveConflict.advise_plain(
                "Fix them up in the work tree, and then use 'git add/rm <file>'\n\
                 as appropriate to mark resolution and make a commit.",
            );
            return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
        }
        if index_differs_from(&repo, &state.index, head_tree)? {
            eprintln!("error: your local changes would be overwritten by cherry-pick.");
            // `error_dirty_index` (sequencer.c) gates its one-line direction on
            // `advice.commitBeforeMerge`; the `error:` line above always prints.
            crate::advice::Advice::CommitBeforeMerge
                .advise_plain("commit your changes or stash them to proceed.");
            return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
        }
        head_tree
    };
    // `discard_index(r->index)` (sequencer.c:2331): `do_recursive_merge()` and
    // `fast_forward_to()` read the index again (sequencer.c:763, :657), an `index_state` with
    // the timestamp of the file, no `CE_UPTODATE` marks and no sparse patterns loaded.
    state.index = repo.index_or_load_from_head()?.into_owned();
    crate::unpack_sparse::fresh_index();

    // --- pick the base (mainline) parent ------------------------------
    let parents: Vec<ObjectId> = pick.parent_ids().map(|id| id.detach()).collect();
    let base_id: Option<ObjectId> = if parents.is_empty() {
        // git's `do_pick_commit` tests `!commit->parents` *first*: a root
        // commit is replayed against the empty tree and `-m` is never
        // consulted, so `-m 1 <root>` is accepted rather than rejected.
        None
    } else {
        match opts.mainline {
            // `-m N` is legal on a non-merge as long as parent N exists, so a
            // plain commit accepts `-m 1` and behaves exactly as without it.
            Some(n) => match parents.get(n as usize - 1) {
                Some(id) => Some(*id),
                None => {
                    return Ok(PickOutcome::Stopped(sequencer_failed(&format!(
                        "commit {pick_id} does not have parent {n}"
                    ))));
                }
            },
            None => match parents.len() {
                1 => Some(parents[0]),
                _ => {
                    return Ok(PickOutcome::Stopped(sequencer_failed(&format!(
                        "commit {pick_id} is a merge but no -m option was given."
                    ))));
                }
            },
        }
    };

    let pick_tree = pick.tree_id()?.detach();
    let base_tree = match base_id {
        Some(id) => repo.find_commit(id)?.tree_id()?.detach(),
        None => ObjectId::empty_tree(hash),
    };

    // `do_recursive_merge()` and `checkout_fast_forward()` take the index lock before they
    // touch anything (sequencer.c:760, merge.c:65), and their -1 is
    // `PICK_RESULT_ERROR`.
    if crate::lock::index_lock_refuses_pick(repo)? {
        return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
    }

    // `--ff`: HEAD is exactly the picked commit's parent, so replaying the
    // change is a fast-forward. git prints nothing in this case.
    // `(parent && oideq(&parent->object.oid, &head)) || (!parent && unborn)`
    // (sequencer.c:2366-2368): a root commit fast-forwards an unborn branch.
    if opts.allow_ff && (base_id == Some(head_id) || (base_id.is_none() && state.unborn)) {
        // `fast_forward_to()` (sequencer.c:657-676) checks the picked tree out with
        // `checkout_fast_forward()` before it opens the `HEAD` transaction, and a
        // transaction that fails is `error("%s", err.buf)` and `return -1` — which
        // `do_pick_commit()` hands on as `PICK_RESULT_ERROR`, so the command ends on
        // `die(_("cherry-pick failed"))` with the index and work tree already moved.
        let unpack = crate::unpack_sparse::SparseCheckout::begin(repo, true, crate::merge_apply::unpack_opts());
        twoway_uptodate_attr_reads(repo, &state.index, head_tree, pick_tree)?;
        // `twoway_merge()` refuses per path as merge-ort's `checkout()` does, under the same
        // "merge" porcelain messages (merge.c:101), and `checkout_fast_forward()` returning -1
        // ends the pick on `PICK_RESULT_ERROR` (sequencer.c:657-659).
        let clobber = crate::merge_guard::verify_two_way(repo, head_tree, pick_tree, &state.index)?;
        if !clobber.is_empty() {
            clobber.report("merge");
            return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
        }
        state.index =
            update_clean_worktree(&repo, &state.index, pick_tree, unpack.as_ref(), &[], None, &should_interrupt)?;
        if let Some(message) =
            held_ref_lock(advance_head(&repo, (!state.unborn).then_some(head_id), pick_id, "cherry-pick: fast-forward".into()))?
        {
            eprintln!("error: {message}");
            return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
        }
        state.head_id = pick_id;
        state.unborn = false;
        return Ok(PickOutcome::Done);
    }

    // --- three-way tree merge -----------------------------------------
    //
    // Labels come from `get_message()` in git's `sequencer.c`: *ours* is the
    // literal `HEAD`, *theirs* is `<abbrev> (<subject>)`, and the ancestor is
    // that same string prefixed with `parent of `. They are what ends up in
    // the `<<<<<<<` / `>>>>>>>` marker lines, so they are computed from the
    // picked commit's *own* message, before `-x`/`--signoff` rewrite it.
    let pick_subject = gix::objs::commit::MessageRef::from_bytes(pick.message_raw()?)
        .summary()
        .to_str_lossy()
        .into_owned();
    let pick_short = pick_id.attach(&repo).shorten_or_id().to_string();
    let other_label = format!("{pick_short} ({pick_subject})");
    let ancestor_label = format!("parent of {other_label}");

    // --- message -----------------------------------------------------
    //
    // Built before the merge, as `do_pick_commit` does: the strategy branch
    // below writes it to `MERGE_MSG` *before* it runs the merge program.
    // `ctx->message` is never cleaned here: `MERGE_MSG` gets it raw
    // (sequencer.c:2450), trailers and all, and only `try_to_commit()` strips the
    // copy it commits (sequencer.c:1622-1630).
    let mut message: BString = pick.message_raw()?.to_owned();
    // git has no refusal here. Its only empty-message check is
    //
    // ```c
    // if ((flags & EDIT_MSG) && message_is_empty(msg, cleanup)) {
    //         res = 1; /* run 'git commit' to display error message */
    //         goto out;
    // }
    // ```
    //
    // (sequencer.c:1631-1634) inside `try_to_commit()`, which `do_commit()`
    // only calls when `EDIT_MSG` is clear (sequencer.c:1728) -- and the editing
    // path instead reaches `run_git_commit()`, which passes
    // `--allow-empty-message` for every *non*-editing commit
    // (sequencer.c:1177-1178). So a pick that is not being edited commits an
    // empty message as it stands; only `-e` can refuse one, and then it is the
    // child `git commit` that says so. Refusing here made `cherry-pick`,
    // `cherry-pick -x`, `cherry-pick -s` and `revert` all die at 128 on any
    // commit written with `--allow-empty-message`.
    //
    // `strbuf_complete_line()` (sequencer.c:2394) is a no-op on an empty buffer,
    // and `find_commit_subject()` appends nothing when there is no subject
    // (sequencer.c:2390-2391), so an empty message stays empty rather than
    // becoming a bare newline -- which is what puts `-x`'s trailer on the first
    // line instead of the third.
    if !message.is_empty() && message.last() != Some(&b'\n') {
        message.push(b'\n');
    }
    if opts.record_origin {
        // `has_conforming_footer(&ctx->message, NULL, 0)` (sequencer.c:2416):
        // the trailer block is the shared `trailer_block_get()` port, so a last
        // paragraph of URLs is no footer (trailer.c:638-642).
        if super::commit::has_conforming_footer(&message, b"", super::commit::trailer_config()) == 0 {
            message.push(b'\n');
        }
        message.extend_from_slice(b"(cherry picked from commit ");
        message.extend_from_slice(pick_id.to_string().as_bytes());
        message.extend_from_slice(b")\n");
    }
    if opts.signoff {
        // `append_signoff(&ctx->message, 0, 0)` (sequencer.c:2455).
        super::commit::append_signoff_bytes(&mut message, committer_ident.as_bytes(), 0, false);
    }
    let subject = gix::objs::commit::MessageRef::from_bytes(message.as_bstr())
        .summary()
        .to_str_lossy()
        .into_owned();

    // --- the merge, chosen by strategy --------------------------------
    //
    // `do_pick_commit` splits on the strategy name and nothing else: no
    // strategy, `recursive` and `ort` all go to the in-process three-way
    // merge, every other name is run as a `git merge-<name>` child by
    // `try_merge_command`. Nothing validates the name first, which is why
    // `--strategy=nonexistent-strategy` reaches the child and fails there
    // with `git: 'merge-nonexistent-strategy' is not a git command`.
    let unresolved = gix::merge::tree::TreatAsUnresolved::git();
    let mut conflicted: Vec<BString> = Vec::new();
    // The `unpack_trees()` merge-ort's `checkout()` runs onto the merged tree, with the pattern
    // list it loaded before looking at any entry (unpack-trees.c:1931-1936); a `merge-<strategy>`
    // child moves the worktree itself.
    let mut unpack: Option<crate::unpack_sparse::SparseCheckout> = None;
    // `-Xrenormalize` overrides `merge.renormalize` on a private copy of the repository, which
    // has to outlive the merge outcome borrowing it.
    let renormalized: Option<gix::Repository>;
    // The index `merge_switch_to_result()` checked out and recorded the conflicts in, which
    // `do_recursive_merge()` has written by the time the pick goes on (sequencer.c:800-801).
    // `None` after a `merge-<strategy>` child, which moves the index and worktree itself.
    let mut checked_out: Option<gix::index::File> = None;
    let (tree_id, merge) = match opts.strategy {
        None | Some("recursive") | Some("ort") => {
            // git hands every `-X` to `parse_merge_opt()` here and *discards*
            // the result, so an unknown one is silently ignored rather than
            // fatal. `absorb`'s answer is dropped for the same reason.
            let mut strategy = super::merge_tree::StrategyOptions::default();
            for x in &opts.xopts {
                strategy.absorb(x);
            }
            renormalized = crate::merge_apply::with_renormalize(repo, strategy.renormalize())?;
            let repo = renormalized.as_ref().unwrap_or(repo);
            // `do_recursive_merge()` calls `init_ui_merge_options()`
            // (sequencer.c) before merging, and its `merge_recursive_config()`
            // dies on an unreadable `merge.renameLimit` & co.
            if super::merge::merge_recursive_config_check(repo).is_some() {
                return Err(crate::parseopt::silent(crate::fatal::EXIT_FATAL));
            }
            crate::merge_apply::ui_diff_algorithm_check(repo)?;
            crate::merge_apply::validate_conflict_style(repo).map_err(|r| r.into_error())?;
            let mut merge = crate::merge_apply::merge_trees(
                repo,
                base_tree,
                head_tree,
                pick_tree,
                gix::merge::blob::builtin_driver::text::Labels {
                    ancestor: Some(BStr::new(ancestor_label.as_bytes())),
                    current: Some(BStr::new("HEAD")),
                    other: Some(BStr::new(other_label.as_bytes())),
                },
                strategy.apply(repo.tree_merge_options()?)?,
            )?;
            crate::unpack_sparse::ll_merge_attrs(repo, &crate::merge_msg::content_merged_paths(&merge.conflicts));
            let tree_id = merge.tree.write()?.detach();

            // `merge_switch_to_result()` opens with `checkout(opt, head,
            // result->tree)` — an `unpack_trees()` from the tree the worktree
            // currently holds onto the merged one, which refuses per path rather
            // than write over work that is only in the worktree. The index gate
            // above cannot stand in for it: that one is `DIFF_INDEX_CACHED` and
            // blind to the worktree, so an unstaged edit reaches here and is
            // stopped only by this.
            //
            // It runs before everything below because git's does: a failed
            // `checkout()` sets `result->clean = -1` and returns, so
            // `merge_display_update_messages()` never flushes the
            // `Auto-merging`/`CONFLICT` lines, `write_auto_merge` never writes
            // `.git/AUTO_MERGE`, and `do_pick_commit`'s
            // `if (res < 0) goto leave` skips the `MERGE_MSG` write. The merged
            // tree itself is already in the object database — git writes it
            // before the checkout too.
            unpack = crate::unpack_sparse::SparseCheckout::begin(repo, true, crate::merge_apply::unpack_opts());
            twoway_uptodate_attr_reads(repo, &state.index, head_tree, tree_id)?;
            let clobber = match crate::merge_apply::renormalizes(repo) {
                true => {
                    let (clobber, compared) = crate::merge_guard::verify_two_way_checkout_direction(
                        repo,
                        head_tree,
                        tree_id,
                        &state.index,
                        merge.renormalize_attr_root,
                    )?;
                    // The stack a comparison built there is the one `check_updates()` keeps.
                    if compared && merge.renormalize_attr_root.is_none() {
                        merge.renormalize_attr_root = Some(crate::merge_apply::index_attr_root(&state.index));
                    }
                    clobber
                }
                false => crate::merge_guard::verify_two_way(repo, head_tree, tree_id, &state.index)?,
            };
            if !clobber.is_empty() {
                // `setup_unpack_trees_porcelain(&unpack_opts, "merge")`: the
                // verb in the refusal is merge-ort's, not the sequencer's, so a
                // cherry-pick reports `overwritten by merge` and only the
                // `fatal:` tail names the command.
                clobber.report("merge");
                return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
            }

            for conflict in &merge.conflicts {
                if conflict.is_unresolved(unresolved) {
                    conflicted.push(crate::merge_msg::conflict_location(conflict));
                }
            }
            // `merge_switch_to_result()` checks the result out and records the conflicted
            // entries before it displays a single message (merge-ort.c:4934-4974), so whatever
            // the checkout reports, such as an `is not a valid attribute name` line from the
            // `.gitattributes` it converts with, comes ahead of the `Auto-merging` lines.
            let mut new_index = checkout_merge_result(
                repo,
                &state.index,
                tree_id,
                unpack.as_ref(),
                &conflicted,
                merge.renormalize_attr_root,
                &should_interrupt,
            )?;
            if !conflicted.is_empty() {
                // The two steps below are `merge_switch_to_result()`'s, in its order
                // (merge-ort.c), and the order is the whole of what the extension ends up
                // looking like:
                //
                // 1. `checkout(opt, head, result->tree)` — an `unpack_trees()` onto the
                //    as-merged-as-possible tree, ending in `cache_tree_update(...,
                //    WRITE_TREE_SILENT | WRITE_TREE_REPAIR)` (unpack-trees.c:2088-2092).
                //    Every path is stage 0 at that moment, so `verify_cache()` passes and
                //    the extension is rebuilt in full — including nodes for directories
                //    the pre-pick index did not have, which is how a pick that turns
                //    `mm/fd` into a directory leaves stock a valid `mm/fd` node.
                // 2. `record_conflicted_index_entries()` — the conflicted paths' stage-0
                //    entries are swapped for their stage 1/2/3 ones, and
                //    `remove_marked_cache_entries(index, 1)` (merge-ort.c:4509)
                //    invalidates each on its way out. That is what leaves the root at
                //    `-1` while the directories the conflict did not reach keep their
                //    ids, and it is why a stale-valid root cannot survive here — stock's
                //    `git write-tree` must die with `error building trees` on this index,
                //    not hand back a cached root for a merge nobody resolved.
                //
                // Repairing after the conflicts instead made step 1 a no-op:
                // `verify_cache()` refuses an unmerged entry (cache-tree.c:218-234) and
                // `cache_tree_update()` returns before touching `istate->cache_tree`, so
                // only what the pre-pick index carried survived.
                super::write_tree::carry_and_repair_cache_tree(repo, &state.index, &mut new_index);
                merge.index_changed_after_applying_conflicts(
                    &mut new_index,
                    unresolved,
                    gix::merge::tree::apply_index_entries::RemovalMode::Prune,
                );
                for path in crate::merge_apply::unmerged_paths(&new_index) {
                    new_index.invalidate_path_in_tree(path.as_ref());
                }
                super::write_tree::prepare_offset_table(repo, &mut new_index);
            }
            // `merge_switch_to_result()` records the merged tree as `AUTO_MERGE` for every
            // result, after the checkout and before the messages (merge-ort.c:4934-4974). Only
            // this in-process arm goes through merge-ort: a `merge-<strategy>` child never
            // writes the file, which is what makes `--strategy=resolve` leave none.
            crate::merge_apply::write_auto_merge(repo, tree_id)?;

            // git's merge-ort emits messages grouped per path: an
            // `Auto-merging` line for every attempted blob merge, then a
            // `CONFLICT (...)` line for the ones it could not resolve.
            // Identical changes on both sides resolve trivially and are
            // reported by neither, which is why picking a commit that is
            // already applied stays silent.
            //
            // Rendering is [`crate::merge_msg`], the single port of
            // `path_msg()`/`merge_display_update_messages()` shared with
            // `git merge`, `rebase`, `merge-tree`, `merge-recursive` and
            // `merge-subtree`. The sequencer used to carry its own renderer that
            // knew only `content`, `add/add` and `modify/delete`, so every
            // *tree*-level class a pick can raise came out as the generic
            // content notice: a `rename/rename` read as
            // `CONFLICT (content): Merge conflict in mm/rr-a.txt`, a
            // file/directory clash lost both of its lines, a `distinct types`
            // clash lost its own, and a directory rename was reported as an
            // `add/add` on the *directory*. merge-ort renders all of them from
            // one place and so does this now — in `Approximate` mode, because
            // the worktree has already been moved by the time the lines are
            // printed and dying here would abandon a half-applied pick.
            //
            // *Ours* is `HEAD` and *theirs* is the picked commit, named the way
            // the sequencer names it everywhere else, `<short> (<subject>)`;
            // operand 1's tree is `HEAD`'s, which is what tells the renderer
            // which side a path belongs to.
            for msg in crate::merge_msg::render(
                repo,
                &merge.conflicts,
                "HEAD",
                &other_label,
                crate::merge_msg::Operand1::Tree(head_tree),
                unresolved,
                crate::merge_msg::Strictness::Approximate,
            )? {
                print!("{}", msg.text);
            }
            // `merge_display_update_messages()` ends in `diff_warn_rename_limit()`, which
            // flushes stdout before it warns (merge-ort.c:4890-4891, diff.c:7018-7029); a
            // cherry-pick always displays (`show_output`, sequencer.c:784).
            std::io::Write::flush(&mut std::io::stdout())?;
            gix::diff::diffcore_rename::Warnings {
                needed_rename_limit: merge.needed_rename_limit,
                degraded_cc_to_c: false,
            }
            .emit("merge.renamelimit");

            // `do_recursive_merge()` writes the index once, after `merge_switch_to_result()`
            // returns (sequencer.c:800-801).
            crate::index_racy::write(repo, &mut new_index)?;
            checked_out = Some(new_index);

            // `res |= write_message(ctx->message…, git_path_merge_msg(r), 0);`
            // — sequencer.c:2450, immediately after `do_recursive_merge()` and
            // before anything decides whether a commit follows. A pick that
            // commits has it consumed and unlinked again below; `--no-commit`
            // stops first, which is why stock leaves `.git/MERGE_MSG` holding
            // the picked message (and, under `-x`, its
            // `(cherry picked from commit …)` line) for the `git commit` the
            // user is expected to run next. The conflict arm rewrites it with
            // git's `# Conflicts:` block appended.
            std::fs::write(repo.git_dir().join("MERGE_MSG"), &message[..])?;
            (tree_id, Some(merge))
        }
        Some(strategy) => {
            match run_merge_strategy(
                &repo,
                strategy,
                &opts.xopts,
                base_id,
                head_id,
                pick_id,
                &message,
            )? {
                0 => {}
                res => {
                    // `if (res)` in `do_pick_commit`: the picked commit's own
                    // subject, then the resolution hints only when the child
                    // reported a conflict (status 1) rather than a refusal.
                    eprintln!("error: could not apply {pick_short}... {pick_subject}");
                    if res == 1 {
                        // Written just above the `if (res)` block, for
                        // `res == 0 || res == 1` and only when a commit is
                        // still intended. A successful pick would have it
                        // removed again by the commit, so it is only
                        // persisted on the stop.
                        if !opts.no_commit {
                            crate::sequencer::write_state_oid(&repo, "CHERRY_PICK_HEAD", pick_id, "")?;
                        }
                        crate::sequencer::print_advice(&repo, crate::sequencer::Action::Pick, opts.no_commit)?;
                    }
                    // `repo_rerere(r, opts->allow_rerere_auto)` runs on the
                    // `if (res)` path whatever produced the conflict — the
                    // external `git merge-<strategy>` child included.
                    super::rerere::repo_rerere(&repo, opts.rerere_auto)?;
                    // 2.56 folds every status but a conflict into an error:
                    //
                    // ```c
                    // if (res && res != 1)
                    //         res = -1;
                    // ```
                    //
                    // (sequencer.c:2488-2494), which `do_pick_commit()` returns as
                    // `PICK_RESULT_ERROR`, `single_pick()`/`pick_one_commit()` as
                    // -1, and `cmd_cherry_pick()` turns into `die(_("cherry-pick
                    // failed"))` (builtin/revert.c:315-316). A child that could not
                    // merge at all — `git-merge-resolve` refusing an `-X` it does
                    // not know exits 2 — therefore ends the command with 128 where
                    // 2.55 passed the child's 2 through.
                    if res != 1 {
                        return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
                    }
                    return Ok(PickOutcome::Stopped(ExitCode::from(1)));
                }
            }
            // The child wrote the result into the index and the worktree;
            // git re-reads the index and commits its tree from there.
            state.index = repo.open_index()?;
            (tree_from_index(&repo, &state.index)?, None)
        }
    };
    // What a renormalizing merge left attr.c's stack built with, for the checkout
    // `merge_switch_to_result()` runs next.
    let attr_root = merge.as_ref().and_then(|merge| merge.renormalize_attr_root);

    // --- stopped on conflict ------------------------------------------
    //
    // Checked before the empty-result guards, as git does: a conflicted pick
    // never reaches the point where emptiness would be decided.
    if let Some(new_index) = checked_out.as_ref().filter(|_| !conflicted.is_empty()) {
        let git_dir = repo.git_dir();
        // `AUTO_MERGE` — the merge result with its conflict markers — was
        // already recorded by `merge_switch_to_result()` above.
        // git's `append_conflicts_hint()` (sequencer.c:721-744): a blank line,
        // then one commented line per path the **index** still holds at a
        // non-zero stage — not per printed conflict. The two lists differ
        // wherever a conflict class spans more than the path it is named after:
        // a rename/rename leaves the shared source and both destinations
        // unmerged behind one `CONFLICT (rename/rename)` line, and a directory
        // rename leaves the carried file at its new name.
        //
        // The prefix is `comment_line_str`, not a literal `#`. Hardcoding it
        // corrupted the committed message rather than its looks: the cleanup
        // that strips this block strips `core.commentChar`, so under any other
        // setting the whole block survived into the commit object.
        let comment = super::rebase_todo::comment_prefix(&repo);
        //
        // The mode is `opts->default_msg_cleanup` (sequencer.c's
        // `do_recursive_merge()`), so `--cleanup=scissors` moves the block below
        // a cut line.
        let mut merge_msg: Vec<u8> = message.clone().into();
        crate::merge_apply::append_conflicts_hint(
            &mut merge_msg,
            &crate::merge_apply::unmerged_paths(&new_index),
            &comment,
            cleanup.map_or_else(|| crate::merge_apply::config_cleanup_is_scissors(&repo), |c| c == Cleanup::Scissors),
        );
        std::fs::write(git_dir.join("MERGE_MSG"), &merge_msg[..])?;
        // After `MERGE_MSG` (sequencer.c:2450-2451, :2487-2492).
        //
        // `CHERRY_PICK_HEAD` is not written under `--no-commit`
        // (`sequencer.c:2474-2479`):
        //
        // ```c
        // if ((command == TODO_PICK || command == TODO_REWORD ||
        //      command == TODO_EDIT) && !opts->no_commit &&
        //     (res == 0 || res == 1) &&
        //     refs_update_ref(…, "CHERRY_PICK_HEAD", &commit->object.oid, …))
        //         res = -1;
        // ```
        //
        // The comment above it says why: the ref exists "for the subsequent
        // invocation of commit to use", and `--no-commit` is the spelling that
        // says no commit follows. The strategy arm above already gates on it;
        // this one did not, which left a `git cherry-pick -n` that conflicted
        // claiming a pick was in progress — `git status` reports it, and
        // `git cherry-pick --abort` then has state stock never wrote.
        if !opts.no_commit {
            crate::sequencer::write_state_oid(repo, "CHERRY_PICK_HEAD", pick_id, "")?;
        }

        eprintln!("error: could not apply {pick_short}... {pick_subject}");
        // `print_advice(r, res == 1, opts)`: the in-tree merge reporting
        // conflicts *is* `res == 1`, so the hint always shows here. Which of the
        // two variants it is comes from `opts->no_commit`, not from the action.
        crate::sequencer::print_advice(&repo, crate::sequencer::Action::Pick, opts.no_commit)?;
        // `repo_rerere(r, opts->allow_rerere_auto)` (sequencer.c's
        // `do_pick_commit()`), immediately after `print_advice()`: a conflict a
        // previous run resolved is replayed into the worktree, a new one has its
        // preimage recorded under `.git/rr-cache`, and `MERGE_RR` names the paths
        // either way. Measured against stock 2.55.0 — `-c rerere.enabled=true
        // cherry-pick <conflicting>` leaves a `<id>/preimage` behind, which a
        // pick that skips rerere does not.
        super::rerere::repo_rerere(&repo, opts.rerere_auto)?;
        return Ok(PickOutcome::Stopped(ExitCode::from(1)));
    }

    // --- `--no-commit`: stage the applied tree, do not commit ---------
    // git leaves the result in the index and worktree and never moves HEAD;
    // a following pick reads the index it wrote as its *ours* side.
    if opts.no_commit {
        state.index = match checked_out.take() {
            Some(index) => index,
            None => update_clean_worktree(&repo, &state.index, tree_id, unpack.as_ref(), &[], attr_root, &should_interrupt)?,
        };
        return Ok(PickOutcome::Done);
    }

    // `CHERRY_PICK_HEAD` "for the subsequent invocation of commit to use", written
    // for a pick that merged cleanly or with conflicts and will be committed
    // (sequencer.c:2500-2511) — before the empty-result check, which may delete it
    // again, and the commit, which does (sequencer.c:1742-1744). Every stop below
    // leaves it behind.
    crate::sequencer::write_state_oid(repo, "CHERRY_PICK_HEAD", pick_id, "")?;

    // --- empty-result guards -----------------------------------------
    //
    // `allow == 1` is what sets `ALLOW_EMPTY` in the commit flags
    // (sequencer.c:2500-2501), so the same answer has to reach the delegated
    // `git commit` below as `--allow-empty`.
    let mut allow_empty_flag = false;
    if tree_id == head_tree {
        let initially_empty = pick_tree == base_tree;
        let action = opts.empty_action();
        let keep = action == Empty::Keep || (initially_empty && opts.allow_empty);
        allow_empty_flag = keep;
        if !keep {
            // The in-tree merge has already written its result index
            // (`write_locked_index()` in `merge_switch_to_result()`), which is the
            // `HEAD` tree here; rewriting it applies the index-write settings
            // (`index.recordEndOfIndexEntries`) to what the stop leaves behind.
            let mut written = crate::index_open::or_empty(repo)?;
            crate::index_racy::write(repo, &mut written)?;
            // `--empty` governs commits that *became* empty; an initially
            // empty one is only ever kept via `--allow-empty`/`--empty=keep`.
            if !initially_empty && action == Empty::Drop {
                // `allow_empty() == 2` deletes `CHERRY_PICK_HEAD` and unlinks
                // both `MERGE_MSG` and `AUTO_MERGE` before it reports the
                // drop, so a strategy child's `MERGE_MSG` does not survive.
                let git_dir = repo.git_dir();
                let _ = crate::refstore::state_ref_delete(&repo, "CHERRY_PICK_HEAD", "");
                let _ = std::fs::remove_file(git_dir.join("MERGE_MSG"));
                let _ = crate::refstore::state_ref_delete(&repo, "AUTO_MERGE", "");
                eprintln!(
                    "dropping {pick_id} {subject} -- patch contents already upstream"
                );
                return Ok(PickOutcome::Done);
            }
            // `run_git_commit()` adds `--cleanup=verbatim` unless `--cleanup`, `-s`
            // or `-x` was given (sequencer.c:1171-1174); the child then falls back
            // to `commit.cleanup`, whose default without an editor strips
            // whitespace.
            let verbatim = (cleanup.is_none() && !opts.signoff && !opts.record_origin)
                || repo.config_snapshot().string("commit.cleanup").is_some_and(|v| v.to_str_lossy() == "verbatim");
            // With `-e` the empty pick still goes to `do_commit()` with `EDIT_MSG`
            // (sequencer.c:2544-2548), so the `git commit -e` child writes its whole
            // template, status block included, to `COMMIT_EDITMSG` before it refuses
            // the empty commit (builtin/commit.c:911-1097); that is the editor arm below.
            if !super::replay_commit::should_edit(opts.edit_given, super::replay_commit::Action::Pick) {
                return Ok(PickOutcome::Stopped(stop_empty(
                    repo, pick_id, head_id, &message, !verbatim,
                )?));
            }
        }
    }

    // --- `-e`/`--edit`: hand the commit to `git commit` ----------------
    //
    // `do_commit()` writes the object in-process only while neither `EDIT_MSG`
    // nor `VERIFY_MSG` is set (sequencer.c:1728); an editor sends it to
    // `run_git_commit()` instead. `CHERRY_PICK_HEAD`, written above, is
    // where the child recovers everything the sequencer would otherwise
    // have supplied — the original author (so the summary keeps its ` Date:`
    // line), the `You are currently cherry-picking commit …` status block, and
    // the "It looks like you may be committing a cherry-pick" warning. git writes
    // it for every committing pick, not just a conflicted one:
    //
    // ```c
    // if ((command == TODO_PICK || command == TODO_REWORD ||
    //      command == TODO_EDIT) && !opts->no_commit &&
    //     (res == 0 || res == 1) &&
    //     refs_update_ref(…, "CHERRY_PICK_HEAD", &commit->object.oid, …))
    // ```
    //
    // (sequencer.c:2474-2479); a landing pick has it removed again by the commit.
    if super::replay_commit::should_edit(opts.edit_given, super::replay_commit::Action::Pick) {
        state.index = match checked_out.take() {
            Some(index) => index,
            None => update_clean_worktree(&repo, &state.index, tree_id, unpack.as_ref(), &[], attr_root, &should_interrupt)?,
        };
        let code = super::replay_commit::run_git_commit(
            super::replay_commit::Action::Pick,
            opts.gpg_sign,
            allow_empty_flag,
        )?;
        // `res = !!res` (sequencer.c:2570): whatever status the child `git commit`
        // exited with — its 128 on a `HEAD` it could not lock included — the pick
        // stops at 1.
        if code != ExitCode::SUCCESS {
            return Ok(PickOutcome::Stopped(ExitCode::FAILURE));
        }
        state.head_id = repo.head_id()?.detach();
        state.index = repo.open_index()?;
        return Ok(PickOutcome::Done);
    }

    // --- write the commit, preserving the original author -------------
    let author = pick.author()?;
    let author_ident = format!("{} <{}>", author.name, author.email);
    let author_time = author.time()?;

    // `try_to_commit()`'s `prepare-commit-msg` (sequencer.c:1751-1758): the hook
    // is handed `.git/COMMIT_EDITMSG` and the message is read back from it, so a
    // hook that rewrites the file changes the commit this pick writes.
    let message: BString = match crate::sequencer::prepare_commit_msg(&repo, &message, false)? {
        crate::sequencer::Prepared::NoHook => message,
        crate::sequencer::Prepared::Message(m) => m.into(),
        // `do_pick_commit()` turns `try_to_commit()`'s -1 into the same
        // `fatal: cherry-pick failed` every other failed pick ends on.
        crate::sequencer::Prepared::Failed => {
            return Ok(PickOutcome::Stopped(sequencer_failed_tail()));
        }
    };
    // ```c
    // if (flags & CLEANUP_MSG)
    //         cleanup = COMMIT_MSG_CLEANUP_ALL;
    // else if ((opts->signoff || opts->record_origin) &&
    //          !opts->explicit_cleanup)
    //         cleanup = COMMIT_MSG_CLEANUP_SPACE;
    // else
    //         cleanup = opts->default_msg_cleanup;
    //
    // if (cleanup != COMMIT_MSG_CLEANUP_NONE)
    //         strbuf_stripspace(msg,
    //           cleanup == COMMIT_MSG_CLEANUP_ALL ? comment_line_str : NULL);
    // ```
    //
    // (sequencer.c:1622-1630.) It runs after the `prepare-commit-msg` hook, on the
    // copy being committed, so `-s` or `-x` without `--cleanup` collapse the blank
    // lines their trailers put ahead of an empty message while `MERGE_MSG` keeps
    // them. Only `ALL` strips comments, and nothing here cuts at a scissors line:
    // `scissors` is a plain whitespace cleanup for an in-process commit.
    let message: BString = match cleanup {
        None if !(opts.signoff || opts.record_origin) => message,
        Some(Cleanup::Verbatim) => message,
        None | Some(Cleanup::Whitespace) | Some(Cleanup::Scissors) => {
            cleanup_message(&message, Cleanup::Whitespace, &super::commit::comment_prefix(&repo.config_snapshot()))
        }
        Some(mode @ (Cleanup::Strip | Cleanup::Default)) => cleanup_message(&message, mode, &super::commit::comment_prefix(&repo.config_snapshot())),
    };
    let subject = gix::objs::commit::MessageRef::from_bytes(message.as_bstr())
        .summary()
        .to_str_lossy()
        .into_owned();

    // `commit_tree_extended()` is handed the picked author, so only its
    // `git_committer_info(IDENT_STRICT)` can die (commit.c:1713-1714) — after
    // `do_recursive_merge()` wrote the index and the work tree and
    // sequencer.c:2506-2511 wrote `CHERRY_PICK_HEAD`, all of which stay behind with
    // `MERGE_MSG` and `AUTO_MERGE`.
    if let Some(refusal) = crate::commit_tree_refusal(true) {
        state.index = match checked_out.take() {
            Some(index) => index,
            None => update_clean_worktree(&repo, &state.index, tree_id, unpack.as_ref(), &[], attr_root, &should_interrupt)?,
        };
        return Ok(PickOutcome::Stopped(refusal.die()));
    }
    // `do_recursive_merge()` has written the merged index and work tree before
    // `do_commit()` runs, so they are in place ahead of the commit object, the
    // `HEAD` update and the `post-commit` hook, which reads that index.
    state.index = match checked_out.take() {
        Some(index) => index,
        None => update_clean_worktree(&repo, &state.index, tree_id, unpack.as_ref(), &[], attr_root, &should_interrupt)?,
    };
    // `commit_tree_extended(msg, ..., opts->gpg_sign, extra)` (sequencer.c:1685).
    // A signature gpg refused is `res = error(_("failed to write commit object"))`
    // (sequencer.c:1687-1690), which `do_pick_commit()` folds to `res = !!res`
    // (sequencer.c:2570): status 1 with the merge, `MERGE_MSG` and
    // `CHERRY_PICK_HEAD` left behind, not `commit`'s `die()`.
    let written = super::commit::write_commit_object(
        &repo,
        &committer.to_owned()?,
        &author.to_owned()?,
        message.as_bstr(),
        tree_id,
        // `try_to_commit()` gives a commit parents only from a `current_head`
        // (sequencer.c:1574-1577), so the first pick onto an unborn branch is a root.
        if state.unborn { Vec::new() } else { vec![head_id] },
        super::commit::sequencer_signer(&repo, opts.gpg_sign).as_ref(),
    );
    let new_id = match written {
        Err(e) if e.downcast_ref::<crate::fatal::Fatal>().is_some_and(|f| f.0 == "failed to write commit object") => {
            eprintln!("error: failed to write commit object");
            return Ok(PickOutcome::Stopped(ExitCode::FAILURE));
        }
        other => other?,
    };
    let reflog = gix::reference::log::message("cherry-pick", message.as_bstr(), 1);
    // `try_to_commit()`: a failed `update_head_with_reflog()` is
    // `res = error("%s", err.buf)` (sequencer.c:1693-1696), which `do_pick_commit()`
    // folds to `res = !!res` (sequencer.c:2570) — `PICK_RESULT_CONFLICTS`, status 1
    // with no `cherry-pick failed` die. The merged index, `MERGE_MSG` (which
    // `do_commit()` only unlinks on success) and the `CHERRY_PICK_HEAD` that
    // sequencer.c:2474-2479 wrote before the commit all stay behind. Reported here
    // rather than returned, so a held branch lock is the command's own stop and not
    // lock contention for the dispatcher to re-run against that now-merged index.
    if let Some(message) = held_ref_lock(advance_head(&repo, (!state.unborn).then_some(head_id), new_id, reflog))? {
        eprintln!("error: {message}");
        return Ok(PickOutcome::Stopped(ExitCode::FAILURE));
    }
    // `run_commit_hook(0, r->index_file, NULL, "post-commit", NULL)`
    // (sequencer.c:1697), the last thing `try_to_commit()` does. Its exit status
    // is dropped: git ignores a failing `post-commit`.
    // `GIT_INDEX_FILE` as setup spells it and `GIT_EDITOR=:` (commit.c:1994-2016).
    let index_file = crate::setup::index_file_spelled(&repo);
    let _ = crate::hooks::run_commit_hook(&repo, false, &index_file, "post-commit", &[]);
    // The commit consumes `MERGE_MSG` — `do_commit()` passes it as the message
    // file and `remove_branch_state()` unlinks it — so a landed pick leaves
    // neither it nor `CHERRY_PICK_HEAD` behind, whichever arm wrote them.
    // The sequencer directory is untouched: it belongs to the whole sequence
    // rather than to one pick.
    {
        let git_dir = repo.git_dir();
        let _ = crate::refstore::state_ref_delete(&repo, "CHERRY_PICK_HEAD", "");
        let _ = std::fs::remove_file(git_dir.join("MERGE_MSG"));
    }

    // --- summary, matching git's `print_commit_summary` ----------------
    let branch_label = match repo.head_name()? {
        Some(name) => name.shorten().to_string(),
        None => "detached HEAD".to_string(),
    };
    println!("[{branch_label} {}] {subject}", new_id.attach(&repo).shorten_or_id());
    if author_ident != committer_ident {
        println!(" Author: {author_ident}");
    }
    {
        use gix::date::time::format;
        println!(" Date: {}", author_time.format_or_unix(format::DEFAULT));
    }
    // ` Committer:` and the implicit-identity advice (sequencer.c:1453-1460).
    print!("{}", crate::summary_committer_block(&repo, &committer_ident));
    print_diffstat(&repo, head_tree, tree_id)?;

    state.head_id = new_id;
    state.unborn = false;
    Ok(PickOutcome::Done)
}

/// git's `try_merge_command` (`merge.c`): run the named merge strategy as a
/// child and return its exit status, which becomes the pick's.
///
/// The argument vector is built exactly as git builds it —
/// `merge-<strategy> [--<xopt>...] <merge base> -- <HEAD> <commit being replayed>`
/// — and every operand is a full object id, with the empty tree standing in for
/// the absent base of a root commit (`merge_argument`). `cmd.git_cmd = 1` means
/// the child is looked up as a git subcommand rather than on `PATH`, so this
/// re-executes *this* binary, the same way the ported `submodule` verbs do; the
/// strategies git ships as scripts (`merge-resolve`, `merge-octopus`) are ported
/// subcommands here.
///
/// `MERGE_MSG` is written first because the `else` arm of `do_pick_commit` does
/// exactly that, before the child runs: a strategy that stops mid-way leaves the
/// message behind for the eventual `--continue`.
pub(super) fn run_merge_strategy(
    repo: &gix::Repository,
    strategy: &str,
    xopts: &[&str],
    base_id: Option<ObjectId>,
    head_id: ObjectId,
    pick_id: ObjectId,
    message: &BString,
) -> Result<u8> {
    std::fs::write(repo.git_dir().join("MERGE_MSG"), &message[..])?;

    let base = base_id.unwrap_or_else(|| ObjectId::empty_tree(repo.object_hash()));
    let mut cmd = std::process::Command::new(crate::hosted::git_exe()?);
    cmd.arg(format!("merge-{strategy}"));
    for x in xopts {
        cmd.arg(format!("--{x}"));
    }
    cmd.arg(base.to_string())
        .arg("--")
        .arg(head_id.to_string())
        .arg(pick_id.to_string());

    let status = cmd.status()?;
    // `run_command` reports a signalled child as `128 + signal`; a plain exit
    // status passes through.
    Ok(match status.code() {
        Some(code) => code.clamp(0, 255) as u8,
        None => 128,
    })
}

/// The bare `fatal: cherry-pick failed` tail, for call sites that already
/// printed their own `error:` line(s).
fn sequencer_failed_tail() -> ExitCode {
    eprintln!("fatal: cherry-pick failed");
    ExitCode::from(128)
}

/// Stage 2 of git's pipeline: a sequencer verb was given.
fn handle_verb(verb: Verb, opts: &Opts<'_>) -> Result<ExitCode> {
    // git's `verify_opt_compatible`, in its declaration order.
    //
    // Its `"--strategy", opts->strategy ? 1 : 0` entry is dead and deliberately
    // not reproduced. `run_sequencer` parses `--strategy` into a *local*
    // `strategy` pointer (`builtin/revert.c:116,133`) and only copies it into
    // `opts->strategy` at the tail, after the check
    // (`builtin/revert.c:260-262`), so `opts->strategy` is still NULL when
    // `verify_opt_compatible` reads it at `builtin/revert.c:211`. Stock 2.55.0
    // therefore exits 0 for `git cherry-pick --strategy=ort --quit`; putting
    // `--strategy` in this list made that a `fatal:` 128. `revert`'s copy of
    // the list omits it for the same reason.
    for (name, given) in [
        ("--no-commit", opts.no_commit),
        ("--signoff", opts.signoff),
        ("--mainline", opts.mainline.is_some()),
        ("--strategy-option", !opts.xopts.is_empty()),
        ("-x", opts.record_origin),
        ("--ff", opts.allow_ff),
        ("--rerere-autoupdate", opts.rerere_auto == Some(true)),
        ("--no-rerere-autoupdate", opts.rerere_auto == Some(false)),
        ("--keep-redundant-commits", opts.keep_redundant_commits()),
        ("--empty", opts.empty_given),
    ] {
        if given {
            return Ok(fatal(&format!(
                "cherry-pick: {name} cannot be used with {}",
                verb.name()
            )));
        }
    }

    // `run_sequencer`: a verb sets `opts->revs = NULL` and skips `setup_revisions`
    // entirely, so any operand left on the command line trips the `argc > 1` usage
    // check — before the verb is carried out, which is why `--skip <rev>` prints
    // usage rather than "no cherry-pick in progress".
    if !opts.specs.is_empty() {
        return Ok(usage());
    }

    let mut repo = crate::setup::discover()?;
    // `--continue` commits through a `git commit` child, whose strict identity
    // lookups are judged before the defaults it writes with are injected.
    crate::settle_commit_identity(&mut repo);
    let repo = repo;
    let git_dir = repo.git_dir().to_owned();

    match verb {
        // `cmd == 'q'`: `sequencer_remove_state()` followed by
        // `remove_branch_state()`. It forgets the operation without touching the
        // index or the worktree, and succeeds even with nothing in progress.
        Verb::Quit => {
            crate::sequencer::remove_state(&git_dir);
            // `remove_branch_state(the_repository, 0)` (branch.c:874-879):
            // the sequencer's state refs, `SQUASH_MSG`, the merge state files,
            // `AUTO_MERGE`, and `MERGE_AUTOSTASH` filed as a stash entry.
            super::reset::remove_branch_state(&repo, false)?;
            Ok(ExitCode::SUCCESS)
        }
        Verb::Continue => sequencer_continue(&repo, opts.edit_given),
        Verb::Abort => sequencer_rollback(&repo),
        Verb::Skip => sequencer_skip(&repo, opts.edit_given),
    }
}

/// `reset_merge()` (sequencer.c): `git reset --merge [<commit>]`.
///
/// The two-tree reset discards the staged pick and restores the paths it touched
/// while keeping unrelated local changes, and drops `CHERRY_PICK_HEAD` /
/// `REVERT_HEAD` / `MERGE_MSG` / `AUTO_MERGE` on the way through
/// `remove_branch_state()`. git runs it without `--quiet`; a merge reset prints
/// nothing either way, and the flag is what keeps the ported reset silent too.
fn reset_merge(to: Option<ObjectId>) -> Result<ExitCode> {
    let mut args = vec!["--merge".to_string(), "--quiet".to_string()];
    if let Some(oid) = to {
        args.push(oid.to_string());
    }
    crate::hooks::as_exiting_child(|| super::reset(&args))
}

/// `sequencer_continue()`: finish the pick that stopped, then replay whatever
/// the todo list still holds.
///
/// With no todo file this is `continue_single_pick()` alone — the single-pick
/// fast path, which is also the "nothing in progress" refusal. With one, the
/// stopped instruction is committed first, the index is required to match the
/// new `HEAD`, and `pick_commits()` resumes at the *next* instruction (git's
/// `todo_list.current++`).
fn sequencer_continue(repo: &gix::Repository, edit: Option<bool>) -> Result<ExitCode> {
    let git_dir = repo.git_dir().to_owned();
    // `read_populate_opts()` runs first (sequencer.c:5593): an `edit` the
    // sequence recorded overrides the command line's.
    let edit = crate::sequencer::read_opts(&git_dir).edit.or(edit);
    if !crate::sequencer::todo_path(&git_dir).exists() {
        return Ok(match continue_single_pick(repo, edit, "cherry-pick")? {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => code,
        });
    }

    let todo = crate::sequencer::read_todo(repo, &git_dir)?;
    if let Some(msg) = crate::sequencer::todo_refusal(&todo, crate::sequencer::Action::Pick) {
        eprintln!("error: {msg}");
        return Ok(sequencer_failed_tail());
    }
    if crate::refstore::state_ref_exists(repo, "CHERRY_PICK_HEAD") || crate::refstore::state_ref_exists(repo, "REVERT_HEAD") {
        if let Err(code) = continue_single_pick(repo, edit, "cherry-pick")? {
            return Ok(code);
        }
    }

    // `index_differs_from(r, "HEAD", NULL, 0)` → `error_dirty_index()`. Resuming
    // on top of staged-but-uncommitted work would fold it into the next pick.
    let index = repo.open_index()?;
    // `error_dirty_index()` starts with `repo_read_index_unmerged()`, which turns an index that
    // still holds conflict stages into `error_resolve_conflict()`'s report instead.
    if unmerged_entries(&index).is_some() {
        eprintln!("error: Cherry-picking is not possible because you have unmerged files.");
        crate::advice::Advice::ResolveConflict.advise_plain(
            "Fix them up in the work tree, and then use 'git add/rm <file>'\n\
             as appropriate to mark resolution and make a commit.",
        );
        return Ok(sequencer_failed_tail());
    }
    let head_tree = crate::sequencer::head_tree_or_die(repo)?;
    if tree_from_index(repo, &index)? != head_tree {
        eprintln!("error: your local changes would be overwritten by cherry-pick.");
        crate::advice::Advice::CommitBeforeMerge
            .advise_plain("commit your changes or stash them to proceed.");
        return Ok(sequencer_failed_tail());
    }

    resume_todo(repo, &git_dir, &todo, 1, edit)
}

/// `pick_commits()` over a todo list read back from disk, with the options the
/// sequence recorded in `sequencer/opts`.
fn resume_todo(
    repo: &gix::Repository,
    git_dir: &std::path::Path,
    todo: &[crate::sequencer::TodoItem],
    start: usize,
    edit: Option<bool>,
) -> Result<ExitCode> {
    // `read_populate_opts()`: the command line that started the sequence, minus
    // everything `save_opts()` does not persist. `edit` is the caller's: the
    // `--continue` command line's `-e`/`--no-edit` survives where `sequencer/opts`
    // recorded none, since `populate_opts_cb()` only overwrites what the file holds.
    let loaded = crate::sequencer::read_opts(git_dir);
    let xopts: Vec<&str> = loaded.xopts.iter().map(String::as_str).collect();
    let opts = Opts {
        no_commit: loaded.no_commit,
        edit: edit == Some(true),
        edit_given: edit,
        signoff: loaded.signoff,
        record_origin: loaded.record_origin,
        allow_ff: loaded.allow_ff,
        allow_empty: loaded.allow_empty,
        allow_empty_message: loaded.allow_empty_message,
        mainline: (loaded.mainline != 0).then_some(loaded.mainline),
        empty: if loaded.drop_redundant_commits {
            Some(Empty::Drop)
        } else if loaded.keep_redundant_commits {
            Some(Empty::Keep)
        } else {
            None
        },
        cleanup: loaded.default_msg_cleanup.as_deref(),
        strategy: loaded.strategy.as_deref(),
        xopts,
        gpg_sign: loaded.gpg_sign.as_deref(),
        gpg_sign_given: true,
        specs: Vec::new(),
        verb: None,
        // Reconstructed from `sequencer/opts`, which records the *effect* of the
        // original command line rather than its spelling. Only
        // `verify_opt_compatible` reads these three, and that ran when the
        // sequence started — a resumed pick never re-checks them.
        keep_redundant_flag: loaded.keep_redundant_commits,
        empty_given: false,
        rerere_auto: loaded.allow_rerere_auto,
    };
    let cleanup = match opts.cleanup {
        Some(raw) => match parse_cleanup(raw) {
            Ok(mode) => Some(mode),
            Err(code) => return Ok(code),
        },
        None => None,
    };

    let committer = repo
        .committer()
        .ok_or_else(|| anyhow::anyhow!("committer identity is not configured"))??;
    let committer_ident = format!("{} <{}>", committer.name, committer.email);
    let env = PickEnv {
        repo,
        opts: &opts,
        cleanup,
        committer,
        committer_ident: &committer_ident,
        should_interrupt: AtomicBool::new(false),
    };
    // `do_pick_commit()` looks `HEAD` up afresh for every pick, so a sequence whose
    // first pick was skipped on an unborn branch is still building a root commit.
    let head = repo.head()?;
    let unborn = head.is_unborn();
    let head_id = match head.id() {
        Some(id) => id.detach(),
        None if unborn => ObjectId::empty_tree(repo.object_hash()),
        None => anyhow::bail!("HEAD does not point to a commit"),
    };
    drop(head);
    let mut state = PickState {
        index: repo.index_or_load_from_head()?.into_owned(),
        head_id,
        unborn,
    };
    run_todo(&env, &mut state, todo, start, true)
}

/// `sequencer_rollback()`: rewind to the pre-sequence `HEAD` and drop the state.
///
/// Without `sequencer/head` there is no sequence, so this is
/// `rollback_single_pick()` — reset the one stopped pick away. With one, the
/// rewind only happens when [`crate::sequencer::rollback_is_safe`] agrees that
/// `HEAD` is still where the sequence left it; otherwise git warns and leaves
/// the history alone rather than discarding a hand-made commit.
fn sequencer_rollback(repo: &gix::Repository) -> Result<ExitCode> {
    let git_dir = repo.git_dir().to_owned();
    let head_file = crate::sequencer::head_path(&git_dir);
    let Ok(text) = std::fs::read_to_string(&head_file) else {
        return rollback_single_pick(repo);
    };
    let Some(oid) = text
        .lines()
        .next()
        .and_then(|line| ObjectId::from_hex(line.trim().as_bytes()).ok())
    else {
        eprintln!(
            "error: stored pre-cherry-pick HEAD file '{}' is corrupt",
            head_file.display()
        );
        return Ok(sequencer_failed_tail());
    };

    if crate::sequencer::rollback_is_safe(repo)? {
        // `if (reset_merge(&oid)) goto fail;` (sequencer.c:3618): the sequence stays.
        if reset_merge(Some(oid))? != ExitCode::SUCCESS {
            return Ok(sequencer_failed_tail());
        }
    } else {
        // `warning()`, not an error: git declines the rewind and still succeeds.
        eprintln!("warning: You seem to have moved HEAD. Not rewinding, check your HEAD!");
    }
    crate::sequencer::remove_state(&git_dir);
    Ok(ExitCode::SUCCESS)
}

/// `rollback_single_pick()`: undo one stopped pick, or report that none is.
fn rollback_single_pick(repo: &gix::Repository) -> Result<ExitCode> {
    if !crate::refstore::state_ref_exists(repo, "CHERRY_PICK_HEAD")
        && !crate::refstore::state_ref_exists(repo, "REVERT_HEAD")
    {
        return Ok(sequencer_failed("no cherry-pick or revert in progress"));
    }
    match crate::sequencer::read_head_unresolved(repo)? {
        Some(head) => reset_merge(Some(head)),
        // `if (is_null_oid(&head_oid))` (sequencer.c:3564-3565).
        None => Ok(sequencer_failed("cannot abort from a branch yet to be born")),
    }
}

/// `sequencer_skip()`: drop the stopped pick, then continue the sequence if one
/// is live.
///
/// The `rollback_is_safe()` check only runs when `CHERRY_PICK_HEAD` is already
/// gone, because that is the state a hand-made `git commit` leaves — and in that
/// state there is nothing left to skip, so git points at `--continue` instead.
fn sequencer_skip(repo: &gix::Repository, edit: Option<bool>) -> Result<ExitCode> {
    let git_dir = repo.git_dir().to_owned();
    if !crate::refstore::state_ref_exists(repo, "CHERRY_PICK_HEAD") {
        if crate::sequencer::get_last_command(&git_dir) != Some(crate::sequencer::Action::Pick) {
            return Ok(sequencer_failed("no cherry-pick in progress"));
        }
        if !crate::sequencer::rollback_is_safe(repo)? {
            eprintln!("error: there is nothing to skip");
            crate::advice::Advice::ResolveConflict.advise_plain(
                "have you committed already?\ntry \"git cherry-pick --continue\"",
            );
            return Ok(sequencer_failed_tail());
        }
    }
    // `skip_single_pick()` is `reset_merge(HEAD)`, and a null `HEAD` (an unborn
    // branch) is a bare `reset --merge` (sequencer.c:3542-3576). A failed reset is
    // `error(_("failed to skip the commit"))`.
    let head = crate::sequencer::read_head_unresolved(repo)?;
    if reset_merge(head)? != ExitCode::SUCCESS {
        return Ok(sequencer_failed("failed to skip the commit"));
    }
    if !crate::sequencer::dir(&git_dir).is_dir() {
        return Ok(ExitCode::SUCCESS);
    }
    // `sequencer_continue(r, opts)` with the `--skip` command line's options.
    sequencer_continue(repo, edit)
}

/// Write a tree object from the stage-0 entries of the current index.
fn tree_from_index(repo: &gix::Repository, index: &gix::index::File) -> Result<ObjectId> {
    let hash = repo.object_hash();
    let mut editor = gix::objs::tree::Editor::new(gix::objs::Tree::empty(), &repo.objects, hash);
    let backing = index.path_backing();
    for entry in index.entries() {
        if entry.stage_raw() != 0 {
            continue;
        }
        let path = entry.path_in(backing);
        let mode = entry
            .mode
            .to_tree_entry_mode()
            .ok_or_else(|| anyhow::anyhow!("index entry `{path}` has an unrepresentable mode"))?;
        editor.upsert(path.split(|&b| b == b'/').map(|c| c.as_bstr()), mode.kind(), entry.id)?;
    }
    Ok(editor.write(|tree| repo.write_object(tree).map(|id| id.detach()))?)
}

/// What the `git commit -F MERGE_MSG` child of a pick or revert that came out empty does ahead of
/// its identity lookups. `git_commit_config()` refuses a value none of the parent's own callbacks
/// reads, `diff.relative` or `status.short` (builtin/commit.c:1808). `get_cleanup_mode()` refuses a `commit.cleanup` it does not know, which is
/// read only when `run_git_commit()` passed no `--cleanup=verbatim` (`clean`; sequencer.c:1171-1174,
/// :685-701). `prepare_index()` then brings a stale cache tree up to date and writes
/// the index (builtin/commit.c:482-491): a `merge-<strategy>` child leaves none. `Some` is the
/// death's exit status.
pub(super) fn empty_commit_child_start(repo: &gix::Repository, clean: bool) -> Result<Option<ExitCode>> {
    if let Some(code) = super::replay_commit::commit_child_config(repo) {
        return Ok(Some(code));
    }
    if let Some(mode) = repo.config_snapshot().string("commit.cleanup").filter(|_| clean) {
        if !matches!(&mode[..], b"default" | b"verbatim" | b"whitespace" | b"strip" | b"scissors") {
            return Ok(Some(fatal(&format!("Invalid cleanup mode {mode}"))));
        }
    }
    let mut index = crate::index_open::or_empty(repo)?;
    if super::write_tree::write_cache_tree_only(repo, &mut index) {
        crate::index_racy::write(repo, &mut index)?;
    }
    Ok(None)
}

/// The identity lookups of a `git commit` child that concludes a pick from
/// `MERGE_MSG` — `continue_single_pick()`'s `--no-edit --cleanup=strip`
/// (sequencer.c:5362-5378), or `run_git_commit()`'s `-F MERGE_MSG` for a pick that
/// went empty — at the points that child makes them, all ahead of its
/// nothing-to-commit refusal: `determine_author_info()` opens `prepare_to_commit()`
/// (builtin/commit.c:777-778) and asks for the default author unless
/// `CHERRY_PICK_HEAD` names one (builtin/commit.c:1365-1368) — a stopped revert has
/// none — then the template, `MERGE_MSG` with its whitespace cleaned when the
/// cleanup is not `verbatim` (`clean_message_contents`, builtin/commit.c:924-925),
/// goes into `COMMIT_EDITMSG` (:911, :931) ahead of
/// `git_committer_info(IDENT_STRICT)` (:941). The verdicts are the ones
/// [`crate::settle_commit_identity`] took for the command. `Some` is the death's
/// exit status; `None` leaves `COMMIT_EDITMSG` holding the template a commit that
/// goes on keeps.
pub(super) fn continue_commit_identity(
    repo: &gix::Repository,
    git_dir: &std::path::Path,
    clean: bool,
) -> Option<ExitCode> {
    let (author, committer) = crate::commit_ident_verdicts();
    let whence = super::commit::determine_whence(repo);
    let author_given = matches!(
        whence,
        super::commit::Whence::CherryPick | super::commit::Whence::RebasePick
    );
    if let (false, Some(refusal)) = (author_given, author) {
        return Some(refusal.die());
    }
    let template = std::fs::read(git_dir.join("MERGE_MSG")).unwrap_or_default();
    let template = match clean {
        true => super::stripspace::strip_space(&template, None),
        false => template,
    };
    let _ = std::fs::write(git_dir.join("COMMIT_EDITMSG"), template);
    committer.map(|refusal| refusal.die())
}

/// `continue_single_pick()` (sequencer.c:5232-5256): finish the pick or revert
/// that stopped, for `cherry-pick --continue` and `revert --continue` alike.
///
/// ```c
/// if (!refs_ref_exists(get_main_ref_store(r), "CHERRY_PICK_HEAD") &&
///     !refs_ref_exists(get_main_ref_store(r), "REVERT_HEAD"))
///         return error(_("no cherry-pick or revert in progress"));
///
/// cmd.git_cmd = 1;
/// strvec_push(&cmd.args, "commit");
/// if (!opts->edit || (opts->edit < 0 && !isatty(0)))
///         strvec_pushl(&cmd.args, "--no-edit", "--cleanup=strip", NULL);
///
/// return run_command(&cmd);
/// ```
///
/// The child is a plain `git commit`, run here in process: it takes the author
/// from `CHERRY_PICK_HEAD` only (a stopped revert commits as the current user),
/// the message from `MERGE_MSG`, and with `-e` opens the editor on its full
/// template. `edit` is `opts->edit` after `read_populate_opts()`: `None` when
/// neither the command line nor `sequencer/opts` said.
///
/// `Err(code)` is a status already reported: the `<me> failed` death for nothing
/// in progress (the `-1` `cmd_cherry_pick()`/`cmd_revert()` die on), otherwise the
/// child's own exit status, returned as it stands.
pub(super) fn continue_single_pick(
    repo: &gix::Repository,
    edit: Option<bool>,
    me: &str,
) -> Result<std::result::Result<(), ExitCode>> {
    if !crate::refstore::state_ref_exists(repo, "CHERRY_PICK_HEAD")
        && !crate::refstore::state_ref_exists(repo, "REVERT_HEAD")
    {
        eprintln!("error: no cherry-pick or revert in progress");
        eprintln!("fatal: {me} failed");
        return Ok(Err(ExitCode::from(crate::fatal::EXIT_FATAL)));
    }
    let edit = edit.unwrap_or_else(|| {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    });
    let args: Vec<String> = if edit {
        Vec::new()
    } else {
        vec!["--no-edit".to_string(), "--cleanup=strip".to_string()]
    };
    super::replay_commit::enter_toplevel(repo);
    // A child that cannot lock `HEAD` dies with `die("%s", err.buf)`
    // (builtin/commit.c:1945-1948), and `run_command()` hands back its 128.
    let code = super::replay_commit::commit_child(&args)?;
    Ok(if code == ExitCode::SUCCESS { Ok(()) } else { Err(code) })
}

/// git's stopped-on-empty state: record `CHERRY_PICK_HEAD` and `MERGE_MSG`,
/// print the in-progress status block on stdout and the advice on stderr,
/// exit 1.
///
/// The worktree is necessarily clean here — the merged tree equalled `HEAD`'s —
/// so the status block's body is fixed rather than derived from a diff.
/// `AUTO_MERGE` is not written here: `merge_switch_to_result()` already recorded
/// it for every merge-ort result, and a pick that reached this point through a
/// `merge-<strategy>` child never went through merge-ort at all — which is why
/// stock's `.git` holds none after `--strategy=resolve`.
fn stop_empty(
    repo: &gix::Repository,
    pick_id: ObjectId,
    head_id: ObjectId,
    message: &BString,
    clean: bool,
) -> Result<ExitCode> {
    let git_dir = repo.git_dir();
    std::fs::write(git_dir.join("MERGE_MSG"), &message[..])?;
    if empty_commit_child_start(repo, clean)?.is_some() {
        return Ok(ExitCode::from(1));
    }
    // The refusal below is the `git commit` child's, which looks the identity up
    // first. Its death is a 128 that `do_pick_commit()` folds to `res = !!res`
    // (sequencer.c:2566-2571), so the command exits 1.
    if continue_commit_identity(repo, git_dir, clean).is_some() {
        return Ok(ExitCode::from(1));
    }

    // ```c
    // s->hints = advice_enabled(ADVICE_STATUS_HINTS);
    // s->display_comment_prefix = old_display_comment_prefix;
    // run_status(stdout, index_file, prefix, 0, s);
    // ```
    //
    // (builtin/commit.c:1083-1085.) The block is the whole `git status` report,
    // written by the same `wt_status_print()` — header, upstream relation,
    // in-progress state, *and the changed/untracked sections*. Hand-rolling the
    // header and pinning the tail to `nothing to commit, working tree clean`
    // assumed the worktree was clean because the merged tree equalled `HEAD`'s,
    // but that says nothing about untracked files or unstaged edits to files the
    // pick never touched: both were simply not reported. `CHERRY_PICK_HEAD` is
    // already on disk above, so the state block resolves the same way git's
    // `wt_status_get_state()` resolves it — the single-pick wording here, the
    // sequencer wording once `.git/sequencer` exists.
    //
    // The report and the advice both come from the `git commit` child that
    // `run_git_commit()` spawns (sequencer.c:1128-1180), so its stdout is its
    // own stdio buffer, flushed at its exit — after the advice on stderr.
    let _ = (head_id, pick_id);
    let _child = crate::cstdio::run_command();
    super::replay_commit::enter_toplevel(repo);
    super::commit::refuse_nothing_to_commit(None, false, super::commit::Whence::CherryPick)
}

/// git's `strbuf_stripspace` plus the per-mode extras: trailing whitespace goes,
/// runs of blank lines collapse to one, and leading/trailing blank lines are
/// dropped. `strip` additionally removes comment lines, `scissors` truncates at
/// the scissors marker, and `verbatim` returns the message untouched.
///
/// `default` strips too. `opts->default_msg_cleanup = get_cleanup_mode(cleanup_arg, 1)`
/// (builtin/revert.c:189) passes the literal `1` for `use_editor`, and
/// `get_cleanup_mode()` maps a NULL-or-`"default"` argument under `use_editor` to
/// `COMMIT_MSG_CLEANUP_ALL` (sequencer.c:687-689). Measured: cherry-picking a
/// commit whose body has a `#` line with `--cleanup=default` drops that line,
/// with `--cleanup=whitespace` keeps it.
///
/// `comment` is `comment_line_str`, which `core.commentChar`/`core.commentString`
/// moves off `#`.
fn cleanup_message(message: &BString, mode: Cleanup, comment: &str) -> BString {
    if mode == Cleanup::Verbatim {
        return message.clone();
    }
    let strip_comments = matches!(mode, Cleanup::Strip | Cleanup::Default);
    let comment = comment.as_bytes();

    let mut out: Vec<u8> = Vec::with_capacity(message.len());
    let mut pending_blank = false;
    let mut seen_content = false;
    for line in message.split(|&b| b == b'\n') {
        // `<comment> ------------------------ >8 ------------------------` and
        // everything after it is the scissors cut.
        if mode == Cleanup::Scissors
            && line.starts_with(comment)
            && line.get(comment.len()) == Some(&b' ')
            && line.contains_str(">8")
        {
            break;
        }
        if strip_comments && line.starts_with(comment) {
            continue;
        }
        let trimmed = match line.iter().rposition(|b| !b.is_ascii_whitespace()) {
            Some(last) => &line[..=last],
            None => &[][..],
        };
        if trimmed.is_empty() {
            pending_blank = seen_content;
            continue;
        }
        if pending_blank {
            out.push(b'\n');
            pending_blank = false;
        }
        out.extend_from_slice(trimmed);
        out.push(b'\n');
        seen_content = true;
    }
    BString::from(out)
}

/// Flatten a tree into `path -> (mode, blob id)`, recursively, dropping entries
/// whose mode has no tree representation (which cannot occur for a real tree).
fn flatten(
    repo: &gix::Repository,
    tree: ObjectId,
) -> Result<HashMap<BString, (EntryMode, ObjectId)>> {
    let index = repo.index_from_tree(&tree)?;
    let backing = index.path_backing();
    let mut out = HashMap::with_capacity(index.entries().len());
    for e in index.entries() {
        if let Some(mode) = e.mode.to_tree_entry_mode() {
            out.insert(e.path_in(backing).to_owned(), (mode, e.id));
        }
    }
    Ok(out)
}

/// `repo_read_index_unmerged()`'s answer: the conflicted entries, in index
/// order, or `None` when the index is fully merged.
///
/// The pairs are what `cache_tree_update()` names on stderr when a
/// `--no-commit` pick tries to write such an index out as a tree — one line per
/// entry, so a path conflicted at two stages is named twice.
fn unmerged_entries(index: &gix::index::File) -> Option<Vec<(BString, ObjectId)>> {
    let backing = index.path_backing();
    let found: Vec<(BString, ObjectId)> = index
        .entries()
        .iter()
        .filter(|e| e.stage_raw() != 0)
        .map(|e| (e.path_in(backing).to_owned(), e.id))
        .collect();
    (!found.is_empty()).then_some(found)
}

/// `index_differs_from(r, "HEAD", NULL, 0)`: whether the index holds anything
/// `head_tree` does not, or the other way round.
///
/// git runs it as a `DIFF_INDEX_CACHED` diff, so it is blind to the worktree —
/// an unstaged edit is not what a cherry-pick refuses over, only a staged one.
fn index_differs_from(
    repo: &gix::Repository,
    index: &gix::index::File,
    head_tree: ObjectId,
) -> Result<bool> {
    let backing = index.path_backing();
    let mut staged: HashMap<BString, (EntryMode, ObjectId)> =
        HashMap::with_capacity(index.entries().len());
    for e in index.entries() {
        if let Some(mode) = e.mode.to_tree_entry_mode() {
            staged.insert(e.path_in(backing).to_owned(), (mode, e.id));
        }
    }
    Ok(staged != flatten(repo, head_tree)?)
}

/// `Ok(Some(message))` when `moved` failed because another process holds the ref's
/// lock — the `cannot lock ref 'HEAD': Unable to create …` text `lock_raw_ref()`
/// leaves in `err` — so the caller can report it the way its C path does instead of
/// handing the dispatcher an error it reads as lock contention. Any other failure
/// is passed through.
fn held_ref_lock(moved: Result<()>) -> Result<Option<String>> {
    match moved {
        Ok(()) => Ok(None),
        Err(e) => match crate::fatal::lock_held_fatal(&e) {
            Some(message) => Ok(Some(message)),
            None => Err(e),
        },
    }
}

/// Point `HEAD` (writing through to its branch when attached) at `new`, with
/// `reflog` as the reflog message, requiring `old` to still be the current tip.
fn advance_head(
    repo: &gix::Repository,
    // `None` for an unborn branch: the transaction's old value is `null_oid()`
    // (sequencer.c:666-668, :1285-1287), so `HEAD` must not exist yet.
    old: Option<ObjectId>,
    new: ObjectId,
    reflog: BString,
) -> Result<()> {
    let name: FullName = "HEAD"
        .try_into()
        .map_err(|e| anyhow::anyhow!("invalid ref name HEAD: {e}"))?;
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: reflog,
            },
            expected: match old {
                Some(old) => PreviousValue::MustExistAndMatch(Target::Object(old)),
                None => PreviousValue::MustNotExist,
            },
            new: Target::Object(new),
        },
        name,
        deref: true,
    })?;
    Ok(())
}

/// The short-stat and `--summary` half of `print_commit_summary()`
/// (sequencer.c:1413-1495) — the *same* function `git commit` prints its own
/// summary with, which is why this is the same delegation
/// [`super::commit`] makes:
///
/// ```c
/// rev.diff = 1;
/// rev.diffopt.output_format = DIFF_FORMAT_SHORTSTAT | DIFF_FORMAT_SUMMARY;
/// rev.show_root_diff = 1;
/// rev.diffopt.detect_rename = DIFF_DETECT_RENAME;
/// ...
/// log_tree_commit(&rev, commit);
/// ```
///
/// So the block is produced by the ordinary revision/diff machinery against the
/// commit's first parent, with rename detection **on**. The hand-rolled walk
/// this replaces got two things wrong, both of them silently:
///
///   * with rename detection off it charged `git mv old new` as
///     ` 2 files changed, 40 insertions(+), 40 deletions(-)` plus a create/delete
///     pair, where stock prints ` 1 file changed, 0 insertions(+), 0 deletions(-)`
///     and ` rename {orig => moved}/alpha.txt (100%)`;
///   * its line counts came from `gix`'s tree-diff statistics, which run both
///     blobs through the `Mode::ToGit` conversion pipeline before diffing them, so
///     a picked commit that only rewrites CRLF as LF scored
///     ` 1 file changed, 0 insertions(+), 0 deletions(-)` against stock's
///     ` 3 insertions(+), 3 deletions(-)`.
///
/// `-r` is `log_tree_diff()`'s recursion; the operands are the two trees rather
/// than the two commits so that `diff-tree` prints no commit-id header of its own.
fn print_diffstat(repo: &gix::Repository, old_tree: ObjectId, new_tree: ObjectId) -> Result<()> {
    // `builtin_diffstat()` asks `diff_filespec_is_binary()` of each side of each pair, and
    // `diff_populate_filespec()` of a blob goes through `reuse_worktree_file()`, which asks the
    // index whether the path is in the sparse checkout (diff.c:3698-3707, :4409-4417); a gitlink
    // is filled without it (`diff_populate_gitlink()`).
    {
        let flat = |tree: ObjectId| -> Result<HashMap<BString, (ObjectId, Mode)>> {
            let state = repo.index_from_tree(&tree)?;
            let backing = state.path_backing();
            Ok(state.entries().iter().map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode))).collect())
        };
        let (old, new) = (flat(old_tree)?, flat(new_tree)?);
        let blob_pair = old.keys().chain(new.keys()).any(|p| {
            let (o, n) = (old.get(p), new.get(p));
            o != n && [o, n].into_iter().flatten().any(|(_, mode)| *mode != Mode::COMMIT)
        });
        if blob_pair {
            crate::unpack_sparse::path_in_sparse_checkout(repo);
        }
    }
    super::diff_tree::commit_summary(&[
        "-r".to_string(),
        "-M".to_string(),
        "--shortstat".to_string(),
        "--summary".to_string(),
        old_tree.to_string(),
        new_tree.to_string(),
    ])?;
    Ok(())
}

/// Move a clean worktree and its index from the state captured in `old` to
/// `new_tree_id`, writing only the files that changed, and return the index that
/// was persisted.
///
/// Verbatim port of `porcelain::merge`'s helper: added/modified files are
/// checked out via `gix-worktree-state`, removed files are deleted, and the new
/// index reuses prior stats for unchanged entries. Each caller stands for an
/// `unpack_trees()` with the porcelain messages installed — merge-ort's `checkout()`
/// (merge-ort.c:4611-4645) or `checkout_fast_forward()` (merge.c:52-113) — so in a
/// sparse checkout its sparse loops settle the result first
/// ([`crate::merge_apply::sparse_checkout_update`]) with the pattern list `sparse` it loaded;
/// `conflicts` are the paths `record_conflicted_index_entries()` turns into stages afterwards, and
/// `attr_root` the root `.gitattributes` a renormalizing merge left attr.c's stack built with.
fn update_clean_worktree(
    repo: &gix::Repository,
    old: &gix::index::File,
    new_tree_id: ObjectId,
    sparse: Option<&crate::unpack_sparse::SparseCheckout>,
    conflicts: &[BString],
    attr_root: Option<Option<ObjectId>>,
    should_interrupt: &AtomicBool,
) -> Result<gix::index::File> {
    let mut new_index = checkout_merge_result(repo, old, new_tree_id, sparse, conflicts, attr_root, should_interrupt)?;
    crate::index_racy::write(repo, &mut new_index)?;
    Ok(new_index)
}

/// [`update_clean_worktree`] without the index write: the `unpack_trees()` alone, whose result
/// `merge_switch_to_result()` records the conflicts in before the sequencer writes it.
fn checkout_merge_result(
    repo: &gix::Repository,
    old: &gix::index::File,
    new_tree_id: ObjectId,
    sparse: Option<&crate::unpack_sparse::SparseCheckout>,
    conflicts: &[BString],
    attr_root: Option<Option<ObjectId>>,
    should_interrupt: &AtomicBool,
) -> Result<gix::index::File> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow::anyhow!("bare repository has no worktree to update"))?
        .to_owned();

    let mut old_map: HashMap<BString, (ObjectId, Mode, Stat)> =
        HashMap::with_capacity(old.entries().len());
    {
        let backing = old.path_backing();
        for e in old.entries() {
            old_map.insert(e.path_in(backing).to_owned(), (e.id, e.mode, e.stat));
        }
    }

    let mut new_index = repo.index_from_tree(&new_tree_id)?;
    let mut subset = repo.index_from_tree(&new_tree_id)?;
    subset.remove_entries(|_, path, entry| match old_map.get(&path.to_owned()) {
        Some((oid, mode, _)) => *oid == entry.id && *mode == entry.mode,
        None => false,
    });
    let mut removals: Vec<BString> = {
        let new_paths: HashSet<BString> = {
            let backing = new_index.path_backing();
            new_index.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
        };
        let backing = old.path_backing();
        old.entries()
            .iter()
            .map(|e| e.path_in(backing).to_owned())
            .filter(|p| !new_paths.contains(p))
            .collect()
    };
    let sparse_result = crate::merge_apply::sparse_checkout_update(
        repo,
        sparse,
        old,
        &new_index,
        new_tree_id,
        conflicts,
        &old_map,
        &mut subset,
        &mut removals,
    )?;
    match &sparse_result {
        // In a sparse checkout every entry's bit is the sparse loops' verdict.
        Some(result) => crate::unpack_sparse::carry_skip_worktree_bits(result, &mut new_index),
        // A path the sparse checkout left out of the work tree stays out of it, and keeps the bit
        // that says so (`unpack_trees()` seeds its result from the source index).
        None => {
            super::reset::carry_skip_worktree(old, &mut new_index);
            super::reset::carry_skip_worktree(old, &mut subset);
        }
    }

    // `unlink_entry()`, whose `schedule_dir_for_removal()` takes the directory whose last file
    // just went with it. `check_updates()` unlinks before it writes (unpack-trees.c:462-470).
    for path in &removals {
        crate::merge_apply::remove_worktree_entry(repo, path.as_ref());
    }

    let opts = crate::merge_apply::check_updates_options(repo, &new_index, attr_root)?;
    let odb = repo.objects.clone().into_arc()?;
    let discard_files = gix::progress::Discard;
    let discard_bytes = gix::progress::Discard;
    crate::worktree::checkout_subset(
        &mut subset,
        workdir.as_path(),
        odb,
        &discard_files,
        &discard_bytes,
        should_interrupt,
        opts,
    )?;

    // Unchanged entries reuse the old stat; the ones the checkout wrote then take the fresh
    // stat (and up-to-date mark) it recorded.
    {
        let backing = new_index.path_backing().to_owned();
        for e in new_index.entries_mut() {
            let path = e.path_in(&backing).to_owned();
            if let Some((oid, mode, stat)) = old_map.get(&path) {
                if *oid == e.id && *mode == e.mode {
                    e.stat = *stat;
                }
            }
        }
    }
    crate::worktree::carry_written_stat(&subset, &mut new_index);

    // `unpack_trees()` ends with `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`

    // (unpack-trees.c:2088-2092), so the index git leaves here carries a cache-tree.

    // `unpack_trees()`'s result: the source index's timestamp and shared half
    // (unpack-trees.c:1941-1957), and no `ce->index` on `merged_entry()`'s fresh entries.
    new_index.inherit_split_index(old);
    new_index.unshare_entries_built_from_trees(old);
    super::write_tree::carry_untracked_cache(old, &mut new_index);
    super::write_tree::rebuild_cache_tree(repo, &mut new_index);
    // `o->internal.result.updated_workdir = 1` (unpack-trees.c:2096), for the
    // `post-index-change` hook. The index is written once, by the caller: `do_recursive_merge()`
    // has the one `write_locked_index()` (sequencer.c:800).
    crate::index_racy::mark_updated_workdir();
    crate::unpack_sparse::check_updates();
    Ok(new_index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> std::result::Result<Opts<'static>, ExitCode> {
        // Leak so the borrowed `Opts` can outlive the call; a test process is
        // short-lived and this keeps the parser's real lifetime signature.
        let owned: &'static [String] = Box::leak(
            args.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_boxed_slice(),
        );
        parse(owned)
    }

    /// `--strategy` is `OPT_STRING` (last wins, `--no-strategy` clears) while
    /// `-X`/`--strategy-option` is `OPT_STRVEC` (accumulates in order,
    /// `--no-strategy-option` clears the whole list). Both spellings of each
    /// feed the same slot, and `-X` takes its value attached or detached.
    #[test]
    fn strategy_slots_follow_their_parse_options_types() {
        let o = parse_args(&["--strategy=ort", "-Xtheirs", "--strategy", "resolve", "-X", "ours"])
            .unwrap_or_else(|_| panic!("well-formed options must parse"));
        assert_eq!(o.strategy, Some("resolve"));
        assert_eq!(o.xopts, vec!["theirs", "ours"]);

        let o = parse_args(&["--strategy=ort", "--no-strategy"])
            .unwrap_or_else(|_| panic!("well-formed options must parse"));
        assert_eq!(o.strategy, None);

        let o = parse_args(&["-Xtheirs", "--strategy-option=ours", "--no-strategy-option"])
            .unwrap_or_else(|_| panic!("well-formed options must parse"));
        assert!(o.xopts.is_empty());

        // An empty `--strategy=` value is kept as-is: git validates no strategy
        // name, so the empty one reaches `try_merge_command` as `merge-`.
        let o = parse_args(&["--strategy="])
            .unwrap_or_else(|_| panic!("well-formed options must parse"));
        assert_eq!(o.strategy, Some(""));
    }

    /// The four verbs share one `OPT_CMDMODE` slot: repeating one is fine, a
    /// second *different* one is rejected during parsing. Observed against stock
    /// git 2.55.0, which exits 129 for the conflict and reaches the "no
    /// cherry-pick in progress" path (128) for the repeat.
    #[test]
    fn cmdmode_verbs_conflict_only_when_they_differ() {
        assert!(parse_args(&["--skip", "--skip"]).is_ok());
        assert!(parse_args(&["--quit", "--quit", "--quit"]).is_ok());
        assert!(parse_args(&["--skip", "--abort"]).is_err());
        assert!(parse_args(&["--cleanup=default", "main", "-x", "--skip", "--abort"]).is_err());
    }

    /// The conflict names the option being parsed first and the one already
    /// stored second, so the two argument orders print different lines. Both
    /// strings are stock git 2.55.0's, verbatim.
    #[test]
    fn cmdmode_conflict_message_matches_git() {
        assert_eq!(
            verb_conflict(Verb::Abort, Verb::Skip),
            "options '--abort' and '--skip' cannot be used together"
        );
        assert_eq!(
            verb_conflict(Verb::Skip, Verb::Abort),
            "options '--skip' and '--abort' cannot be used together"
        );
        assert_eq!(
            verb_conflict(Verb::Continue, Verb::Quit),
            "options '--continue' and '--quit' cannot be used together"
        );
    }
}
