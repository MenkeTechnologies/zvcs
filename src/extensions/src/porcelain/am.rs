//! `git am` — apply a series of patches from a mailbox.
//!
//! Port of `builtin/am.c`. The command decomposes into four stages:
//!
//!   1. **Option parsing** (`cmd_am`'s `parse_options`) — including the
//!      `OPT_CMDMODE` mutual exclusion between the resume verbs, the callbacks
//!      that reject `--patch-format`/`--empty`/`--quoted-cr`/`--show-current-patch`
//!      values, and the `OPT_PASSTHRU_ARGV` options that are recorded verbatim
//!      for `git apply`.
//!   2. **Session dispatch** (`am_in_progress` and the `in_progress` branch) —
//!      whether a `.git/rebase-apply` session exists decides between resuming,
//!      refusing to resume, destroying a stray directory, or starting fresh.
//!   3. **Session setup** (`am_setup`) — patch-format detection, splitting the
//!      mailbox, and writing the `.git/rebase-apply` state files, `ORIG_HEAD`
//!      and `abort-safety`.
//!   4. **Patch application** (`am_run`'s loop, `parse_mail`, `do_commit`) and
//!      the resume verbs (`am_resolve`/`am_skip`/`am_abort`). git implements this
//!      stage by shelling out to `git mailinfo`/`git apply`/`git write-tree`/
//!      `git commit-tree`/`git stripspace`/`git reset`; because
//!      those subcommands are themselves ported, this module drives them by
//!      re-executing the git binary (`hosted::git_exe`) as a child — the same
//!      pattern `for_each_repo`/`quiltimport` use.
//!
//! ## What is served
//!
//!   * **`--3way`, including the fallback.** `fall_back_threeway` is ported: on a
//!     failed apply, `git apply --build-fake-ancestor` rebuilds the pre-image tree
//!     from the patch's own `index` lines in a scratch index
//!     (`.git/rebase-apply/patch-merge-index`), the patch is re-applied to *that*
//!     with `--cached`, and the two trees are merged against `HEAD` through
//!     [`crate::merge_apply`] — printing git's `Using index info to reconstruct a
//!     base tree...` / `Falling back to patching base and 3-way merge...` pair and
//!     recording the result as `AUTO_MERGE`.
//!   * **`--rebasing`, the mode `git rebase --apply` drives.** `parse_mail_rebase`
//!     reads each message's `From <oid>` postmark and rebuilds everything from
//!     that commit — `get_commit_info` takes the authorship and message off the
//!     commit object (so the original author *and* author date survive a rebase
//!     verbatim), `write_commit_patch` regenerates the diff with `git diff-tree`,
//!     and the mail body is never consulted. The session records
//!     `original-commit` and `REBASE_HEAD`, appends `<old> <new>` to `rewritten`
//!     from both `do_commit` and `--skip`, feeds that list to the `post-rewrite`
//!     hook, and leaves its directory standing for the caller to clean up.
//!   * **The `applypatch-msg`, `pre-applypatch` and `post-applypatch` hooks**, with
//!     `-n`/`--no-verify` suppressing the first two. A hook that rewrites
//!     `final-commit` changes the committed message, because the file is re-read
//!     after it runs.
//!   * **`--resolvemsg=<text>`**, which replaces the whole conflict hint block
//!     rather than adding to it — this is how a conflicted `git rebase --apply`
//!     says `git rebase --continue` and never mentions `git am`.
//!   * **The full apply pipeline for a clean patch.** Each split message is run
//!     through `git mailinfo` (authorship + subject + body + diff), the diff is
//!     staged with `git apply --index`, and the commit is written with
//!     `git write-tree` + `git commit-tree` preserving the mail's author (name,
//!     email, and `GIT_AUTHOR_DATE`), then `HEAD` is moved by a ref transaction
//!     carrying the `am: <subject>` reflog line — as bytes, since a Latin-1
//!     `Subject:` cannot cross a subcommand argv. `git am <mbox>` applies and
//!     commits, and `--continue`/`--skip`/`--abort` drive the state machine.
//!
//!   * Every argument-validation path: unknown/duplicated resume verbs and bad
//!     option values produce git's message on stderr and exit 129.
//!   * `--continue`/`-r`/`--resolved`/`--skip`/`--abort`/`--quit`/`--retry`/
//!     `--allow-empty`/`--show-current-patch` outside a session — `fatal: Resolve
//!     operation not in progress, we are not resuming.`, exit 128.
//!   * A stray (non-session) `.git/rebase-apply` directory: removed silently by
//!     `--abort`/`--quit`, otherwise `fatal: Stray ... directory found.`
//!   * A mailbox handed to a live session — `fatal: previous rebase directory
//!     <dir> still exists but mbox given.`, exit 128.
//!   * Patch-format detection (`detect_patch_format`), including its stdin and
//!     directory defaults, its `From `/StGit/hg first-line probes, and `is_mail`.
//!     A file that cannot be opened dies `could not open '<p>' for reading`; a
//!     file that matches nothing prints `Patch format detection failed.`
//!   * Mailbox splitting **to the point of counting messages**. An empty mailbox
//!     — the common `git am </dev/null` case — completes the whole command: the
//!     session directory is written and then destroyed, `ORIG_HEAD` is set, and
//!     the exit code is 0. The split-failure paths (`Only one StGIT patch series
//!     can be applied at once`, an unreadable patch) print git's `error:` line
//!     followed by `fatal: Failed to split patches.` and exit 128.
//!   * `am_run`'s pre-flight: unmerged index entries print `<path>: needs merge`
//!     on stdout, and a index that differs from `HEAD` writes `dirtyindex` into
//!     the session and dies `Dirty index: cannot apply patches (dirty: <paths>)`.
//!   * **Empty-patch messages.** After `git mailinfo`, a message that produced no
//!     patch follows `--empty`: `stop` (default) prints `Patch is empty.` plus the
//!     `advice.mergeConflict` hint block (exit 128), `drop` prints
//!     `Skipping: <subject>` (exit 0), and `keep` prints
//!     `Creating an empty commit: <subject>` and records an empty commit — or, if
//!     the message carries no author, dies on the empty ident
//!     (`empty ident name (for <>) not allowed`, exit 128) exactly as git's
//!     strict `fmt_ident`. A message `mailinfo` cannot parse at all dies
//!     `could not parse patch` (exit 128).
//!   * **Resume verbs.** `--continue`/`--resolved`/`--allow-empty` (`am_resolve`)
//!     commit the user's resolved index and continue; `--skip` (`am_skip`) resets
//!     the index/worktree to `HEAD` and continues; `--abort` (`am_abort`) rewinds
//!     to `ORIG_HEAD` when it is safe to. `--show-current-patch[=(raw|diff)]` and
//!     `--quit` operate inside a live session.
//!   * **Config defaults.** `git_am_config` runs before option parsing, so
//!     `am.threeway` and `am.messageId` seed `--3way`/`--message-id` and the
//!     command line overrides them. Both flow into the `threeway`/`messageid`
//!     state files `am_setup` writes, which stay behind — and are therefore
//!     observable — whenever the run stops (e.g. `Patch is empty.`). A malformed
//!     boolean dies with git's `fatal: bad boolean config value ...` at
//!     config-read time (exit 128), before any state directory is created.
//!     `am.keepcr` is read at split time, as git reads it — inside
//!     `split_mail()` (builtin/am.c:966-971) rather than in `git_am_config` —
//!     because it is what `--keep-cr` / `--no-keep-cr` override.
//!
//! `-i`/`--interactive` is served: `do_interactive()`'s prompt loop reads its
//! answer from **stdin**, not from a terminal, so `y`/`n`/`a`/`e`/`v` and every
//! unrecognised answer behave as they do under stock git even when stdin is a
//! pipe. `a` clears the flag for the rest of the run, `e` re-reads
//! `rebase-apply/final-commit` after `$GIT_EDITOR`, `v` pages
//! `rebase-apply/patch`, and end of input is
//! `fatal: unable to read from stdin; aborting` with the state directory left in
//! place. See [`do_interactive`].
//!
//! `-S[<key-id>]`/`--gpg-sign[=<key-id>]`/`--no-gpg-sign`, over the
//! `commit.gpgSign` default `am_state_init()` reads, sign the commit through
//! `commit-tree -S`; a signing failure is its `error()` followed by `fatal:
//! failed to write commit object`. `--ignore-date` and
//! `--committer-date-is-author-date` are honoured: the first drops the mail's
//! author date, the second dates the committer by it.
//!
//! ## What is not served, and why
//!
//! These reshape the commit or the flow in ways this port cannot reproduce
//! faithfully through the ported subcommands, so each refuses *before* it could
//! write a wrong object or worktree rather than emit a guess:
//!
//!   * **`GIT binary patch` bodies under `--rebasing`.** `write_commit_patch`
//!     regenerates the diff with `git diff-tree`, which does not accept
//!     `--binary` in this binary yet, so a replayed commit that changes a binary
//!     file regenerates as `Binary files … differ` and then fails to apply. That
//!     stops the replay loudly rather than committing a wrong tree.
//!
//! `--signoff` appends the trailer through the same `append_signoff()` port
//! `commit` uses, after either parse arm and before the message is stored, so a
//! `--rebasing --signoff` replay carries it and a later `--continue` sees it
//! already in `final-commit`.
//!
//! `split_mbox` is `git mailsplit`: an input is cut at its `From ` postmarks
//! (`is_from_line()`'s date-shaped test, not the object name), each message keeping the
//! postmark it starts with, and content before the first postmark forming a message of
//! its own — which is how a bare patch file reaches `am`. Two per-line rewrites
//! happen on the way out, both from `split_one()` (builtin/mailsplit.c:87-95):
//! a line ending `\r\n` becomes `\n` unless `--keep-cr`/`am.keepcr` says
//! otherwise — the *default*, which is what lets a CRLF mailbox apply at all —
//! and, under `--patch-format=mboxrd`, one leading `>` is removed from a
//! `>+From ` line, undoing the quoting `--pretty=mboxrd` applied.
//!
//! `--patch-format=hg` reformats mercurial's `# Date <epoch> <seconds west>`
//! into RFC2822 (`hg_patch_to_mail()`, builtin/am.c:891-929) so `mailinfo` can
//! read it; a malformed one aborts the split with git's three diagnostics.
//! `--patch-format=stgit` matches git's prefixes exactly — `Author:` with no
//! space, and the bare words `From`/`Date` whose whole line is echoed.
//!
//! `-u` (the default) and `--no-utf8` are `mi.metainfo_charset = get_commit_output_
//! encoding()` versus `NULL` (builtin/am.c:1220-1223), and [`super::mailinfo`] serves
//! both: a body in ISO-8859-1, ISO-8859-15, windows-1252, KOI8-R, Shift_JIS and the
//! rest is re-coded, and an unknown charset stops the run with git's `error: cannot
//! convert from <a> to <b>`. What the flag does *not* reach is the `Subject:` header
//! when it carries raw 8-bit bytes rather than an RFC 2047 encoded word: `mailinfo`
//! writes those through unchanged (measured against stock), so `Applying: ` and the
//! stored subject keep them.
//!
//! One divergence that is downstream of this module. `commit_tree_extended()` runs
//! `ensure_utf8()` over the whole serialized commit (commit.c:1663-1686, called at
//! :1770) whenever the commit encoding is UTF-8: every invalid byte is rewritten as
//! its two-byte Latin-1 form and `Warning: commit message did not conform to UTF-8.`
//! goes to stderr once. So stock stores `caf\xc3\xa9` for a mail whose raw subject was
//! `caf\xe9`, and warns. This port's `commit-tree` does neither, so the byte survives
//! into the object and there is no warning — it is a `commit-tree` gap, shared with
//! every other verb that writes a commit, not an `am` one.

use anyhow::{bail, Result};
use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use super::{Arg, LongOpt};
// stdout goes through git's stdio buffer, armed on entry to `am`: off a
// terminal `Applying: <subject>` and `Patch failed at …` reach the fd at
// `exit()` or at the next `start_command()`'s `fflush(NULL)`, after whatever
// went to stderr in between (see `crate::cstdio`).
use crate::cstdio::println;

/// `cmd_am()`'s `struct option options[]` (builtin/am.c), in table order, as
/// [`super::resolve_long`] reads it.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "interactive",                 neg: true,  arg: Arg::None },
    LongOpt { name: "no-verify",                   neg: true,  arg: Arg::None },
    LongOpt { name: "binary",                      neg: true,  arg: Arg::None },
    LongOpt { name: "3way",                        neg: true,  arg: Arg::None },
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "signoff",                     neg: true,  arg: Arg::None },
    LongOpt { name: "utf8",                        neg: true,  arg: Arg::None },
    LongOpt { name: "keep",                        neg: true,  arg: Arg::None },
    LongOpt { name: "keep-non-patch",              neg: true,  arg: Arg::None },
    LongOpt { name: "message-id",                  neg: true,  arg: Arg::None },
    LongOpt { name: "keep-cr",                     neg: true,  arg: Arg::None },
    LongOpt { name: "scissors",                    neg: true,  arg: Arg::None },
    LongOpt { name: "quoted-cr",                   neg: false, arg: Arg::Required },
    LongOpt { name: "whitespace",                  neg: true,  arg: Arg::Required },
    LongOpt { name: "ignore-space-change",         neg: true,  arg: Arg::None },
    LongOpt { name: "ignore-whitespace",           neg: true,  arg: Arg::None },
    LongOpt { name: "directory",                   neg: true,  arg: Arg::Required },
    LongOpt { name: "exclude",                     neg: true,  arg: Arg::Required },
    LongOpt { name: "include",                     neg: true,  arg: Arg::Required },
    LongOpt { name: "patch-format",                neg: true,  arg: Arg::Required },
    LongOpt { name: "reject",                      neg: true,  arg: Arg::None },
    LongOpt { name: "resolvemsg",                  neg: true,  arg: Arg::Required },
    LongOpt { name: "continue",                    neg: false, arg: Arg::None },
    LongOpt { name: "resolved",                    neg: false, arg: Arg::None },
    LongOpt { name: "skip",                        neg: false, arg: Arg::None },
    LongOpt { name: "abort",                       neg: false, arg: Arg::None },
    LongOpt { name: "quit",                        neg: false, arg: Arg::None },
    LongOpt { name: "show-current-patch",          neg: false, arg: Arg::Optional },
    LongOpt { name: "retry",                       neg: false, arg: Arg::None },
    LongOpt { name: "allow-empty",                 neg: false, arg: Arg::None },
    LongOpt { name: "committer-date-is-author-date", neg: true,  arg: Arg::None },
    LongOpt { name: "ignore-date",                 neg: true,  arg: Arg::None },
    LongOpt { name: "rerere-autoupdate",           neg: true,  arg: Arg::None },
    LongOpt { name: "gpg-sign",                    neg: true,  arg: Arg::Optional },
    LongOpt { name: "empty",                       neg: false, arg: Arg::Required },
    LongOpt { name: "rebasing",                    neg: true,  arg: Arg::None },
];

/// `usage_with_options()` over `builtin/am.c`'s option table, verbatim.
const USAGE: &str = r"usage: git am [<options>] [(<mbox> | <Maildir>)...]
   or: git am [<options>] (--continue | --skip | --abort)

    -i, --[no-]interactive
                          run interactively
    -n, --no-verify       bypass pre-applypatch and applypatch-msg hooks
    --verify              opposite of --no-verify
    -3, --[no-]3way       allow fall back on 3way merging if needed
    -q, --[no-]quiet      be quiet
    -s, --[no-]signoff    add a Signed-off-by trailer to the commit message
    -u, --[no-]utf8       recode into utf8 (default)
    -k, --[no-]keep       pass -k flag to git-mailinfo
    --[no-]keep-non-patch pass -b flag to git-mailinfo
    -m, --[no-]message-id pass -m flag to git-mailinfo
    --[no-]keep-cr        pass --keep-cr flag to git-mailsplit for mbox format
    -c, --[no-]scissors   strip everything before a scissors line
    --quoted-cr <action>  pass it through git-mailinfo
    --[no-]whitespace <action>
                          pass it through git-apply
    --[no-]ignore-space-change
                          pass it through git-apply
    --[no-]ignore-whitespace
                          pass it through git-apply
    --[no-]directory <root>
                          pass it through git-apply
    --[no-]exclude <path> pass it through git-apply
    --[no-]include <path> pass it through git-apply
    -C <n>                pass it through git-apply
    -p <num>              pass it through git-apply
    --[no-]patch-format <format>
                          format the patch(es) are in
    --[no-]reject         pass it through git-apply
    --[no-]resolvemsg ... override error message when patch failure occurs
    --continue            continue applying patches after resolving a conflict
    -r, --resolved        synonyms for --continue
    --skip                skip the current patch
    --abort               restore the original branch and abort the patching operation
    --quit                abort the patching operation but keep HEAD where it is
    --show-current-patch[=(diff|raw)]
                          show the patch being applied
    --retry               try to apply current patch again
    --allow-empty         record the empty patch as an empty commit
    --[no-]committer-date-is-author-date
                          lie about committer date
    --[no-]ignore-date    use current timestamp for author date
    --[no-]rerere-autoupdate
                          update the index with reused conflict resolution if possible
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG-sign commits
    --empty (stop|drop|keep)
                          how to handle empty patches

";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]binary`, `--[no-]rebasing`.
/// Captured byte-for-byte from stock git 2.55.0's `git am --help-all`.
const USAGE_ALL: &str = r#"usage: git am [<options>] [(<mbox> | <Maildir>)...]
   or: git am [<options>] (--continue | --skip | --abort)

    -i, --[no-]interactive
                          run interactively
    -n, --no-verify       bypass pre-applypatch and applypatch-msg hooks
    --verify              opposite of --no-verify
    -b, --[no-]binary     historical option -- no-op
    -3, --[no-]3way       allow fall back on 3way merging if needed
    -q, --[no-]quiet      be quiet
    -s, --[no-]signoff    add a Signed-off-by trailer to the commit message
    -u, --[no-]utf8       recode into utf8 (default)
    -k, --[no-]keep       pass -k flag to git-mailinfo
    --[no-]keep-non-patch pass -b flag to git-mailinfo
    -m, --[no-]message-id pass -m flag to git-mailinfo
    --[no-]keep-cr        pass --keep-cr flag to git-mailsplit for mbox format
    -c, --[no-]scissors   strip everything before a scissors line
    --quoted-cr <action>  pass it through git-mailinfo
    --[no-]whitespace <action>
                          pass it through git-apply
    --[no-]ignore-space-change
                          pass it through git-apply
    --[no-]ignore-whitespace
                          pass it through git-apply
    --[no-]directory <root>
                          pass it through git-apply
    --[no-]exclude <path> pass it through git-apply
    --[no-]include <path> pass it through git-apply
    -C <n>                pass it through git-apply
    -p <num>              pass it through git-apply
    --[no-]patch-format <format>
                          format the patch(es) are in
    --[no-]reject         pass it through git-apply
    --[no-]resolvemsg ... override error message when patch failure occurs
    --continue            continue applying patches after resolving a conflict
    -r, --resolved        synonyms for --continue
    --skip                skip the current patch
    --abort               restore the original branch and abort the patching operation
    --quit                abort the patching operation but keep HEAD where it is
    --show-current-patch[=(diff|raw)]
                          show the patch being applied
    --retry               try to apply current patch again
    --allow-empty         record the empty patch as an empty commit
    --[no-]committer-date-is-author-date
                          lie about committer date
    --[no-]ignore-date    use current timestamp for author date
    --[no-]rerere-autoupdate
                          update the index with reused conflict resolution if possible
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG-sign commits
    --empty (stop|drop|keep)
                          how to handle empty patches
    --[no-]rebasing       (internal use for git-rebase)

"#;

/// `enum resume_type`. `Apply` is never selected by an argument; `cmd_am`
/// promotes a bare `git am` inside a live session into it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resume {
    Apply,
    Resolved,
    Skip,
    Abort,
    Quit,
    AllowEmpty,
    ShowPatch(Sub),
}

/// `enum show_patch_type`. A bare `--show-current-patch` means `Raw`, which is
/// why `--show-current-patch --show-current-patch=raw` is accepted while
/// `--show-current-patch --show-current-patch=diff` is not.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sub {
    Raw,
    Diff,
}

/// `enum patch_format`, minus `PATCH_FORMAT_UNKNOWN` which is `None` here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Mbox,
    Stgit,
    StgitSeries,
    Hg,
    Mboxrd,
}

/// `enum keep_type` — what `-k`/`--keep-non-patch` pass to `git mailinfo`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keep {
    False,
    True,
    NonPatch,
}

/// `--empty=(stop|drop|keep)` — how `am_run` treats a message whose patch is
/// empty. `stop` is git's default (`STOP_ON_EMPTY_COMMIT`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Empty {
    Stop,
    Drop,
    Keep,
}

/// Everything `parse_options` fills in, in the same shape `struct am_state` uses.
struct Opts {
    resume: Option<(Resume, String)>,
    format: Option<Format>,
    paths: Vec<String>,
    interactive: bool,
    no_verify: bool,
    rebasing: bool,
    resolvemsg: Option<String>,
    /// `-b`/`--binary`/`--no-binary` was given. The option does nothing, but
    /// `cmd_am` prints a deprecation notice whenever it appears.
    binary_given: bool,
    threeway: bool,
    quiet: bool,
    signoff: bool,
    utf8: bool,
    keep: Keep,
    empty: Empty,
    /// `--signoff`/`--no-signoff`/`-s` as typed: `state.signoff` after
    /// parse_options(), which runs after am_load() (builtin/am.c:2454-2458), so
    /// a resumed session takes it over the `sign` file.
    signoff_given: Option<bool>,
    message_id: bool,
    scissors: Option<bool>,
    quoted_cr: Option<&'static str>,
    /// `--keep-cr` / `--no-keep-cr`, as git's tri-state `int keep_cr = -1`:
    /// `-1` is "not given", so `am.keepcr` decides.
    keep_cr: i32,
    rerere_autoupdate: Option<bool>,
    apply_opts: Vec<String>,
    // `do_commit` shaping flags. This port applies patches faithfully but cannot
    // reproduce these without unported substrate, so they are captured (rather
    // than the historical no-op) to refuse before writing a wrong commit.
    ignore_date: bool,
    committer_date_is_author_date: bool,
    /// `state->sign_commit` as the command line left it: `None` when neither
    /// `-S` nor `--no-gpg-sign` was given (so `commit.gpgSign` decides, see
    /// [`sign_commit`]), `Some(None)` for `--no-gpg-sign`, and `Some(Some(key))`
    /// for `-S[<key-id>]`/`--gpg-sign[=<key-id>]`, whose bare form is the `""`
    /// default key (builtin/am.c:2429-2438).
    gpg_sign: Option<Option<String>>,
}

impl Default for Opts {
    fn default() -> Self {
        // `am_state_init`: utf8 defaults on, everything else off.
        Self {
            resume: None,
            format: None,
            paths: Vec::new(),
            interactive: false,
            no_verify: false,
            rebasing: false,
            resolvemsg: None,
            binary_given: false,
            threeway: false,
            quiet: false,
            signoff: false,
            signoff_given: None,
            utf8: true,
            keep: Keep::False,
            empty: Empty::Stop,
            message_id: false,
            scissors: None,
            quoted_cr: None,
            keep_cr: -1,
            rerere_autoupdate: None,
            apply_opts: Vec::new(),
            ignore_date: false,
            committer_date_is_author_date: false,
            gpg_sign: None,
        }
    }
}

/// A parse failure. git prints the message and exits 129 without usage text.
enum Usage {
    /// `-h`: `parse_options_step()` renders the block to **stdout** and exits
    /// 0, with no `error:` line — a help request is not a rejection.
    Help,
    /// `--help-all`: the same renderer with `USAGE_FULL`, which for `am` keeps
    /// the hidden `-b` and `--rebasing` entries.
    HelpAll,
    /// The `PARSE_OPT_ERROR` shape: the `error:` line alone, exit 129, no usage
    /// block. `PARSE_OPT_ERROR` is `-1`, what `get_arg()` and a rejecting callback
    /// return, and `parse_options()` exits on it without calling
    /// `usage_with_options()` — so a bad *value* for a known option gets one line.
    Error(String),
    /// The `PARSE_OPT_UNKNOWN` shape: the same `error:` line **followed by** the
    /// usage block, both on stderr, exit 129 (parse-options.c:1210-1224). An
    /// unrecognised option name is the only thing that takes this path.
    Unknown(String),
    /// An abbreviation two entries claim: the token as typed and the two candidate
    /// spellings. Unlike [`Usage::Error`] this one also prints the option block —
    /// `parse_long_opt()` returns `PARSE_OPT_HELP_ERROR` after its `error()`,
    /// which routes to `usage_with_options_internal(..., USAGE_TO_STDERR)`.
    Ambiguous(String, String, String),
}

/// The `am.*` config values `git_am_config` reads before option parsing. Only
/// the keys whose effect this port actually reproduces are carried: both feed a
/// state file `am_setup` writes (`threeway`, `messageid`). `am.keepcr` is
/// deliberately absent — it only governs `mailsplit` CR handling this port does
/// not implement, so honoring it would change nothing observable.
struct AmDefaults {
    threeway: bool,
    message_id: bool,
}

/// `git_am_config`: read `am.threeway`/`am.messageId` as booleans. A malformed
/// value is git's exact `git_config_bool` fatal, returned so `am` can exit 128
/// at config-read time. Keys are queried lowercased so the diagnostic matches
/// git's (which reports the normalized variable name).
fn am_config(repo: &gix::Repository) -> std::result::Result<AmDefaults, String> {
    let snapshot = repo.config_snapshot();
    let file = snapshot.plumbing();
    Ok(AmDefaults {
        threeway: config_bool(file, "am.threeway")?.unwrap_or(false),
        message_id: config_bool(file, "am.messageid")?.unwrap_or(false),
    })
}

fn config_bool(file: &gix::config::File, key: &str) -> std::result::Result<Option<bool>, String> {
    match file.boolean(key) {
        Ok(v) => Ok(v),
        Err(_) => {
            let raw = file
                .string(key)
                .map(|v| String::from_utf8_lossy(&v).into_owned())
                .unwrap_or_default();
            Err(format!("fatal: bad boolean config value '{raw}' for '{key}'"))
        }
    }
}

pub fn am(args: &[String]) -> Result<ExitCode> {
    // Dispatch strips the subcommand today; tolerate it being present at [0].
    let args: &[String] = match args.first() {
        Some(a) if a == "am" => &args[1..],
        _ => args,
    };

    // ```c
    // show_usage_with_options_if_asked(argc, argv, usage, options);
    //
    // repo_config(the_repository, git_default_config, NULL);
    // ```
    // (builtin/am.c:2448-2450). A lone `-h`/`--help-all` is answered before the
    // config is read at all, so a malformed `am.threeWay` never gets looked at;
    // and git.c:474-476 demotes the `RUN_SETUP` of that same lone form to a
    // gentle setup ("demote to GENTLY to allow 'git cmd -h' outside repo"), so
    // it is answered with no repository either. Both mean the usage block has to
    // precede `discover()` here, not follow it.
    if args.len() == 1 {
        match args[0].as_str() {
            "-h" => return Ok(super::show_usage(USAGE)),
            "--help-all" => return Ok(super::show_usage(USAGE_ALL)),
            _ => {}
        }
    }
    crate::cstdio::defer();

    // `git_config(git_am_config, ...)` runs before `parse_options`, so a
    // malformed `am.*` boolean is a config-time fatal (exit 128) that precedes
    // any CLI usage error (exit 129), and the config values become the option
    // defaults the command line then overrides.
    let mut repo = crate::setup::discover()?;
    // Judged before anything injects a default identity; the check stands below.
    crate::settle_commit_identity(&mut repo);
    let repo = repo;
    let defaults = match am_config(&repo) {
        Ok(d) => d,
        Err(msg) => {
            eprintln!("{msg}");
            return Ok(ExitCode::from(128));
        }
    };

    let opts = match parse(args, &defaults) {
        Ok(o) => o,
        Err(Usage::Help) => return Ok(super::show_usage(USAGE)),
        Err(Usage::HelpAll) => return Ok(super::show_usage(USAGE_ALL)),
        Err(Usage::Error(msg)) => {
            eprintln!("{msg}");
            return Ok(ExitCode::from(129));
        }
        Err(Usage::Unknown(msg)) => {
            eprintln!("{msg}");
            eprint!("{USAGE}");
            return Ok(ExitCode::from(129));
        }
        Err(Usage::Ambiguous(tok, first, second)) => {
            return Ok(super::ambiguous_option(&tok, &first, &second, USAGE))
        }
    };

    // ```c
    // if (binary >= 0)
    //         fprintf_ln(stderr, _("The -b/--binary option has been a no-op for long time, and\n"
    //                              "it will be removed. Please do not use it anymore."));
    // ```
    // (builtin/am.c:2461-2464), immediately after `parse_options` and before any
    // session work — so it is printed even by an invocation that then dies.
    if opts.binary_given {
        eprintln!(
            "The -b/--binary option has been a no-op for long time, and\n\
             it will be removed. Please do not use it anymore."
        );
    }

    // "Ensure a valid committer ident can be constructed" —
    // `git_committer_info(IDENT_STRICT)` (builtin/am.c:2464-2465), right after the
    // option parse and before the index is read or any session is touched.
    if let Some(refusal) = crate::commit_tree_refusal(true) {
        return Ok(refusal.die());
    }

    let state_dir = repo.git_dir().join("rebase-apply");

    // `am_in_progress`: the directory alone is not a session — `next` and `last`
    // are written last by `am_setup` precisely so they mark completion.
    let in_progress = state_dir.is_dir()
        && state_dir.join("last").is_file()
        && state_dir.join("next").is_file();

    if !in_progress {
        // A directory without `next`/`last` is wreckage from an interrupted
        // setup; only the two teardown verbs may clear it.
        if state_dir.exists() && !opts.rebasing {
            return match opts.resume.as_ref().map(|(r, _)| *r) {
                Some(Resume::Abort) | Some(Resume::Quit) => {
                    std::fs::remove_dir_all(&state_dir)?;
                    Ok(ExitCode::SUCCESS)
                }
                _ => {
                    eprintln!(
                        "fatal: Stray {} directory found.\nUse \"git am --abort\" to remove it.",
                        display_dir(&repo, &state_dir)
                    );
                    Ok(ExitCode::from(128))
                }
            };
        }

        if opts.resume.is_some() {
            eprintln!("fatal: Resolve operation not in progress, we are not resuming.");
            return Ok(ExitCode::from(128));
        }

        if opts.interactive && opts.paths.is_empty() {
            eprintln!("fatal: interactive mode requires patches on the command line");
            return Ok(ExitCode::from(128));
        }

        // `am_setup` splits the mailbox and writes the session, then `am_run`
        // applies it (the split messages are already on disk as `0001`, `0002`,
        // … so the loop reads them back rather than carrying them in memory).
        return match setup(&repo, &state_dir, &opts)? {
            Setup::Ready(_messages) => run_am_loop(&repo, &state_dir, &Cli::from_opts(&opts), false),
            Setup::Failed(code) => Ok(ExitCode::from(code)),
        };
    }

    // Catch a patch fed to a live session. git treats a non-tty stdin as an
    // attempt to pipe one in, even when it is `/dev/null`.
    if !opts.paths.is_empty() || (opts.resume.is_none() && !std::io::stdin().is_terminal()) {
        eprintln!(
            "fatal: previous rebase directory {} still exists but mbox given.",
            display_dir(&repo, &state_dir)
        );
        return Ok(ExitCode::from(128));
    }
    let resume = opts.resume.as_ref().map_or(Resume::Apply, |(r, _)| *r);
    let cli = Cli::from_opts(&opts);

    match resume {
        // `RESUME_FALSE`/`RESUME_APPLY` both land in `am_run`; a bare `git am`
        // inside a live session re-drives the current (previously stopped) patch.
        Resume::Apply => run_am_loop(&repo, &state_dir, &cli, true),
        Resume::ShowPatch(sub) => show_patch(&repo, &state_dir, sub),
        Resume::Quit => {
            // `am_rerere_clear()` then `am_destroy()`. Neither touches HEAD, the
            // index or the worktree — the session is simply forgotten.
            let merge_rr = repo.git_dir().join("MERGE_RR");
            if merge_rr.exists() {
                std::fs::remove_file(&merge_rr)?;
            }
            std::fs::remove_dir_all(&state_dir)?;
            Ok(ExitCode::SUCCESS)
        }
        // `am_resolve` (with/without `allow_empty`), `am_skip`, `am_abort`.
        Resume::Resolved => am_resolve(&repo, &state_dir, &cli, false),
        Resume::AllowEmpty => am_resolve(&repo, &state_dir, &cli, true),
        Resume::Skip => am_skip(&repo, &state_dir, &cli),
        Resume::Abort => am_abort(&repo, &state_dir),
    }
}

// ---------------------------------------------------------------------------
// Option parsing
// ---------------------------------------------------------------------------

fn parse(args: &[String], defaults: &AmDefaults) -> Result<Opts, Usage> {
    // `am_state_init` sets these from `git_am_config` before `parse_options`
    // runs; a later `--3way`/`--no-3way`/`-m`/`--no-message-id` overrides them.
    let mut o = Opts {
        threeway: defaults.threeway,
        message_id: defaults.message_id,
        ..Opts::default()
    };
    let mut end_of_opts = false;
    let mut i = 0;

    while i < args.len() {
        let tok = args[i].as_str();
        i += 1;

        if end_of_opts || tok == "-" || !tok.starts_with('-') || tok.len() == 1 {
            o.paths.push(tok.to_string());
            continue;
        }
        if tok == "--" {
            end_of_opts = true;
            continue;
        }

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): tested on the token as typed, after the `--`
        // break above and ahead of the abbreviation resolver, because it is a
        // `strcmp` — `--help-a` and `--help-all=x` stay unknown options.
        if tok == "--help-all" {
            return Err(Usage::HelpAll);
        }

        // Respell a unique abbreviation as the name it resolves to, so `--interact`
        // reaches the same arm as `--interactive`. `tok` itself is still what the
        // rejections below quote, since the resolver hands an unclaimed name back
        // untouched.
        let canonical = match super::canonical_long(tok, LONG_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Err(Usage::Ambiguous(tok.to_string(), first, second))
            }
        };
        let tok = canonical.as_ref();

        if let Some(long) = tok.strip_prefix("--") {
            let (name, attached) = match long.find('=') {
                Some(at) => (&long[..at], Some(&long[at + 1..])),
                None => (long, None),
            };
            parse_long(&mut o, tok, name, attached, args, &mut i)?;
        } else {
            parse_short(&mut o, &tok[1..], args, &mut i)?;
        }
    }

    Ok(o)
}

/// Take the value for an option that requires one: `--opt=v` or `--opt v`.
fn take_value<'a>(
    tok: &str,
    attached: Option<&'a str>,
    args: &'a [String],
    i: &mut usize,
) -> Result<&'a str, Usage> {
    if let Some(v) = attached {
        return Ok(v);
    }
    if *i < args.len() {
        let v = args[*i].as_str();
        *i += 1;
        return Ok(v);
    }
    // `optname()` names a short option by its character and a long one by its
    // name, so the token's own dashes decide the wording — trimming them and
    // always saying `option` made `git am -C` report ``option `C'`` where stock
    // says ``switch `C'`` (parse-options.c:30-45).
    Err(Usage::Error(format!(
        "error: {} requires a value",
        crate::parseopt::OptName::typed(tok)
    )))
}

fn no_value(tok: &str, attached: Option<&str>) -> Result<(), Usage> {
    match attached {
        None => Ok(()),
        Some(_) => Err(Usage::Error(format!(
            "error: option `{}' takes no value",
            trim_dashes(tok)
        ))),
    }
}

fn trim_dashes(tok: &str) -> &str {
    let name = tok.trim_start_matches('-');
    match name.find('=') {
        Some(at) => &name[..at],
        None => name,
    }
}

fn parse_long(
    o: &mut Opts,
    tok: &str,
    name: &str,
    attached: Option<&str>,
    args: &[String],
    i: &mut usize,
) -> Result<(), Usage> {
    // `OPT_PASSTHRU_ARGV` records the option verbatim for `git apply`; the
    // negated form records `--no-<name>` rather than dropping the option.
    const PASSTHRU_ARG: &[&str] = &["whitespace", "directory", "exclude", "include"];
    const PASSTHRU_NOARG: &[&str] = &["ignore-space-change", "ignore-whitespace", "reject"];

    if let Some(base) = name.strip_prefix("no-") {
        if PASSTHRU_ARG.contains(&base) || PASSTHRU_NOARG.contains(&base) {
            no_value(tok, attached)?;
            o.apply_opts.push(format!("--no-{base}"));
            return Ok(());
        }
    }
    if PASSTHRU_ARG.contains(&name) {
        let v = take_value(tok, attached, args, i)?;
        o.apply_opts.push(format!("--{name}={v}"));
        return Ok(());
    }
    if PASSTHRU_NOARG.contains(&name) {
        no_value(tok, attached)?;
        o.apply_opts.push(format!("--{name}"));
        return Ok(());
    }

    match name {
        "interactive" => o.interactive = flag(tok, attached, true)?,
        "no-interactive" => o.interactive = flag(tok, attached, false)?,
        "3way" => o.threeway = flag(tok, attached, true)?,
        "no-3way" => o.threeway = flag(tok, attached, false)?,
        "quiet" => o.quiet = flag(tok, attached, true)?,
        "no-quiet" => o.quiet = flag(tok, attached, false)?,
        "signoff" => {
            o.signoff = flag(tok, attached, true)?;
            o.signoff_given = Some(o.signoff);
        }
        "no-signoff" => {
            o.signoff = flag(tok, attached, false)?;
            o.signoff_given = Some(o.signoff);
        }
        "utf8" => o.utf8 = flag(tok, attached, true)?,
        "no-utf8" => o.utf8 = flag(tok, attached, false)?,
        "keep" => {
            no_value(tok, attached)?;
            o.keep = Keep::True;
        }
        "no-keep" | "no-keep-non-patch" => {
            no_value(tok, attached)?;
            o.keep = Keep::False;
        }
        "keep-non-patch" => {
            no_value(tok, attached)?;
            o.keep = Keep::NonPatch;
        }
        "message-id" => o.message_id = flag(tok, attached, true)?,
        "no-message-id" => o.message_id = flag(tok, attached, false)?,
        // `OPT_SET_INT(0, "keep-cr", &keep_cr, …, 1)` with no `PARSE_OPT_NONEG`:
        // the negated spelling sets it to 0 rather than leaving it unset, which
        // is what makes `--no-keep-cr` override `am.keepcr = true`.
        "keep-cr" => {
            no_value(tok, attached)?;
            o.keep_cr = 1;
        }
        "no-keep-cr" => {
            no_value(tok, attached)?;
            o.keep_cr = 0;
        }
        "scissors" => o.scissors = Some(flag(tok, attached, true)?),
        "no-scissors" => o.scissors = Some(flag(tok, attached, false)?),
        "quoted-cr" => {
            let v = take_value(tok, attached, args, i)?;
            o.quoted_cr = Some(match v {
                "nowarn" => "nowarn",
                "warn" => "warn",
                "strip" => "strip",
                _ => {
                    return Err(Usage::Error(format!(
                        "error: bad action '{v}' for '--quoted-cr'"
                    )))
                }
            });
        }
        "patch-format" => {
            let v = take_value(tok, attached, args, i)?;
            o.format = Some(match v {
                "mbox" => Format::Mbox,
                "stgit" => Format::Stgit,
                "stgit-series" => Format::StgitSeries,
                "hg" => Format::Hg,
                "mboxrd" => Format::Mboxrd,
                _ => {
                    return Err(Usage::Error(format!(
                        "error: invalid value for '--patch-format': '{v}'"
                    )))
                }
            });
        }
        "no-patch-format" => {
            no_value(tok, attached)?;
            o.format = None;
        }
        "empty" => {
            let v = take_value(tok, attached, args, i)?;
            o.empty = match v {
                "stop" => Empty::Stop,
                "drop" => Empty::Drop,
                "keep" => Empty::Keep,
                _ => return Err(Usage::Error(format!("error: invalid value for '--empty': '{v}'"))),
            };
        }
        // `OPT_STRING(0, "resolvemsg", &state.resolvemsg, …)`: consulted only
        // when a patch fails to apply, where it *replaces* the whole
        // `--continue`/`--skip`/`--abort` hint block (builtin/am.c:1161-1184).
        // `git rebase --apply` passes its own `rebase_resolvemsg`, which is why a
        // conflicted `rebase --apply` says "git rebase --continue" and never
        // mentions `git am`.
        "resolvemsg" => {
            o.resolvemsg = Some(take_value(tok, attached, args, i)?.to_string());
        }
        "no-resolvemsg" => no_value(tok, attached)?,
        "rerere-autoupdate" => o.rerere_autoupdate = Some(flag(tok, attached, true)?),
        "no-rerere-autoupdate" => o.rerere_autoupdate = Some(flag(tok, attached, false)?),
        // These shape `do_commit`; captured so the apply loop can refuse rather
        // than commit with the wrong date/committer.
        "committer-date-is-author-date" => {
            o.committer_date_is_author_date = flag(tok, attached, true)?
        }
        "no-committer-date-is-author-date" => {
            o.committer_date_is_author_date = flag(tok, attached, false)?
        }
        "ignore-date" => o.ignore_date = flag(tok, attached, true)?,
        "no-ignore-date" => o.ignore_date = flag(tok, attached, false)?,
        // `OPT_BOOL('n', "no-verify", &state.no_verify, …)` — the sense of
        // the *name* is the value, so `--no-verify` sets it and `--verify`
        // clears it. It suppresses `applypatch-msg` and `pre-applypatch`;
        // `post-applypatch` runs either way.
        "no-verify" => o.no_verify = flag(tok, attached, true)?,
        "verify" => o.no_verify = flag(tok, attached, false)?,
        // `--binary` has been a documented no-op for years, but giving it still
        // prints a deprecation line (builtin/am.c:2461-2464). `binary` starts at
        // -1 and the notice fires on `binary >= 0`, i.e. for `--binary` and
        // `--no-binary` alike.
        "binary" | "no-binary" => {
            no_value(tok, attached)?;
            o.binary_given = true;
        }
        // `PARSE_OPT_OPTARG`: the value is attached or absent.
        "gpg-sign" => o.gpg_sign = Some(Some(attached.unwrap_or_default().to_owned())),
        "no-gpg-sign" => {
            no_value(tok, attached)?;
            o.gpg_sign = Some(None);
        }
        "rebasing" => {
            no_value(tok, attached)?;
            o.rebasing = true;
        }
        "no-rebasing" => {
            no_value(tok, attached)?;
            o.rebasing = false;
        }
        "continue" | "resolved" => cmdmode(o, tok, Resume::Resolved, attached)?,
        "skip" => cmdmode(o, tok, Resume::Skip, attached)?,
        "abort" => cmdmode(o, tok, Resume::Abort, attached)?,
        "quit" => cmdmode(o, tok, Resume::Quit, attached)?,
        // `OPT_CMDMODE(0, "retry", &resume_mode, ..., RESUME_APPLY)`
        // (builtin/am.c:2418-2420): the same mode a bare `git am` inside a live
        // session falls into, spelled as a verb so it conflicts with the others.
        "retry" => cmdmode(o, tok, Resume::Apply, attached)?,
        "allow-empty" => cmdmode(o, tok, Resume::AllowEmpty, attached)?,
        "show-current-patch" => {
            let sub = match attached {
                None | Some("raw") => Sub::Raw,
                Some("diff") => Sub::Diff,
                Some(v) => {
                    return Err(Usage::Error(format!(
                        "error: invalid value for '--show-current-patch': '{v}'"
                    )))
                }
            };
            cmdmode_checked(o, tok, Resume::ShowPatch(sub))?;
        }
        // `error(_("unknown option `%s'"), ctx.argv[0] + 2)` (parse-options.c:
        // 1215-1216) names the argument as typed, `=<value>` and all, so it
        // comes from `tok` rather than from the `name` split off it.
        _ => {
            return Err(Usage::Unknown(format!(
                "error: unknown option `{}'",
                tok.strip_prefix("--").unwrap_or(tok)
            )))
        }
    }
    Ok(())
}

/// `--opt`, `--opt=true` and `--opt=false` are the only accepted spellings for
/// an `OPT_BOOL`; a value is otherwise a usage error.
fn flag(tok: &str, attached: Option<&str>, on: bool) -> Result<bool, Usage> {
    no_value(tok, attached)?;
    Ok(on)
}

fn parse_short(
    o: &mut Opts,
    body: &str,
    args: &[String],
    i: &mut usize,
) -> Result<(), Usage> {
    // Every short option git defines is ASCII, so byte indices below are always
    // char boundaries and the `-C<n>`/`-p<num>` value slice cannot panic.
    if !body.is_ascii() {
        return Err(Usage::Unknown(format!("error: unknown switch `{body}'")));
    }
    let bytes = body.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let c = bytes[at] as char;
        at += 1;
        match c {
            'i' => o.interactive = true,
            '3' => o.threeway = true,
            'q' => o.quiet = true,
            's' => {
                o.signoff = true;
                o.signoff_given = Some(true);
            }
            'u' => o.utf8 = true,
            'k' => o.keep = Keep::True,
            'm' => o.message_id = true,
            'c' => o.scissors = Some(true),
            'n' => o.no_verify = true,
            'b' => o.binary_given = true, // historical no-op, but still warns
            'r' => cmdmode(o, "-r", Resume::Resolved, None)?,
            // `-C<n>`/`-p<num>` take the rest of the token, or the next argument.
            'C' | 'p' => {
                let v = if at < bytes.len() {
                    let rest = &body[at..];
                    at = bytes.len();
                    rest.to_string()
                } else if *i < args.len() {
                    let v = args[*i].clone();
                    *i += 1;
                    v
                } else {
                    return Err(Usage::Error(format!(
                        "error: {} requires a value",
                        crate::parseopt::OptName::Short(c)
                    )));
                };
                o.apply_opts.push(format!("-{c}{v}"));
            }
            // `-S[<key-id>]` takes an optional attached value.
            'S' => {
                o.gpg_sign = Some(Some(body[at..].to_owned()));
                at = bytes.len();
            }
            // parse_options_step() tests `internal_help` inside the
            // short-option loop, so `-h` answers from anywhere in a cluster.
            'h' => return Err(Usage::Help),
            _ => return Err(Usage::Unknown(format!("error: unknown switch `{c}'"))),
        }
    }
    Ok(())
}

/// `OPT_CMDMODE`: at most one resume verb, and the diagnostic quotes the two
/// argv tokens newest-first.
fn cmdmode(o: &mut Opts, tok: &str, want: Resume, attached: Option<&str>) -> Result<(), Usage> {
    no_value(tok, attached)?;
    cmdmode_checked(o, tok, want)
}

fn cmdmode_checked(o: &mut Opts, tok: &str, want: Resume) -> Result<(), Usage> {
    match &o.resume {
        Some((prev, prev_tok)) if *prev != want => Err(Usage::Error(format!(
            "error: options '{tok}' and '{prev_tok}' cannot be used together"
        ))),
        Some(_) => Ok(()),
        None => {
            o.resume = Some((want, tok.to_string()));
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// am_setup
// ---------------------------------------------------------------------------

enum Setup {
    /// The session directory is written; the vector holds the split messages
    /// (empty for the `git am </dev/null` case).
    Ready(Vec<Vec<u8>>),
    /// git printed a diagnostic and exits with this code.
    Failed(u8),
}

fn setup(repo: &gix::Repository, state_dir: &Path, o: &Opts) -> Result<Setup> {
    let format = match o.format {
        Some(f) => f,
        None => match detect_format(&o.paths)? {
            Detected::Format(f) => f,
            Detected::Unreadable(path, err) => {
                eprintln!(
                    "fatal: could not open '{path}' for reading: {}",
                    errno_msg(&err)
                );
                return Ok(Setup::Failed(128));
            }
            Detected::Unknown => {
                eprintln!("Patch format detection failed.");
                return Ok(Setup::Failed(128));
            }
        },
    };

    // `mkdir(state->dir)` comes first, so a `die()` out of the next statement leaves the
    // empty directory behind; a failed split removes it again (`am_destroy()`).
    std::fs::create_dir_all(state_dir)?;
    crate::lock::mark_state_changed();

    // `delete_ref(REBASE_HEAD)` runs before the split, so it happens even when the split then
    // fails, and it opens a ref transaction whether or not the ref exists — which is where a
    // `core.logAllRefUpdates` that `git_config_bool()` refuses is first read.
    repo.edit_reference(RefEdit {
        change: Change::Delete {
            expected: PreviousValue::Any,
            log: RefLog::AndReference,
            message: Default::default(),
        },
        name: full_name("REBASE_HEAD")?,
        deref: false,
    })?;

    let messages = match split_mail(repo, format, &o.paths, o.keep_cr)? {
        Split::Failed(errors) => {
            // git creates the directory before splitting and `am_destroy`s it on
            // failure, so the net effect on the repository is nothing.
            for e in errors {
                eprintln!("error: {e}");
            }
            eprintln!("fatal: Failed to split patches.");
            let _ = std::fs::remove_dir_all(state_dir);
            return Ok(Setup::Failed(128));
        }
        Split::Messages(m) => m,
    };

    // `mailsplit` numbers the messages `0001`, `0002`, … in the session; `am_run`
    // reads them back one at a time.
    for (n, msg) in messages.iter().enumerate() {
        std::fs::write(state_dir.join(format!("{:04}", n + 1)), msg)?;
    }

    write_bool(state_dir, "threeway", o.threeway || o.rebasing)?;
    write_bool(state_dir, "quiet", o.quiet)?;
    write_bool(state_dir, "sign", o.signoff)?;
    write_bool(state_dir, "utf8", o.utf8)?;
    if let Some(v) = o.rerere_autoupdate {
        write_bool(state_dir, "rerere-autoupdate", v)?;
    }
    write_text(
        state_dir,
        "keep",
        match o.keep {
            Keep::False => "f",
            Keep::True => "t",
            Keep::NonPatch => "b",
        },
    )?;
    write_bool(state_dir, "messageid", o.message_id)?;
    write_text(
        state_dir,
        "scissors",
        match o.scissors {
            None => "",
            Some(false) => "f",
            Some(true) => "t",
        },
    )?;
    write_text(state_dir, "quoted-cr", o.quoted_cr.unwrap_or(""))?;
    write_text(state_dir, "apply-opt", &sq_quote_argv(&o.apply_opts))?;
    write_text(state_dir, if o.rebasing { "rebasing" } else { "applying" }, "")?;

    match repo.head_id().ok().map(|id| id.detach()) {
        Some(head) => {
            write_text(state_dir, "abort-safety", &head.to_hex().to_string())?;
            if !o.rebasing {
                repo.edit_reference(RefEdit {
                    change: Change::Update {
                        log: LogChange {
                            mode: RefLog::AndReference,
                            force_create_reflog: false,
                            message: "am".into(),
                        },
                        expected: PreviousValue::Any,
                        new: Target::Object(head),
                    },
                    name: full_name("ORIG_HEAD")?,
                    deref: false,
                })?;
            }
        }
        None => {
            write_text(state_dir, "abort-safety", "")?;
            if !o.rebasing && repo.find_reference("ORIG_HEAD").is_ok() {
                repo.edit_reference(RefEdit {
                    change: Change::Delete {
                        expected: PreviousValue::Any,
                        log: RefLog::AndReference,
                        message: Default::default(),
                    },
                    name: full_name("ORIG_HEAD")?,
                    deref: false,
                })?;
            }
        }
    }

    // `next` and `last` are written last: they are what makes the directory a
    // session, so a crash before this point leaves a stray directory, not a
    // half-resumable one.
    write_text(state_dir, "next", "1")?;
    write_text(state_dir, "last", &messages.len().to_string())?;
    Ok(Setup::Ready(messages))
}

/// Outcome of `detect_patch_format`.
enum Detected {
    Format(Format),
    /// `xfopen` failed on the first path.
    Unreadable(String, std::io::Error),
    /// `PATCH_FORMAT_UNKNOWN`.
    Unknown,
}

fn detect_format(paths: &[String]) -> Result<Detected> {
    // git defaults to mbox for stdin and for directories, without reading them.
    let first = match paths.first() {
        None => return Ok(Detected::Format(Format::Mbox)),
        Some(p) => p.as_str(),
    };
    if first == "-" || Path::new(first).is_dir() {
        return Ok(Detected::Format(Format::Mbox));
    }

    let body = match std::fs::read(first) {
        Ok(b) => b,
        Err(e) => return Ok(Detected::Unreadable(first.to_string(), e)),
    };

    // `strbuf_getline` splits on LF and strips a trailing CR.
    let mut lines = body
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));

    // The first non-blank line decides most formats on its own.
    let empty: &[u8] = b"";
    let l1 = lines.find(|l| !l.is_empty()).unwrap_or(empty);
    if l1.starts_with(b"From ") || l1.starts_with(b"From: ") {
        return Ok(Detected::Format(Format::Mbox));
    }
    if l1.starts_with(b"# This series applies on GIT commit") {
        return Ok(Detected::Format(Format::StgitSeries));
    }
    if l1 == b"# HG changeset patch" {
        return Ok(Detected::Format(Format::Hg));
    }
    // An all-blank file never reaches the StGit or `is_mail` probes: git guards
    // both on `l1.len`.
    if l1.is_empty() {
        return Ok(Detected::Unknown);
    }

    let l2 = lines.next().unwrap_or(empty);
    let l3 = lines.next().unwrap_or(empty);
    if l2.is_empty()
        && (l3.starts_with(b"From:") || l3.starts_with(b"Author:") || l3.starts_with(b"Date:"))
    {
        return Ok(Detected::Format(Format::Stgit));
    }

    if is_mail(&body) {
        return Ok(Detected::Format(Format::Mbox));
    }
    Ok(Detected::Unknown)
}

/// `is_mail()`: every non-indented line up to the first blank one must look like
/// an RFC 2822 header field name, i.e. match `^[!-9;-~]+:`.
fn is_mail(body: &[u8]) -> bool {
    for line in body.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break; // end of header
        }
        if line[0] == b'\t' || line[0] == b' ' {
            continue; // folded continuation
        }
        let name_len = line
            .iter()
            .take_while(|&&b| matches!(b, b'!'..=b'9' | b';'..=b'~'))
            .count();
        if name_len == 0 || line.get(name_len) != Some(&b':') {
            return false;
        }
    }
    true
}

/// The messages a mailbox holds — each already converted to mail form — or why
/// it could not be read.
enum Split {
    Messages(Vec<Vec<u8>>),
    Failed(Vec<String>),
}

/// `is_from_line()` (builtin/mailsplit.c): an mbox postmark. git does not look at the
/// object name at all — it looks for a date, requiring `HH:MM` digits around the last
/// colon on the line and a year past 90.
fn is_from_line(line: &[u8]) -> bool {
    if line.len() < 20 || !line.starts_with(b"From ") {
        return false;
    }
    // git scans back from `line + len - 2`, i.e. skipping the last byte.
    let end = line.len() - 1;
    let Some(colon) = line[5..end].iter().rposition(|b| *b == b':').map(|i| i + 5) else {
        return false;
    };
    let digit = |i: usize| line.get(i).is_some_and(u8::is_ascii_digit);
    if colon < 4 || !digit(colon - 4) || !digit(colon - 2) || !digit(colon - 1) {
        return false;
    }
    if !digit(colon + 1) || !digit(colon + 2) {
        return false;
    }
    // The year follows the time; anything at or below 90 is not a date git accepts.
    let tail = &line[colon + 3..];
    let year: i64 = std::str::from_utf8(tail)
        .ok()
        .and_then(|s| s.trim_start().split_whitespace().last().and_then(|w| w.parse().ok()))
        .unwrap_or(0);
    year > 90
}

/// `split_one()` (builtin/mailsplit.c:70-112): cut an mbox into its messages at
/// the postmark lines, each message keeping the postmark it starts with. Content
/// before the first postmark is a message of its own, which is how a bare patch
/// file (git's `mailsplit -b`) reaches `am`.
///
/// Two per-line rewrites happen on the way out, and both are part of what the
/// consumer then sees:
///
/// ```c
/// if (!keep_cr && buf.len > 1 && buf.buf[buf.len-1] == '\n' &&
///         buf.buf[buf.len-2] == '\r') {
///         strbuf_setlen(&buf, buf.len-2);
///         strbuf_addch(&buf, '\n');
/// }
/// if (mboxrd && is_gtfrom(&buf))
///         strbuf_remove(&buf, 0, 1);
/// ```
///
/// * **CRLF → LF unless `--keep-cr`.** This is `mailsplit`'s default, not an
///   option, so a CRLF mailbox reaches `mailinfo`/`apply` with Unix line endings
///   and applies. Skipping it made every CRLF mbox fail (`git am` exit 128 on a
///   patch stock applies), which is the opposite of what `--keep-cr` is for.
/// * **`>From ` unescaping under `--patch-format=mboxrd`**, the reverse of the
///   quoting `--pretty=mboxrd` applies when a body line would otherwise look
///   like a postmark. One leading `>` is removed from any run of `>`s followed
///   by `From `.
///
/// The postmark test runs on the line as read, *before* either rewrite, exactly
/// as the C's loop order has it — `is_from_line()` scans back from `len - 2` for
/// the time's colon, so a trailing `\r` does not hide a postmark.
fn split_mbox_body(body: &[u8], keep_cr: bool, mboxrd: bool) -> Vec<Vec<u8>> {
    let mut msgs: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    for line in body.split_inclusive(|b| *b == b'\n') {
        let bare = line.strip_suffix(b"\n").unwrap_or(line);
        if is_from_line(bare) && !current.is_empty() {
            msgs.push(std::mem::take(&mut current));
        }
        let mut out: &[u8] = line;
        let stripped;
        if !keep_cr && line.len() > 1 && line.ends_with(b"\r\n") {
            stripped = [&line[..line.len() - 2], b"\n"].concat();
            out = &stripped;
        }
        if mboxrd && is_gtfrom(out) {
            current.extend_from_slice(&out[1..]);
        } else {
            current.extend_from_slice(out);
        }
    }
    if !current.is_empty() {
        msgs.push(current);
    }
    msgs
}

/// `split_one(f, name, 1)` as `split_maildir()` calls it — one message out of one
/// Maildir file, with `allow_bare` set.
///
/// ```c
/// int is_bare = !is_from_line(buf.buf, buf.len);
/// ...
/// do {
///         if (!keep_cr && buf.len > 1 && buf.buf[buf.len-2] == '\r') { ... }
///         if (mboxrd && is_gtfrom(&buf)) strbuf_remove(&buf, 0, 1);
///         if (fwrite(buf.buf, 1, buf.len, output) != buf.len) ...
/// } while (!strbuf_getwholeline(&buf, mbox, '\n') &&
///          !(!is_bare && is_from_line(buf.buf, buf.len)));
/// ```
///
/// One thing separates this from [`split_mbox_body`]: the `From ` scan is armed
/// only when the *first* line already was a postmark, so a bare mail is copied
/// whole however many `From ` lines its body happens to contain, where an mbox
/// would be cut at each of them. The `\r\n` rewrite and the mboxrd un-escaping
/// are the same loop body in both.
fn split_maildir_body(body: &[u8], keep_cr: bool, mboxrd: bool) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut is_bare = true;
    for (n, line) in body.split_inclusive(|b| *b == b'\n').enumerate() {
        let bare = line.strip_suffix(b"\n").unwrap_or(line);
        if n == 0 {
            is_bare = !is_from_line(bare);
        } else if !is_bare && is_from_line(bare) {
            break;
        }
        let mut written: &[u8] = line;
        let stripped;
        if !keep_cr && line.len() > 1 && line.ends_with(b"\r\n") {
            stripped = [&line[..line.len() - 2], b"\n"].concat();
            written = &stripped;
        }
        if mboxrd && is_gtfrom(written) {
            out.extend_from_slice(&written[1..]);
        } else {
            out.extend_from_slice(written);
        }
    }
    out
}

/// `is_gtfrom()` (builtin/mailsplit.c:53-63): one or more `>` followed by
/// `From `. Shorter than `">From "` cannot qualify.
fn is_gtfrom(line: &[u8]) -> bool {
    if line.len() < b">From ".len() {
        return false;
    }
    let ngt = line.iter().take_while(|&&b| b == b'>').count();
    ngt > 0 && line[ngt..].starts_with(b"From ")
}

/// `split_mail()` (builtin/am.c:963-985).
///
/// `keep_cr` arrives as git's tri-state: negative means "not given", in which
/// case `am.keepcr` decides and defaults to off.
///
/// ```c
/// if (keep_cr < 0) {
///         keep_cr = 0;
///         repo_config_get_bool(the_repository, "am.keepcr", &keep_cr);
/// }
/// ```
///
/// Only the mbox formats consult it: `stgit_patch_to_mail()` and
/// `hg_patch_to_mail()` both take it as `int keep_cr UNUSED`.
fn split_mail(
    repo: &gix::Repository,
    format: Format,
    paths: &[String],
    keep_cr: i32,
) -> Result<Split> {
    let keep_cr = if keep_cr >= 0 {
        keep_cr == 1
    } else {
        repo.config_snapshot().boolean("am.keepcr") == Some(true)
    };
    match format {
        Format::Mbox => split_mbox(paths, keep_cr, false),
        Format::Mboxrd => split_mbox(paths, keep_cr, true),
        // `split_mail_conv` writes one message per input path, converting it;
        // with no paths it reads stdin as a single patch.
        Format::Stgit => split_conv(paths, convert_stgit),
        Format::Hg => split_conv(paths, convert_hg),
        Format::StgitSeries => split_stgit_series(paths),
    }
}

/// `git mailsplit`: each path is an mbox file or a Maildir, and no path at all
/// means stdin. Each file is cut at its `From ` postmarks by
/// [`split_mbox_body`]; a Maildir contributes one message per file, in the order
/// [`mailsplit::populate_maildir_list`] builds and with the single-message
/// treatment [`split_maildir_body`] gives each.
fn split_mbox(paths: &[String], keep_cr: bool, mboxrd: bool) -> Result<Split> {
    let mut msgs: Vec<Vec<u8>> = Vec::new();
    if paths.is_empty() {
        msgs.extend(split_mbox_body(&read_stdin()?, keep_cr, mboxrd));
        return Ok(Split::Messages(msgs));
    }
    for p in paths {
        if p == "-" {
            msgs.extend(split_mbox_body(&read_stdin()?, keep_cr, mboxrd));
            continue;
        }
        let path = Path::new(p);
        if path.is_dir() {
            // `split_maildir()` (builtin/mailsplit.c:172-217) walks the one list
            // `populate_maildir_list()` built — `cur/` then `new/` merged into a
            // single `string_list` ordered by `maildir_filename_cmp()`, so
            // `cur/9` precedes `cur/10` and every `cur/` entry precedes a `new/`
            // entry that sorts after it — and hands each file to
            // `split_one(f, name, 1)`.
            //
            // ```c
            // if (ret < 0) {
            //         error("cannot split patches from %s", arg);
            //         return 1;
            // }
            // ```
            // (builtin/mailsplit.c:366-369) — every `split_maildir()` failure
            // adds this second line after its own diagnostic. Only the `stat()`
            // failure at :356 returns without it, which is the mbox arm below.
            let failed = |msg: String| {
                Ok(Split::Failed(vec![
                    msg,
                    format!("cannot split patches from {p}"),
                ]))
            };
            let list = match super::mailsplit::populate_maildir_list(p) {
                Ok(list) => list,
                Err(msg) => return failed(msg),
            };
            for entry in &list {
                let file = entry.path(path);
                // ```c
                // if (strbuf_getwholeline(&buf, f, '\n')) {
                //         error_errno("cannot read mail %s", file);
                //         goto out;
                // }
                // ```
                // — an unreadable or empty mail stops the whole split.
                match std::fs::read(&file) {
                    Ok(body) if !body.is_empty() => {
                        msgs.push(split_maildir_body(&body, keep_cr, mboxrd));
                    }
                    Ok(_) => {
                        let e = std::io::Error::from_raw_os_error(0);
                        return failed(format!(
                            "cannot read mail {}: {}",
                            entry.shown(p),
                            errno_msg(&e)
                        ));
                    }
                    Err(e) => {
                        return failed(format!(
                            "cannot open mail {}: {}",
                            entry.shown(p),
                            errno_msg(&e)
                        ))
                    }
                }
            }
            continue;
        }
        match std::fs::read(path) {
            Ok(body) => msgs.extend(split_mbox_body(&body, keep_cr, mboxrd)),
            Err(e) => {
                return Ok(Split::Failed(vec![format!(
                    "cannot stat {p}: {}",
                    errno_msg(&e)
                )]))
            }
        }
    }
    Ok(Split::Messages(msgs))
}

/// `split_mail_conv`: one output message per input path, stdin when none. The
/// converter (`stgit`/`hg`) turns each source into mail form.
fn split_conv(
    paths: &[String],
    conv: fn(&[u8]) -> std::result::Result<Vec<u8>, String>,
) -> Result<Split> {
    // `if (ret) return error(_("could not parse patch '%s'"), *paths);`
    // (builtin/am.c:783-784) — the converter's own diagnostic first, then this
    // one naming the path as the command line spelled it, then the caller's
    // `fatal: Failed to split patches.`
    let failed = |p: &str, why: String| {
        Ok(Split::Failed(vec![why, format!("could not parse patch '{p}'")]))
    };
    if paths.is_empty() {
        return match conv(&read_stdin()?) {
            Ok(m) => Ok(Split::Messages(vec![m])),
            Err(why) => failed("-", why),
        };
    }
    let mut msgs: Vec<Vec<u8>> = Vec::new();
    for p in paths {
        if p == "-" {
            match conv(&read_stdin()?) {
                Ok(m) => msgs.push(m),
                Err(why) => return failed(p, why),
            }
            continue;
        }
        // git has already written the messages for the preceding paths, but the
        // caller destroys the whole session directory on failure.
        match std::fs::read(p) {
            Ok(body) => match conv(&body) {
                Ok(m) => msgs.push(m),
                Err(why) => return failed(p, why),
            },
            Err(e) => {
                return Ok(Split::Failed(vec![format!(
                    "could not open '{p}' for reading: {}",
                    errno_msg(&e)
                )]))
            }
        }
    }
    Ok(Split::Messages(msgs))
}

/// `split_mail_stgit_series`: one series file listing patch files beside it.
fn split_stgit_series(paths: &[String]) -> Result<Split> {
    if paths.len() != 1 {
        return Ok(Split::Failed(vec![
            "Only one StGIT patch series can be applied at once".to_string(),
        ]));
    }
    let series = Path::new(&paths[0]);
    let body = match std::fs::read(series) {
        Ok(b) => b,
        Err(e) => {
            return Ok(Split::Failed(vec![format!(
                "could not open '{}' for reading: {}",
                paths[0],
                errno_msg(&e)
            )]))
        }
    };
    // `dirname()` of a bare filename is `.`, which is what git prefixes with.
    let dir = match series.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    // `strbuf_getline_lf` yields no entry for the newline that ends the last
    // line, but a genuinely blank line in the middle is an entry.
    let body = body.strip_suffix(b"\n").unwrap_or(&body);
    let mut listed: Vec<String> = Vec::new();
    for line in body.split(|&b| b == b'\n') {
        if line.first() == Some(&b'#') {
            continue; // comment line
        }
        listed.push(dir.join(line.as_bstr().to_string()).display().to_string());
    }
    // The listed patches are themselves StGit patches.
    split_conv(&listed, convert_stgit)
}

/// `stgit_patch_to_mail`: the first line becomes the `Subject`, `From:`/`Author:`
/// and `Date:` become mail headers, and the remainder is the body. Only the
/// header/subject/body shape matters downstream, so the copy is byte-faithful
/// enough for `is_empty`/`Subject` detection.
fn convert_stgit(input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let lines = getlines(input);
    let mut out: Vec<u8> = Vec::new();
    let mut subject_printed = false;
    let mut it = lines.iter();
    while let Some(line) = it.next() {
        // ```c
        // if (str_isspace(sb.buf))                        continue;
        // else if (skip_prefix(sb.buf, "Author:", &str))  fprintf(out, "From:%s\n", str);
        // else if (starts_with(sb.buf, "From") ||
        //          starts_with(sb.buf, "Date"))           fprintf(out, "%s\n", sb.buf);
        // else if (!subject_printed)                      fprintf(out, "Subject: %s\n", sb.buf);
        // else                                          { fprintf(out, "\n%s\n", sb.buf); break; }
        // ```
        // The prefixes are `Author:` (no space — the rest of the line, leading
        // space included, is copied verbatim after `From:`) and the bare words
        // `From`/`Date`, whose whole line is echoed unchanged. Requiring
        // `"Author: "`/`"From: "`/`"Date: "` instead silently turned an
        // `Author:<name>` header into the subject line.
        if is_blank(line) {
            continue;
        } else if let Some(v) = line.strip_prefix(b"Author:".as_slice()) {
            out.extend_from_slice(b"From:");
            out.extend_from_slice(v);
            out.push(b'\n');
        } else if line.starts_with(b"From") || line.starts_with(b"Date") {
            out.extend_from_slice(line);
            out.push(b'\n');
        } else if !subject_printed {
            out.extend_from_slice(b"Subject: ");
            out.extend_from_slice(line);
            out.push(b'\n');
            subject_printed = true;
        } else {
            out.push(b'\n');
            out.extend_from_slice(line);
            out.push(b'\n');
            for rest in it {
                out.extend_from_slice(rest);
                out.push(b'\n');
            }
            break;
        }
    }
    Ok(out)
}

/// `str_isspace()`: the line is empty or entirely whitespace.
fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|b| b.is_ascii_whitespace())
}

/// `hg_patch_to_mail` (builtin/am.c:881-946): `# User`/`# Date` become headers,
/// other `# ` lines are dropped, and the first ordinary line starts the body.
///
/// `# Date` is **not** copied through. Mercurial writes `<epoch> <seconds west
/// of UTC>`; git parses both halves, converts the offset to its own
/// hours-and-minutes-east form and re-emits the whole thing as RFC2822:
///
/// ```c
/// tz2 = labs(tz) / 3600 * 100 + labs(tz) % 3600 / 60;
/// if (tz > 0)
///         tz2 = -tz2;
/// fprintf(out, "Date: %s\n", show_date(timestamp, tz2, DATE_MODE(RFC2822)));
/// ```
///
/// Passing the mercurial spelling through instead left `mailinfo` with a date it
/// cannot parse, so every hg patch was committed with the *current* time —
/// `git am --patch-format=hg` exited 0 having thrown the author date away.
///
/// The three refusals are git's, and each aborts the whole split
/// (`could not parse patch '<path>'`, then `fatal: Failed to split patches.`).
fn convert_hg(input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let lines = getlines(input);
    let mut out: Vec<u8> = Vec::new();
    let mut it = lines.iter();
    while let Some(line) = it.next() {
        if let Some(v) = strip(line, b"# User ") {
            out.extend_from_slice(b"From: ");
            out.extend_from_slice(v);
            out.push(b'\n');
        } else if let Some(v) = strip(line, b"# Date ") {
            out.extend_from_slice(b"Date: ");
            out.extend_from_slice(hg_date(v)?.as_bytes());
            out.push(b'\n');
        } else if line.starts_with(b"# ") {
            continue;
        } else {
            out.push(b'\n');
            out.extend_from_slice(line);
            out.push(b'\n');
            for rest in it {
                out.extend_from_slice(rest);
                out.push(b'\n');
            }
            break;
        }
    }
    Ok(out)
}

/// The `# Date <timestamp> <tz>` half of `hg_patch_to_mail()`.
///
/// `parse_timestamp()` is `strtoumax` and the offset is `strtol`, both base 10,
/// and git tests `errno` after each — which on this platform's libc is set when
/// no digits were consumed, so a non-numeric field is reported as that field
/// rather than as a malformed line.
fn hg_date(field: &[u8]) -> std::result::Result<String, String> {
    let text = String::from_utf8_lossy(field);
    let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let n = digits(&text);
    if n == 0 {
        return Err("invalid timestamp".to_string());
    }
    let seconds: i64 = text[..n].parse().map_err(|_| "invalid timestamp".to_string())?;
    let rest = &text[n..];
    let Some(rest) = rest.strip_prefix(' ') else {
        return Err("invalid Date line".to_string());
    };
    let sign_len = usize::from(rest.starts_with('-') || rest.starts_with('+'));
    let n = sign_len + digits(&rest[sign_len..]);
    if n == sign_len {
        return Err("invalid timezone offset".to_string());
    }
    let tz: i64 = rest[..n].parse().map_err(|_| "invalid timezone offset".to_string())?;
    if !rest[n..].is_empty() {
        return Err("invalid Date line".to_string());
    }
    // `tz2 = labs(tz) / 3600 * 100 + labs(tz) % 3600 / 60; if (tz > 0) tz2 = -tz2;`
    // — seconds *west* of UTC become git's `+HHMM` east of it.
    let abs = tz.abs();
    let hhmm = abs / 3600 * 100 + abs % 3600 / 60;
    let hhmm = if tz > 0 { -hhmm } else { hhmm };
    // git's offset is in seconds east of UTC; `hhmm` is the printed `+HHMM`.
    let offset = (hhmm / 100 * 3600 + hhmm % 100 * 60) as i32;
    let time = gix::date::Time { seconds, offset };
    // A timestamp `jiff` cannot represent is out of git's range too; git's
    // `show_date()` falls back to the raw seconds there.
    Ok(time
        .format(gix::date::time::format::GIT_RFC2822)
        .unwrap_or_else(|_| format!("{seconds}")))
}

/// `strbuf_getline_lf` over a buffer: split on LF, and drop the empty trailing
/// element a final newline would otherwise produce. Empty input yields no lines.
fn getlines(input: &[u8]) -> Vec<&[u8]> {
    if input.is_empty() {
        return Vec::new();
    }
    let body = input.strip_suffix(b"\n").unwrap_or(input);
    body.split(|&b| b == b'\n').collect()
}

fn strip<'a>(line: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    line.strip_prefix(prefix)
}

// ---------------------------------------------------------------------------
// am_run
// ---------------------------------------------------------------------------

/// `am_run`'s pre-flight, shared by the fresh and resume paths: report unmerged
/// entries on stdout, then refuse a dirty index. `Some(code)` means git has
/// already stopped here; `None` means the apply loop may proceed.
fn preflight(repo: &gix::Repository, state_dir: &Path) -> Result<Option<ExitCode>> {
    let dirty_marker = state_dir.join("dirtyindex");
    if dirty_marker.exists() {
        std::fs::remove_file(&dirty_marker)?;
    }

    let mut index = crate::index_open::or_empty(repo)?;

    // `repo_refresh_and_write_index()` (am.c:1819) walks the index in order
    // (read-cache.c:1526-1600). Under `REFRESH_QUIET` it still reports unmerged
    // entries, once per path, on stdout; a stage-0 entry whose stat cannot vouch
    // for it is hashed by `ce_compare_data()`, whose `index_fd()` asks attributes
    // first — and `git_check_attr()` (attr.c:1330) dies on an `--attr-source` /
    // `GIT_ATTR_SOURCE` that names no tree-ish (attr.c:1221-1226), before the
    // dirty-index check below is reached.
    if let Some(death) = super::read_tree::StatCtx::refresh_dies_on_attr_source(repo, &index, |_| true)? {
        for path in &death.unmerged {
            println!("{path}: needs merge");
        }
        return Ok(Some(death.die()?));
    }
    // `refresh_index(REFRESH_QUIET)` names each conflicted path once, then
    // `write_locked_index(..., COMMIT_LOCK)` writes the index whatever it found
    // (read-cache.c:1484-1492); a write that fails is `unable to write index file`.
    super::update_index::refresh_index(
        repo,
        &mut index,
        super::update_index::RefreshFlags { quiet: true, ..Default::default() },
        None,
        None,
    )?;
    if crate::index_racy::write(repo, &mut index).is_err() {
        crate::git_fatal!("unable to write index file");
    }
    let state: &gix::index::State = &index;

    let dirty = dirty_paths(repo, state)?;
    if !dirty.is_empty() {
        write_bool(state_dir, "dirtyindex", true)?;
        let list: Vec<String> = dirty.iter().map(|p| p.to_string()).collect();
        eprintln!(
            "fatal: Dirty index: cannot apply patches (dirty: {})",
            list.join(" ")
        );
        return Ok(Some(ExitCode::from(128)));
    }
    Ok(None)
}

/// The CLI-only knobs `am_load` never persists (`empty_type`, `--interactive`,
/// and the `do_commit`-shaping flags), threaded through the loop and the resume
/// verbs from the current command line.
struct Cli {
    empty: Empty,
    interactive: bool,
    no_verify: bool,
    resolvemsg: Option<String>,
    ignore_date: bool,
    committer_date_is_author_date: bool,
    gpg_sign: Option<Option<String>>,
    /// [`Opts::signoff_given`].
    signoff: Option<bool>,
}

impl Cli {
    fn from_opts(o: &Opts) -> Self {
        Self {
            empty: o.empty,
            interactive: o.interactive,
            no_verify: o.no_verify,
            resolvemsg: o.resolvemsg.clone(),
            ignore_date: o.ignore_date,
            committer_date_is_author_date: o.committer_date_is_author_date,
            gpg_sign: o.gpg_sign.clone(),
            signoff: o.signoff_given,
        }
    }
}

/// How to re-invoke this binary for a ported subcommand. git's `am` shells out
/// to `git mailinfo`/`git apply`/`git write-tree`/`git commit-tree`/… and always
/// runs from the worktree root; mirror that by running the child from the
/// worktree with the state directory addressed relative to it, so a diagnostic
/// like `error: empty patch: '.git/rebase-apply/patch'` reads as git's does.
struct Ctx {
    exe: PathBuf,
    cwd: Option<PathBuf>,
    sdir: PathBuf,
    /// The same directory as an absolute path, for the `GIT_INDEX_FILE` the
    /// three-way fallback's scratch index needs: a child that inherits it
    /// resolves it against its *own* cwd, which is not always the worktree root.
    sdir_abs: PathBuf,
    /// `GIT_DIR` / `GIT_WORK_TREE` re-exported absolute for a child that starts
    /// in the worktree root. The user's own values are relative to the directory
    /// the command was typed in; git itself has already moved to the top of the
    /// work tree and made them absolute before any child runs
    /// (`setup_explicit_git_dir()`, setup.c), so `cd sub && git --work-tree=.. am`
    /// hands its `apply`/`write-tree` children the right tree. Inherited as-is,
    /// `..` resolved one level above the repository: `apply` patched the files
    /// but `write-tree` committed the old tree, and `GIT_DIR=../.git` was
    /// `not a git repository`.
    env: Vec<(&'static str, PathBuf)>,
}

impl Ctx {
    fn new(repo: &gix::Repository, state_dir: &Path) -> Result<Ctx> {
        let exe = crate::hosted::git_exe()
            .map_err(|e| anyhow::anyhow!("cannot locate the running executable: {e}"))?;
        // The two are compared absolute: `--work-tree=..` typed in a subdirectory
        // leaves gitoxide with a relative work tree beside an absolute git dir,
        // and a textual prefix test then ran the children from the user's cwd.
        //
        // `am` is `RUN_SETUP | NEED_WORK_TREE`, so git stands in the work tree root whatever the
        // state directory is — a submodule's lives in the superproject's `.git/modules/<name>`,
        // outside the tree it checks out. Then the children start there too, and reach the state
        // directory by its absolute path.
        let (cwd, sdir) = match repo.workdir().map(crate::hooks::absolutize) {
            Some(w) => {
                let state = crate::hooks::absolutize(state_dir);
                let sdir = state.strip_prefix(&w).map(Path::to_path_buf).unwrap_or(state);
                (Some(w), sdir)
            }
            None => (None, state_dir.to_path_buf()),
        };
        let sdir_abs = if state_dir.is_absolute() {
            state_dir.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|d| d.join(state_dir))
                .unwrap_or_else(|_| state_dir.to_path_buf())
        };
        let mut env = Vec::new();
        if cwd.is_some() {
            if std::env::var_os("GIT_DIR").is_some() {
                env.push(("GIT_DIR", crate::hooks::absolutize(repo.git_dir())));
            }
            if let (Some(_), Some(w)) = (std::env::var_os("GIT_WORK_TREE"), repo.workdir()) {
                env.push(("GIT_WORK_TREE", crate::hooks::absolutize(w)));
            }
        }
        Ok(Ctx {
            exe,
            cwd,
            sdir,
            sdir_abs,
            env,
        })
    }

    /// A child running `git <sub>` from the worktree root.
    fn cmd(&self, sub: &str) -> Command {
        let mut c = Command::new(&self.exe);
        c.arg(sub);
        if let Some(w) = &self.cwd {
            c.current_dir(w);
        }
        c.envs(self.env.iter().map(|(k, v)| (*k, v)));
        c
    }

    /// The `.git/rebase-apply/<name>` argument as the child should see it.
    fn spath(&self, name: &str) -> PathBuf {
        self.sdir.join(name)
    }
}

/// The session settings `am_load` reads back from the state directory. Both a
/// fresh run (right after `am_setup` wrote them) and a resume read the same
/// files, so the apply loop behaves identically in either entry path.
struct Loaded {
    threeway: bool,
    quiet: bool,
    signoff: bool,
    utf8: bool,
    keep: Keep,
    message_id: bool,
    scissors: Option<bool>,
    quoted_cr: String,
    apply_opts: Vec<String>,
    rebasing: bool,
    /// `state->allow_rerere_autoupdate`, read back from
    /// `$state_dir/rerere-autoupdate` (builtin/am.c:428-433): the file is only
    /// written when the option was given, so its absence is git's `0` — defer to
    /// `rerere.autoupdate`.
    rerere_autoupdate: Option<bool>,
}

fn read_state(state_dir: &Path, name: &str) -> String {
    std::fs::read_to_string(state_dir.join(name))
        .map(|s| s.trim_end_matches('\n').to_string())
        .unwrap_or_default()
}

/// `am_load`, restricted to the fields the apply loop consumes.
fn load_state(state_dir: &Path) -> Loaded {
    Loaded {
        threeway: read_state(state_dir, "threeway") == "t",
        quiet: read_state(state_dir, "quiet") == "t",
        signoff: read_state(state_dir, "sign") == "t",
        utf8: read_state(state_dir, "utf8") == "t",
        keep: match read_state(state_dir, "keep").as_str() {
            "t" => Keep::True,
            "b" => Keep::NonPatch,
            _ => Keep::False,
        },
        message_id: read_state(state_dir, "messageid") == "t",
        scissors: match read_state(state_dir, "scissors").as_str() {
            "t" => Some(true),
            "f" => Some(false),
            _ => None,
        },
        quoted_cr: read_state(state_dir, "quoted-cr"),
        apply_opts: sq_dequote(&read_state(state_dir, "apply-opt")),
        rebasing: state_dir.join("rebasing").exists(),
        // `if (file_exists(am_path(state, "rerere-autoupdate"))) … else
        // state->allow_rerere_autoupdate = 0;` (builtin/am.c:428-433). The file
        // is only written when the option was given, so its absence means
        // `rerere.autoupdate` decides.
        rerere_autoupdate: state_dir
            .join("rerere-autoupdate")
            .exists()
            .then(|| read_state(state_dir, "rerere-autoupdate") == "t"),
    }
}

/// The authorship and message `parse_mail` extracts (or `am_load` reads back
/// from `author-script`/`final-commit` when resuming).
struct CommitInfo {
    msg: Vec<u8>,
    /// Raw bytes, not text: `mailinfo` re-codes the message body into
    /// `metainfo_charset` but leaves the `Author:`/`Subject:` headers exactly as
    /// the mail spelled them, so a `charset=ISO-8859-1` mail hands `am` an author
    /// name with a bare `0xe9` in it. git carries that through to `fmt_ident()`
    /// untouched and lets `commit_tree_extended()`'s `verify_utf8()` transcribe
    /// it; decoding it here would replace the byte with U+FFFD and change the
    /// commit.
    author_name: BString,
    author_email: BString,
    author_date: BString,
}

/// `am_run`: apply every queued mail. `resume` marks the first iteration as a
/// live resume (`RESUME_APPLY`) — the current patch's `author-script`/
/// `final-commit`/`patch` are reused rather than re-parsed, but it is still
/// re-applied. A clean patch is applied with `git apply --index` and committed
/// preserving the mail's authorship; anything needing unported substrate refuses
/// before it could write a wrong commit or a wrong worktree.
fn run_am_loop(
    repo: &gix::Repository,
    state_dir: &Path,
    cli: &Cli,
    mut resume: bool,
) -> Result<ExitCode> {
    if let Some(code) = preflight(repo, state_dir)? {
        return Ok(code);
    }

    let ctx = Ctx::new(repo, state_dir)?;
    let mut ld = load_state(state_dir);
    // parse_options() overwrites what am_load() read (builtin/am.c:2454-2458),
    // for the am_run() cmd_am() starts on a live session. am_resolve() and
    // am_skip() call am_load() again before their am_run() (:1987-1989,
    // :2143-2145), so the rest of their run follows the `sign` file.
    if resume {
        if let Some(signoff) = cli.signoff {
            ld.signoff = signoff;
        }
    }

    let mut cur = read_count(state_dir, "next")?;
    let last = read_count(state_dir, "last")?;

    // `state->interactive` is a field, not a constant: answering `a` at the
    // prompt clears it, so every later patch in the same run is applied without
    // asking. A `--continue` re-enters here with the flag as the command line
    // set it, which is what git does too — the bit is never persisted.
    let mut interactive = cli.interactive;

    while cur <= last {
        let mail = state_dir.join(format!("{cur:04}"));
        if !mail.exists() {
            am_next(repo, state_dir, &mut cur)?;
            resume = false;
            continue;
        }

        let info = if resume {
            match load_current(repo, state_dir, cli)? {
                Some(ci) => ci,
                None => return Ok(ExitCode::from(128)),
            }
        } else {
            // `if (state->rebasing) skip = parse_mail_rebase(…); else skip =
            // parse_mail(…);` (builtin/am.c:1845). `parse_mail_rebase` never
            // skips, so only the `parse_mail` arm has a `goto next`.
            let mut ci = if ld.rebasing {
                match parse_mail_rebase(&ctx, repo, state_dir, &mail)? {
                    Some(ci) => ci,
                    None => return Ok(ExitCode::from(128)),
                }
            } else {
                match parse_mail(&ctx, state_dir, &ld, &mail)? {
                    ParseOutcome::Skip => {
                        am_next(repo, state_dir, &mut cur)?;
                        resume = false;
                        continue;
                    }
                    ParseOutcome::Died(code) => return Ok(code),
                    ParseOutcome::Parsed(ci) => ci,
                }
            };
            // `am --signoff`: the trailer goes on before the message is stored, so
            // `final-commit` (and a later `--continue`) already carries it. git
            // appends it after either parse arm, so a `--rebasing --signoff`
            // replay gets it too.
            if ld.signoff {
                am_append_signoff(repo, &mut ci.msg)?;
            }
            write_author_script(state_dir, &ci)?;
            // `write_commit_msg(state)` (builtin/am.c:1858), unconditional.
            std::fs::write(state_dir.join("final-commit"), &ci.msg)?;
            ci
        };
        let mut info = info;

        // `if (state->interactive && do_interactive(state)) goto next;`
        // (builtin/am.c) — between the parse and the empty-patch decision, so
        // the body the prompt shows is the message `final-commit` already holds
        // and a refused patch is skipped before `applypatch-msg` ever runs.
        if interactive {
            match do_interactive(repo, state_dir, &mut info, &mut interactive)? {
                Interactive::Apply => {}
                Interactive::Skip => {
                    am_next(repo, state_dir, &mut cur)?;
                    resume = false;
                    continue;
                }
                Interactive::EndOfInput => {
                    eprintln!("fatal: unable to read from stdin; aborting");
                    return Ok(ExitCode::from(128));
                }
            }
        }

        let first = first_line(&info.msg);
        let patch_empty = is_empty_or_missing(&state_dir.join("patch"));
        let mut to_keep = false;

        if patch_empty {
            match cli.empty {
                Empty::Drop => {
                    if !ld.quiet {
                        say_subject("Skipping: ", first);
                    }
                    am_next(repo, state_dir, &mut cur)?;
                    resume = false;
                    continue;
                }
                Empty::Keep => {
                    to_keep = true;
                    if !ld.quiet {
                        say_subject("Creating an empty commit: ", first);
                    }
                }
                Empty::Stop => {
                    println!("Patch is empty.");
                    return die_user_resolve(repo, state_dir, cli);
                }
            }
        }

        // `if (run_applypatch_msg_hook(state)) exit(1);` (builtin/am.c:1889) —
        // after the empty-patch decision and before either the commit shortcut
        // or the apply, so a `--empty=keep` commit runs it too.
        if !run_applypatch_msg_hook(repo, state_dir, cli.no_verify, &mut info)? {
            return Ok(ExitCode::from(1));
        }
        let first = first_line(&info.msg);

        if !to_keep {
            if !ld.quiet {
                say_subject("Applying: ", first);
            }
            let applied = run_apply(&ctx, &ld, None)?;
            if let Some(code) = applied.process_exit() {
                return Ok(code);
            }
            if matches!(applied, Applied::Failed) {
                // `--3way` (and therefore every `--rebasing` session, which
                // `am_setup` forces threeway on) reconstructs a base tree from
                // the patch's own index lines and merges instead of giving up.
                let recovered = if ld.threeway {
                    let merged = match fall_back_threeway(&ctx, repo, &ld, &info.msg)? {
                        Ok(merged) => merged,
                        Err(code) => return Ok(code),
                    };
                    // "Applying the patch to an earlier tree and merging the
                    // result may have produced the same tree as ours."
                    if merged && index_has_no_changes(repo)? {
                        if !ld.quiet {
                            println!("No changes -- Patch already applied.");
                        }
                        am_next(repo, state_dir, &mut cur)?;
                        resume = false;
                        continue;
                    }
                    merged
                } else {
                    false
                };
                if !recovered {
                    say_subject(&format!("Patch failed at {cur:04} "), first);
                    if crate::advice::enabled("amWorkDir") {
                        eprintln!(
                            "hint: Use 'git am --show-current-patch=diff' to see the failed patch"
                        );
                    }
                    return die_user_resolve(repo, state_dir, cli);
                }
            }
        }

        if let Some(code) = do_commit(
            &ctx,
            repo,
            state_dir,
            &info,
            &ld,
            cli.no_verify,
            cli.ignore_date,
            cli.committer_date_is_author_date,
            sign_commit(repo, cli).as_deref(),
        )? {
            return Ok(code);
        }

        am_next(repo, state_dir, &mut cur)?;
        resume = false;
    }

    finish_am_run(repo, state_dir, &ld)
}

/// `state->sign_commit` for this invocation: `am_state_init()` seeds it from
/// `commit.gpgSign` (`""` when true, NULL when false; builtin/am.c:176-177) and
/// `-S`/`--no-gpg-sign` overwrite it. It is not saved in the state directory, so
/// a `--continue` is signed by its own command line and configuration.
fn sign_commit(repo: &gix::Repository, cli: &Cli) -> Option<String> {
    match &cli.gpg_sign {
        Some(explicit) => explicit.clone(),
        None => (repo.config_snapshot().boolean("commit.gpgSign") == Some(true)).then(String::new),
    }
}

/// What one turn of the `-i` prompt decided about the patch in hand.
enum Interactive {
    /// `y`, or `a` (which also clears the flag for the rest of the run).
    Apply,
    /// `n` — git's `return 1`, which is a `goto next` in the caller.
    Skip,
    /// `fgets()` came back `NULL`: `die("unable to read from stdin; aborting")`.
    EndOfInput,
}

/// git's `do_interactive()`: ask what to do with the patch in hand.
///
/// The loop prints the commit body between two rules and then the one-line
/// prompt *without* a newline, so the `Applying: …` that follows a `y` lands on
/// the same line — which is why stdout is flushed before every read and before
/// every child process.
///
/// Only the first byte of the answer is looked at, and only five of them mean
/// anything:
///
///   * `y`/`Y` — apply this patch;
///   * `a`/`A` — apply it and clear `state->interactive`, so nothing later asks;
///   * `n`/`N` — skip it;
///   * `e`/`E` — `launch_editor(am_path(state, "final-commit"), &msg, NULL)`,
///     which runs `$GIT_EDITOR` on the stored message and reads the file back
///     into `state->msg`, then asks again;
///   * `v`/`V` — page `am_path(state, "patch")`, then ask again.
///
/// Anything else, the empty line included, falls through to another ask. End of
/// input is fatal, and the `.git/rebase-apply/` the run had already built is
/// left where it is (checked against git 2.55.0 with stdin closed).
fn do_interactive(
    repo: &gix::Repository,
    state_dir: &Path,
    info: &mut CommitInfo,
    interactive: &mut bool,
) -> Result<Interactive> {
    use std::io::{BufRead, Write};

    loop {
        // The prompt is written unbuffered below; what `am` buffered so far goes
        // out first.
        crate::cstdio::flush();
        let mut out = std::io::stdout();
        out.write_all(b"Commit Body is:\n--------------------------\n")?;
        out.write_all(&info.msg)?;
        out.write_all(b"--------------------------\n")?;
        // `printf()` with no newline: the answer, and whatever the run prints
        // next, continue this line.
        out.write_all(b"Apply? [y]es/[n]o/[e]dit/[v]iew patch/[a]ccept all: ")?;
        out.flush()?;

        let mut reply = String::new();
        if std::io::stdin().lock().read_line(&mut reply)? == 0 {
            return Ok(Interactive::EndOfInput);
        }
        match reply.as_bytes().first().copied() {
            Some(b'y' | b'Y') => return Ok(Interactive::Apply),
            Some(b'a' | b'A') => {
                *interactive = false;
                return Ok(Interactive::Apply);
            }
            Some(b'n' | b'N') => return Ok(Interactive::Skip),
            Some(b'e' | b'E') => {
                let path = state_dir.join("final-commit");
                let _ = out.flush();
                let _ = crate::editor::launch_editor(Some(&repo), &path, &[]);
                // `launch_specified_editor()` reads the file back whatever the
                // editor did, so a message the editor left alone reloads
                // unchanged and a rewritten one replaces `state->msg`.
                if let Ok(edited) = std::fs::read(&path) {
                    info.msg = edited;
                }
            }
            Some(b'v' | b'V') => page_file(repo, &state_dir.join("patch"))?,
            _ => {}
        }
    }
}

/// `prepare_pager_args(&cp, pager); strvec_push(&cp.args, <file>); run_command(&cp)`
/// — the `v` answer's viewer. `git_pager(1)` resolves `$GIT_PAGER`, `core.pager`,
/// `$PAGER`, then the built-in default, and treats `cat` (and an empty value) as
/// "no pager", which `do_interactive` then spells as `cat` anyway.
fn page_file(repo: &gix::Repository, path: &Path) -> Result<()> {
    use std::io::Write;

    crate::cstdio::before_spawn();
    let _ = std::io::stdout().flush();
    let mut pager = crate::pager::resolve_pager(Some(&repo.config_snapshot()));
    if pager.is_empty() || pager == "cat" {
        pager = "cat".to_owned();
    }
    let mut cmd = crate::external::prepare_shell_cmd_str(&pager, [path.as_os_str()]);
    if std::env::var_os("LESS").is_none() {
        cmd.env("LESS", "FRX");
    }
    if std::env::var_os("LV").is_none() {
        cmd.env("LV", "-c");
    }
    if let Ok(mut child) = cmd.spawn() {
        let _ = child.wait();
    }
    Ok(())
}

/// `am_run`'s tail (builtin/am.c:1930-1946): the `rewritten` list is replayed to
/// notes and the `post-rewrite` hook, and only a non-`--rebasing` session tears
/// its own directory down — under `--rebasing` "it's up to the caller to take
/// care of housekeeping", which is why `git rebase --apply` still finds
/// `.git/rebase-apply` after `am` exits 0.
fn finish_am_run(repo: &gix::Repository, state_dir: &Path, ld: &Loaded) -> Result<ExitCode> {
    let rewritten = state_dir.join("rewritten");
    if !is_empty_or_missing(&rewritten) {
        // `copy_notes_for_rebase()` copies notes from each old commit to its
        // replacement. Nothing in this port rewrites notes and no
        // `notes.rewriteRef` is honoured anywhere, so with none configured stock
        // copies nothing either and the step is a no-op rather than a divergence.
        let payload = std::fs::read(&rewritten)?;
        let _ = crate::hooks::run(repo, "post-rewrite", &["rebase"], Some(&payload));
    }
    if !ld.rebasing {
        std::fs::remove_dir_all(state_dir)?;
        super::maintenance::run_auto_maintenance(repo, ld.quiet)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Outcome of running the mail through `git mailinfo`.
enum ParseOutcome {
    /// git's `parse_mail` returned 1 (pine folder data) — skip this message.
    Skip,
    /// `mailinfo` failed; git dies `could not parse patch`. Carries the exit code.
    Died(ExitCode),
    Parsed(CommitInfo),
}

/// `parse_mail`: run `git mailinfo <flags> msg patch < mail > info`, then read the
/// authorship/subject back out of `info` and assemble `final-commit`. The flags
/// mirror how `am` configures `struct mailinfo` from the loaded state.
fn parse_mail(ctx: &Ctx, state_dir: &Path, ld: &Loaded, mail: &Path) -> Result<ParseOutcome> {
    let info_file = state_dir.join("info");

    let input = std::fs::File::open(mail)
        .map_err(|e| anyhow::anyhow!("cannot open {mail:?}: {e}"))?;
    let info_out = std::fs::File::create(&info_file)
        .map_err(|e| anyhow::anyhow!("cannot create {info_file:?}: {e}"))?;

    let mut c = ctx.cmd("mailinfo");
    match ld.keep {
        Keep::True => {
            c.arg("-k");
        }
        Keep::NonPatch => {
            c.arg("-b");
        }
        Keep::False => {}
    }
    if ld.message_id {
        c.arg("-m");
    }
    if !ld.utf8 {
        c.arg("-n");
    }
    match ld.scissors {
        Some(true) => {
            c.arg("--scissors");
        }
        Some(false) => {
            c.arg("--no-scissors");
        }
        None => {}
    }
    if !ld.quoted_cr.is_empty() {
        c.arg(format!("--quoted-cr={}", ld.quoted_cr));
    }
    c.arg(ctx.spath("msg"))
        .arg(ctx.spath("patch"))
        .stdin(input)
        .stdout(info_out)
        .stderr(Stdio::inherit());

    let ok = c
        .status()
        .map_err(|e| anyhow::anyhow!("failed to run mailinfo: {e}"))?
        .success();
    if !ok {
        // git: `if (mailinfo(...)) die("could not parse patch")`. mailinfo has
        // already reported the specific reason (`error: empty patch: '<path>'`).
        eprintln!("fatal: could not parse patch");
        return Ok(ParseOutcome::Died(ExitCode::from(128)));
    }

    // Extract Subject/Author/Email/Date from the info block.
    let info = std::fs::read(&info_file).unwrap_or_default();
    let mut subjects: Vec<Vec<u8>> = Vec::new();
    let mut author_name = BString::default();
    let mut author_email = BString::default();
    let mut author_date = BString::default();
    for line in info.split(|&b| b == b'\n') {
        if let Some(v) = line.strip_prefix(b"Subject: ") {
            subjects.push(v.to_vec());
        } else if let Some(v) = line.strip_prefix(b"Author: ") {
            author_name = v.into();
        } else if let Some(v) = line.strip_prefix(b"Email: ") {
            author_email = v.into();
        } else if let Some(v) = line.strip_prefix(b"Date: ") {
            author_date = v.into();
        }
    }

    // git skips pine's internal folder marker.
    if author_name == "Mail System Internal Data" {
        return Ok(ParseOutcome::Skip);
    }

    // msg = <subjects joined by LF> + "\n\n" + <mailinfo body>, then stripspace.
    let mut msg: Vec<u8> = Vec::new();
    for (i, s) in subjects.iter().enumerate() {
        if i > 0 {
            msg.push(b'\n');
        }
        msg.extend_from_slice(s);
    }
    msg.extend_from_slice(b"\n\n");
    msg.extend_from_slice(&std::fs::read(state_dir.join("msg")).unwrap_or_default());
    let msg = stripspace(ctx, &msg)?;

    // write_commit_msg: `final-commit` holds the exact bytes.
    std::fs::write(state_dir.join("final-commit"), &msg)?;

    Ok(ParseOutcome::Parsed(CommitInfo {
        msg,
        author_name,
        author_email,
        author_date,
    }))
}

/// `strbuf_stripspace(&msg, 0)` == `git stripspace`.
fn stripspace(ctx: &Ctx, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = ctx
        .cmd("stripspace")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to run stripspace: {e}"))?;
    child
        .stdin
        .take()
        .expect("stripspace stdin was piped")
        .write_all(input)?;
    let out = child
        .wait_with_output()
        .map_err(|e| anyhow::anyhow!("failed to run stripspace: {e}"))?;
    Ok(out.stdout)
}

/// `run_apply` (builtin/am.c:1489): `git apply <apply-opts> <patch>`.
///
/// `index_file` is git's second parameter. `NULL` sets `apply_state.check_index`
/// — the `--index` spelling, applying to index *and* worktree — while a path
/// sets `apply_state.index_file` plus `apply_state.cached`, i.e. `--cached`
/// against that index, touching no file in the worktree. The second form is only
/// used by [`fall_back_threeway`], which builds two throw-away trees in a
/// scratch index before any of it reaches the user's files.
///
/// Under `--3way` git also silences the first attempt (`apply_verbosity =
/// verbosity_silent`), because a patch that fails here is expected to succeed
/// through the fallback and its complaints would be noise.
///
/// Returns whether the patch applied cleanly; the child's own diagnostics reach
/// stderr.
/// What one `run_apply()` attempt did.
///
/// git links `apply` in: `run_apply()` builds an argv, hands it to
/// `apply_parse_options()` and runs `apply_all_patches()` inside the `am`
/// process (builtin/am.c:1500-1540). So an option `apply`'s own parse-options
/// rejects — `-C` with a non-numeric value, say — reaches
/// `usage_with_options()`, which `exit(129)`s the *whole* `git am`. It never
/// returns to `am_run`, so `Patch failed at 0001 …`, the `--show-current-patch`
/// hints and `die_user_resolve()`'s 128 are all skipped. This port spawns
/// `apply` as a child, so that early exit has to be recognised from its status.
enum Applied {
    Ok,
    /// `apply` refused the patch: `am_run` goes on to `--3way` or gives up.
    Failed,
    /// `apply`'s parse-options refused an option and would have taken the whole
    /// process down with it.
    Usage,
    /// `apply` hit a `die()` — a bad `--attr-source` (attr.c:1226), a bad `-p`
    /// (apply.c:5043) — which in git ends `am` at 128 right there, with no
    /// `Patch failed at` and no advice. An error `apply_all_patches()` merely
    /// returns (apply.c:5194) is [`Applied::Failed`] even though `git apply`
    /// exits 128 for both, so the child reports the die on a status of its own.
    Died,
    /// `init_apply_state()` refused the configuration.
    Uninitialized,
}

impl Applied {
    /// The exit status of an attempt that took the whole `am` process down.
    fn process_exit(&self) -> Option<ExitCode> {
        match self {
            Applied::Usage => Some(ExitCode::from(129)),
            Applied::Died => Some(ExitCode::from(128)),
            // `if (init_apply_state(…)) BUG("init_apply_state() failed");` (builtin/am.c:1501-1502),
            // and `BUG()` ends in `abort()`.
            Applied::Uninitialized => {
                // Darwin's `abort()` writes out stdio's buffers, the `Applying:` line among them;
                // glibc's drops them.
                if cfg!(target_vendor = "apple") {
                    crate::cstdio::flush();
                }
                crate::fatal::write_report("BUG: ", "builtin/am.c:1502: init_apply_state() failed");
                std::process::abort()
            }
            Applied::Ok | Applied::Failed => None,
        }
    }
}

fn run_apply(ctx: &Ctx, ld: &Loaded, index_file: Option<&Path>) -> Result<Applied> {
    let mut c = ctx.cmd("apply");
    c.env(super::apply::LINKED_ENV, "1");
    match index_file {
        Some(path) => {
            c.arg("--cached").env(super::apply::LINKED_INDEX_ENV, path);
        }
        None => {
            c.arg("--index");
        }
    }
    for opt in &ld.apply_opts {
        c.arg(opt);
    }
    // `apply_state.apply_verbosity = verbosity_silent` (builtin/am.c:1531-1532) is
    // set after `apply_parse_options()`, and `check_apply_state()` then mutes the
    // error and warning routines only (apply.c:183-188): a `die()` still prints.
    // A trailing `-q` is that verbosity, applied after the patch's own options.
    if ld.threeway && index_file.is_none() {
        c.arg("-q");
    }
    c.arg(ctx.spath("patch"));
    let status = c
        .status()
        .map_err(|e| anyhow::anyhow!("failed to run apply: {e}"))?;
    Ok(match status.code() {
        Some(0) => Applied::Ok,
        Some(129) => Applied::Usage,
        Some(code) if code == i32::from(super::apply::LINKED_DIE_STATUS) => Applied::Died,
        Some(code) if code == i32::from(super::apply::LINKED_INIT_STATUS) => Applied::Uninitialized,
        _ => Applied::Failed,
    })
}

/// `fall_back_threeway` (builtin/am.c:1560): what `am -3` does when the patch
/// does not apply to the current tree.
///
/// The patch carries the pre-image blob of every hunk it touches in its `index`
/// lines, so `git apply --build-fake-ancestor` can reconstruct the tree the
/// patch *was* written against — for the paths the patch touches, and only
/// those. That reconstructed tree is the merge base; `HEAD` is ours; the patch
/// applied *to the reconstructed tree* is theirs. Merging the three lands the
/// patch's intent on the current tree, or leaves conflict markers where it
/// cannot.
///
/// git runs the two intermediate applies against a scratch index
/// (`.git/rebase-apply/patch-merge-index`) so a failure never touches the
/// worktree, and only the final merge is checked out.
///
/// Returns `Ok(true)` when the merge produced a clean result, `Ok(false)` when
/// it stopped — either arm having already printed what git prints — and
/// `Err(code)` when the linked-in apply ended the whole `am` process with `code`.
fn fall_back_threeway(
    ctx: &Ctx,
    repo: &gix::Repository,
    ld: &Loaded,
    msg: &[u8],
) -> Result<std::result::Result<bool, ExitCode>> {
    let index_path = ctx.sdir_abs.join("patch-merge-index");
    let _ = std::fs::remove_file(&index_path);

    // `repo_get_oid("HEAD")` falling back to the empty tree: an `am` onto an
    // unborn branch merges against nothing. git hands the *commit* to
    // `merge_ort_generic`, which peels it; this port's tree-merge takes trees
    // directly, so the peel happens here instead.
    let our_tree = match repo.head_id().ok().map(|id| id.detach()) {
        Some(head) => repo.find_commit(head)?.tree_id()?.detach(),
        None => repo.object_hash().empty_tree(),
    };

    // `build_fake_ancestor()` is a `run_command()` child (builtin/am.c:1562-1576),
    // so `start_command()`'s `fflush(NULL)` puts `Applying: …` out here.
    crate::cstdio::before_spawn();
    let mut fake = ctx.cmd("apply");
    fake.arg(format!("--build-fake-ancestor={}", index_path.display()));
    for opt in &ld.apply_opts {
        fake.arg(opt);
    }
    fake.arg(ctx.spath("patch"));
    if !fake
        .status()
        .map_err(|e| anyhow::anyhow!("failed to run apply: {e}"))?
        .success()
    {
        eprintln!("error: could not build fake ancestor");
        return Ok(Ok(false));
    }

    // `write_index_as_tree(&bases[0], the_repository->index, index_path, 0, NULL)`
    // (builtin/am.c:1598), in process: the index it writes back runs the
    // `post-index-change` hook without exporting `index_path`.
    let base_tree = match super::write_tree::write_index_file_as_tree(repo, &index_path)? {
        Some(t) => t.to_string(),
        None => {
            eprintln!("error: Repository lacks necessary blobs to fall back on 3-way merge.");
            return Ok(Ok(false));
        }
    };

    if !ld.quiet {
        println!("Using index info to reconstruct a base tree...");
        // `run_diff_index(DIFF_INDEX_CACHED)` filtered to A/M against `HEAD`:
        // the paths that needed reconstructing, so the user knows where to look
        // for a mismerge.
        // git runs this diff in process, into the same buffer; the child writes
        // straight to the fd, so what is buffered goes first.
        crate::cstdio::before_spawn();
        let _ = ctx
            .cmd("diff-index")
            .arg("--cached")
            .arg("--name-status")
            .arg("--diff-filter=AM")
            .arg("HEAD")
            .env("GIT_INDEX_FILE", &index_path)
            .status();
    }

    let applied = run_apply(ctx, ld, Some(&index_path))?;
    if let Some(code) = applied.process_exit() {
        return Ok(Err(code));
    }
    if matches!(applied, Applied::Failed) {
        eprintln!(
            "error: Did you hand edit your patch?\nIt does not apply to blobs recorded in its \
             index."
        );
        return Ok(Ok(false));
    }

    // `write_index_as_tree(&their_tree, …, index_path, 0, NULL)` (builtin/am.c:1624).
    let their_tree = match super::write_tree::write_index_file_as_tree(repo, &index_path)? {
        Some(t) => t.to_string(),
        None => {
            eprintln!("error: could not write tree");
            return Ok(Ok(false));
        }
    };

    if !ld.quiet {
        println!("Falling back to patching base and 3-way merge...");
    }

    // `o.branch1 = "HEAD"`, `o.branch2 = <first line of the message>`,
    // `o.ancestor = "constructed fake ancestor"` — the labels that end up in the
    // conflict markers.
    let their_label = String::from_utf8_lossy(first_line(msg)).into_owned();
    let labels = gix::merge::blob::builtin_driver::text::Labels {
        ancestor: Some(BStr::new(b"constructed fake ancestor")),
        current: Some(BStr::new(b"HEAD")),
        other: Some(BStr::new(their_label.as_bytes())),
    };
    let old_index = repo.index_or_load_from_head()?.into_owned();
    let applied = crate::merge_apply::three_way_merge_verbose(
        repo,
        oid_of(&base_tree)?,
        our_tree,
        oid_of(&their_tree)?,
        &old_index,
        labels,
        &std::sync::atomic::AtomicBool::default(),
        !ld.quiet,
    )?;
    // `merge_switch_to_result()` records the result either way (merge-ort.c:4950), before
    // `write_locked_index()` in `merge_ort_generic()` (merge-ort-wrappers.c).
    crate::merge_apply::write_auto_merge(repo, applied.tree_id)?;
    let mut index = applied.index;
    crate::index_racy::write(repo, &mut index)?;

    if !applied.conflicts.is_empty() {
        // ```c
        // if (merge_ort_generic(&o, &our_tree, &their_tree, 1, bases, &result)) {
        //         repo_rerere(the_repository, state->allow_rerere_autoupdate);
        //         …
        //         return error(_("Failed to merge in the changes."));
        // }
        // ```
        // (builtin/am.c:1651-1655). Without it a conflicted `git am -3` recorded
        // no preimage at all, so `rerere` had nothing to replay on the next
        // attempt and `--rerere-autoupdate` staged nothing — the `Recorded
        // preimage for '<path>'` line stock prints just above `error: Failed to
        // merge in the changes.` was missing along with the `rr-cache` entry.
        super::rerere::repo_rerere(repo, ld.rerere_autoupdate)?;
        eprintln!("error: Failed to merge in the changes.");
        return Ok(Ok(false));
    }
    Ok(Ok(true))
}


fn oid_of(hex: &str) -> Result<ObjectId> {
    ObjectId::from_hex(hex.trim().as_bytes())
        .map_err(|e| anyhow::anyhow!("could not parse object name {hex:?}: {e}"))
}

/// `get_mail_commit_oid` (builtin/am.c:88): under `--rebasing` the mailbox is
/// `git format-patch --stdout` output, whose `From <oid> Mon Sep 17 00:00:00
/// 2001` postmark names the commit each patch came from. Only that first line is
/// read — the message body is discarded in favour of the commit object itself,
/// which is the whole point of the mode (builtin/am.c:1457-1462: it "bypasses
/// git-mailinfo's munging of patches").
fn get_mail_commit_oid(repo: &gix::Repository, mail: &Path) -> Option<ObjectId> {
    let body = std::fs::read(mail).ok()?;
    let line = match body.find_byte(b'\n') {
        Some(p) => &body[..p],
        None => &body[..],
    };
    let hex = line.strip_prefix(b"From ".as_ref())?;
    // `get_oid_hex` reads exactly one hash worth of hex and ignores the rest of
    // the line (the `Mon Sep 17 00:00:00 2001` fake date).
    let n = repo.object_hash().len_in_hex();
    ObjectId::from_hex(hex.get(..n)?).ok()
}

/// `get_commit_info` (builtin/am.c:1353): the authorship and message of the
/// *commit*, not of the mail.
///
/// This is what makes `--rebasing` preserve the original author identity and
/// author date exactly — a rebase rewrites the committer, never the author — and
/// why a `--rebasing` session's `author-script` holds the replayed commit's own
/// author rather than whoever is running the rebase.
///
/// The date is `show_ident_date(&id, DATE_MODE(NORMAL))`, e.g.
/// `Thu Apr 7 15:13:13 2005 -0700`; `commit-tree` parses that spelling back to
/// the same `<seconds> <tz>` pair, so the replayed commit keeps the timestamp
/// bit-for-bit.
fn get_commit_info(repo: &gix::Repository, oid: ObjectId) -> Result<CommitInfo> {
    let commit = repo
        .find_commit(oid)
        .map_err(|e| anyhow::anyhow!("could not parse commit {oid}: {e}"))?;
    let author = commit.author()?;
    let time = author.time()?;
    Ok(CommitInfo {
        // `msg = strstr(buffer, "\n\n") + 2`: everything past the header block.
        msg: commit.message_raw()?.to_vec(),
        author_name: author.name.into(),
        author_email: author.email.into(),
        author_date: time.format_or_unix(gix::date::time::format::DEFAULT).into(),
    })
}

/// `write_commit_patch` (builtin/am.c:1398): regenerate the patch from the
/// commit rather than trusting the mail body.
///
/// `rev_info` is set up with `diff = 1`, `no_commit_id = 1`, `show_root_diff = 1`,
/// `abbrev = 0`, `flags.full_index`, `flags.binary` and `use_color = NEVER`, and
/// `am`'s config callback is `git_default_config` — not `git_diff_ui_config` —
/// so no `diff.*` UI knob (rename detection above all) is in play. `git
/// diff-tree` is the plumbing that carries exactly that setup.
///
/// **`--binary` is absent** because `git diff-tree` does not accept it in this
/// binary yet, so a commit whose patch needs a `GIT binary patch` body
/// regenerates as `Binary files … differ` and then fails to apply, stopping the
/// replay. That is loud rather than silent, and it goes away once `diff-tree`
/// learns the flag.
fn write_commit_patch(ctx: &Ctx, state_dir: &Path, oid: ObjectId) -> Result<()> {
    let out = std::fs::File::create(state_dir.join("patch"))?;
    let ok = ctx
        .cmd("diff-tree")
        .args([
            "-p",
            "--root",
            "--no-commit-id",
            "--full-index",
            "--no-renames",
            "--no-color",
        ])
        .arg(oid.to_hex().to_string())
        .stdout(Stdio::from(out))
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| anyhow::anyhow!("failed to run diff-tree: {e}"))?
        .success();
    if !ok {
        bail!("could not write the patch for {oid}");
    }
    Ok(())
}

/// `parse_mail_rebase` (builtin/am.c:1464). Always applies the patch — there is
/// no skip arm — so the return is the commit info or a hard failure.
fn parse_mail_rebase(
    ctx: &Ctx,
    repo: &gix::Repository,
    state_dir: &Path,
    mail: &Path,
) -> Result<Option<CommitInfo>> {
    // `am_path(state, msgnum(state))`, rendered the way `git_path()` renders a
    // file under `$GIT_DIR`: `.git/rebase-apply/0001` from anywhere in the tree.
    let shown = crate::setup::git_path_display(repo, mail);
    let Some(oid) = get_mail_commit_oid(repo, mail) else {
        eprintln!("fatal: could not parse {shown}");
        return Ok(None);
    };
    // `commit = lookup_commit_or_die(&commit_oid, mail);` (commit.c:81-91):
    // `lookup_commit_reference()` peels a tag to its commit, so the postmark may
    // name an annotated tag — warned about, then replayed. A missing object, or
    // one that peels to something else (after `object_as_type()`'s own
    // `error:`), dies naming the mail file. The commit's info and diff are read
    // from the peeled commit; `original-commit` and `REBASE_HEAD` keep the
    // postmark's own id (builtin/am.c:1478-1482).
    let commit = match crate::objname::lookup_commit_reference(repo, oid) {
        crate::objname::CommitRef::Commit(commit) => commit,
        refused => {
            if let Some(error) = refused.type_error() {
                eprintln!("error: {error}");
            }
            eprintln!("fatal: could not parse {shown}");
            return Ok(None);
        }
    };
    if commit != oid {
        eprintln!("warning: {shown} {oid} is not a commit!");
    }
    let info = get_commit_info(repo, commit)?;
    write_commit_patch(ctx, state_dir, commit)?;
    write_text(state_dir, "original-commit", &oid.to_hex().to_string())?;
    // `refs_update_ref(…, "am", "REBASE_HEAD", …, REF_NO_DEREF, DIE_ON_ERR)`:
    // the commit being replayed, which `git status` and the conflict advice name.
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "am".into(),
            },
            expected: PreviousValue::Any,
            new: Target::Object(oid),
        },
        name: full_name("REBASE_HEAD")?,
        deref: false,
    })?;
    Ok(Some(info))
}

/// `am_load`'s `original-commit` read (builtin/am.c:407) — `state->orig_commit`,
/// null outside a `--rebasing` session.
fn read_orig_commit(state_dir: &Path) -> Option<ObjectId> {
    ObjectId::from_hex(read_state(state_dir, "original-commit").as_bytes()).ok()
}

/// The `rewritten` append `do_commit` (builtin/am.c:1720) and `am_skip`
/// (builtin/am.c:2134) share: one `<original> <replacement>` line per replayed
/// commit. `am_run`'s tail feeds the whole file to the `post-rewrite` hook, and
/// `git rebase` reads it to update refs and notes.
fn record_rewritten(state_dir: &Path, orig: ObjectId, new: ObjectId) -> Result<()> {
    let mut fp = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_dir.join("rewritten"))?;
    // git writes the two hexes and the newline in three separate `fprintf`s.
    write!(fp, "{} {}\n", orig.to_hex(), new.to_hex())?;
    Ok(())
}

/// `run_applypatch_msg_hook` (builtin/am.c:1478): the hook is handed the
/// `final-commit` path and may rewrite it in place, so the message is re-read
/// afterwards. A non-zero exit stops `am` with status 1.
fn run_applypatch_msg_hook(
    repo: &gix::Repository,
    state_dir: &Path,
    no_verify: bool,
    info: &mut CommitInfo,
) -> Result<bool> {
    if no_verify {
        return Ok(true);
    }
    let path = state_dir.join("final-commit");
    // Both the hook's argument and the diagnostic below are `am_path(state,
    // "final-commit")` (`builtin/am.c:495`, `:503`) — a `git_path()` string, which
    // `strbuf_cleanup_path()` has stripped of its leading `./` (`path.c:52-57`).
    // gitoxide hands back the git directory as `./.git` for a repository
    // discovered at the current directory, so the raw join carries that prefix.
    let shown = crate::setup::git_path_display(repo, &path);
    if !crate::hooks::run(repo, "applypatch-msg", &[&shown], None)? {
        return Ok(false);
    }
    match std::fs::read(&path) {
        Ok(msg) => info.msg = msg,
        Err(_) => {
            eprintln!("fatal: '{shown}' was deleted by the applypatch-msg hook");
            crate::hosted::exit(128);
        }
    }
    Ok(true)
}

/// `do_commit`: `write-tree`, then `commit-tree` with the mail's author, then
/// `update-ref HEAD` with the `am:` reflog line. `Some(code)` means git stops
/// here (`die`); `None` means the commit was recorded.
#[allow(clippy::too_many_arguments)]
fn do_commit(
    ctx: &Ctx,
    repo: &gix::Repository,
    state_dir: &Path,
    info: &CommitInfo,
    ld: &Loaded,
    no_verify: bool,
    // `--ignore-date` drops the mail's author date (the commit is dated now), and
    // `--committer-date-is-author-date` dates the committer by the author's.
    ignore_date: bool,
    committer_date_is_author_date: bool,
    // `state->sign_commit`, handed to `commit_tree_extended()`: `None` writes an
    // unsigned commit, a key (`""` for the default one) signs it.
    sign: Option<&str>,
) -> Result<Option<ExitCode>> {
    let quiet = ld.quiet;
    // `if (!state->no_verify && run_hooks("pre-applypatch")) exit(1);`
    // (builtin/am.c:1673) — the index is already staged, so a rejecting hook
    // stops before the commit object exists.
    if !no_verify && !crate::hooks::run(repo, "pre-applypatch", &[], None)? {
        return Ok(Some(ExitCode::from(1)));
    }
    // `write_index_as_tree()` (builtin/am.c:1677) runs first, and it writes the
    // index back with its cache-tree filled in — so even a commit that dies on
    // the ident below leaves that index behind.
    let tree = match capture(ctx.cmd("write-tree"))? {
        Some(t) => t,
        None => {
            // `write_index_as_tree()` takes the lock with `LOCK_DIE_ON_ERROR` (cache-tree.c:816),
            // which the child has reported; anything else is the caller's `die()`.
            if !crate::lock::index_lock_exists(repo) {
                eprintln!("fatal: git write-tree failed to write a tree");
            }
            return Ok(Some(ExitCode::from(128)));
        }
    };

    let parent = repo.head_id().ok().map(|id| id.detach());
    if parent.is_none() && !quiet {
        eprintln!("applying to an empty history");
    }

    // `fmt_ident(..., IDENT_STRICT)` (builtin/am.c:1691) refuses an empty author
    // name; our `commit-tree` would instead accept an empty gix signature, so
    // reproduce git's failure here rather than write a commit git would not.
    if info.author_name.trim().is_empty() {
        eprintln!(
            "fatal: empty ident name (for <{}>) not allowed",
            info.author_email.to_str_lossy()
        );
        return Ok(Some(ExitCode::from(128)));
    }

    let mut ct = ctx.cmd("commit-tree");
    ct.arg(&tree);
    if let Some(key) = sign {
        ct.arg(format!("-S{key}"));
    }
    if let Some(p) = &parent {
        ct.arg("-p").arg(p.to_hex().to_string());
    }
    // The two identity halves go into the environment as bytes: git hands
    // `fmt_ident()` the `mailinfo` header verbatim, and an environment variable
    // is a byte string on the platforms this runs on, so a Latin-1 author name
    // survives the hop to `commit-tree`.
    ct.env("GIT_AUTHOR_NAME", os_bytes(&info.author_name))
        .env("GIT_AUTHOR_EMAIL", os_bytes(&info.author_email));
    // ```c
    // author = fmt_ident(state->author_name, state->author_email, WANT_AUTHOR_IDENT,
    //                    state->ignore_date ? NULL : state->author_date, IDENT_STRICT);
    // if (state->committer_date_is_author_date)
    //         committer = fmt_ident(getenv("GIT_COMMITTER_NAME"), …,
    //                               state->ignore_date ? NULL : state->author_date, …);
    // ```
    //
    // A NULL *or empty* date argument makes `fmt_ident` fall back to
    // `ident_default_date()` — the wall clock. git reaches `fmt_ident` directly,
    // so `$GIT_AUTHOR_DATE` never enters into it; this port drives `commit-tree`,
    // which *does* read the environment, so the variable has to be cleared
    // explicitly. Both arms below matter: `--ignore-date` deliberately discards
    // the date, and a mail with no `Date:` header never had one, and in either
    // case the caller's ambient `GIT_AUTHOR_DATE` must not stand in for it.
    if !info.author_date.is_empty() && !ignore_date {
        ct.env("GIT_AUTHOR_DATE", os_bytes(&info.author_date));
        if committer_date_is_author_date {
            ct.env("GIT_COMMITTER_DATE", os_bytes(&info.author_date));
        }
    } else if committer_date_is_author_date {
        // Both idents fall back to `ident_default_date()`, which datestamps ONCE
        // per process and hands every ident the same string (ident.c) — so stock's
        // author and committer lines carry the same second even when the clock is
        // what named it. `commit-tree` reads the wall clock separately for each,
        // and the pair straddled a second boundary on the runner: the committer
        // came out one second after the author it was supposed to copy. One stamp,
        // into both.
        let now = gix::date::Time::now_local_or_utc().format_or_unix(gix::date::time::Format::Raw);
        ct.env("GIT_AUTHOR_DATE", &now);
        ct.env("GIT_COMMITTER_DATE", &now);
    } else {
        ct.env_remove("GIT_AUTHOR_DATE");
    }
    ct.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = ct
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to run commit-tree: {e}"))?;
    child
        .stdin
        .take()
        .expect("commit-tree stdin was piped")
        .write_all(&info.msg)?;
    let out = child
        .wait_with_output()
        .map_err(|e| anyhow::anyhow!("failed to run commit-tree: {e}"))?;
    if !out.status.success() {
        // commit-tree has already reported the reason. Exit 1 is its
        // `commit_tree()` failure — a signing error, whose `error()` it printed —
        // on which `do_commit()` dies (builtin/am.c:1704-1707); 128 was a `die()`
        // of its own (a bad author date, say) and has nothing more to add.
        if out.status.code() == Some(1) {
            eprintln!("fatal: failed to write commit object");
        }
        return Ok(Some(ExitCode::from(128)));
    }
    let commit = String::from_utf8_lossy(&out.stdout).trim().to_string();

    let reflog = std::env::var("GIT_REFLOG_ACTION").unwrap_or_else(|_| "am".to_string());
    // `ref_transaction_update(..., reflog_msg, ...)` takes the subject as the
    // bytes `mailinfo` produced — a Latin-1 `Subject:` lands raw in the reflog,
    // so the message is assembled as bytes rather than through a lossy decode.
    let mut reflog_msg: Vec<u8> = format!("{reflog}: ").into_bytes();
    reflog_msg.extend_from_slice(first_line(&info.msg));
    // `ref_transaction_update(..., HEAD, new, old, reflog_msg)`: git updates the
    // ref in-process, and the wording it stores is the mail's subject as
    // `mailinfo` produced it. This port cannot route those bytes through an
    // `update-ref` child — a subcommand's argv is `String`, so a Latin-1 subject
    // would have to be decoded lossily first — so the edit is made here, the way
    // `commit` makes its own.
    let updated = repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: BString::from(reflog_msg),
            },
            // `update-ref HEAD <new> <old>`: the parent is passed as the expected
            // old value whenever there is one, and an `am` onto an unborn branch
            // passes none.
            expected: match &parent {
                Some(p) => PreviousValue::MustExistAndMatch(Target::Object(*p)),
                None => PreviousValue::MustNotExist,
            },
            new: Target::Object(
                ObjectId::from_hex(commit.as_bytes())
                    .map_err(|e| anyhow::anyhow!("commit-tree wrote an unreadable id: {e}"))?,
            ),
        },
        name: full_name("HEAD")?,
        deref: true,
    });
    if let Err(e) = updated {
        let e = anyhow::Error::from(e);
        // `refs_update_ref(…, UPDATE_REFS_DIE_ON_ERR)` (builtin/am.c:1716-1718, refs.c:1579-1586).
        match crate::fatal::ref_update_refusal(&e) {
            Some(refusal) => crate::fatal::write_report("fatal: ", &format!("update_ref failed for ref 'HEAD': {refusal}")),
            None => eprintln!("error: {e}"),
        }
        return Ok(Some(ExitCode::from(128)));
    }

    // `if (state->rebasing) { … fprintf(fp, "%s %s\n", orig, commit); }`
    // (builtin/am.c:1720-1727). The assert is git's: a `--rebasing` session
    // always went through `parse_mail_rebase`, so `original-commit` exists.
    if ld.rebasing {
        if let Some(orig) = read_orig_commit(state_dir) {
            record_rewritten(state_dir, orig, oid_of(&commit)?)?;
        }
    }

    // `run_hooks("post-applypatch")` (builtin/am.c:1729) — advisory, its exit
    // status is discarded.
    let _ = crate::hooks::run(repo, "post-applypatch", &[], None);

    Ok(None)
}

/// `am_next`: forget the current patch's per-message state and advance `next`.
fn am_next(repo: &gix::Repository, state_dir: &Path, cur: &mut usize) -> Result<()> {
    let _ = std::fs::remove_file(state_dir.join("author-script"));
    let _ = std::fs::remove_file(state_dir.join("final-commit"));
    let _ = std::fs::remove_file(state_dir.join("original-commit"));
    // `refs_delete_ref(…, "REBASE_HEAD", NULL, REF_NO_DEREF)` (builtin/am.c:1132-1133), a ref
    // transaction whether or not there is one; its answer is dropped.
    let _ = crate::refstore::state_ref_delete(repo, "REBASE_HEAD", "");
    match repo.head_id().ok().map(|id| id.detach()) {
        Some(head) => write_text(state_dir, "abort-safety", &head.to_hex().to_string())?,
        None => write_text(state_dir, "abort-safety", "")?,
    }
    *cur += 1;
    write_text(state_dir, "next", &cur.to_string())?;
    Ok(())
}

/// `am_resolve`: commit the user's resolved index for the current patch (no
/// re-apply), then continue with the rest. `allow_empty` is `--allow-empty`.
fn am_resolve(
    repo: &gix::Repository,
    state_dir: &Path,
    cli: &Cli,
    allow_empty: bool,
) -> Result<ExitCode> {
    let ctx = Ctx::new(repo, state_dir)?;
    let info = match load_current(repo, state_dir, cli)? {
        Some(ci) => ci,
        None => return Ok(ExitCode::from(128)),
    };

    let ld = load_state(state_dir);
    let quiet = ld.quiet;
    if !quiet {
        say_subject("Applying: ", first_line(&info.msg));
    }

    let no_changes = index_has_no_changes(repo)?;
    let patch_empty = is_empty_or_missing(&state_dir.join("patch"));
    if no_changes {
        if allow_empty && patch_empty {
            println!("No changes - recorded it as an empty commit.");
        } else {
            println!(
                "No changes - did you forget to use 'git add'?\nIf there is nothing left to \
                 stage, chances are that something else\nalready introduced the same changes; \
                 you might want to skip this patch."
            );
            return die_user_resolve(repo, state_dir, cli);
        }
    }

    if has_unmerged(repo)? {
        println!(
            "You still have unmerged paths in your index.\nYou should 'git add' each file with \
             resolved conflicts to mark them as such.\nYou might run `git rm` on a file to \
             accept \"deleted by them\" for it."
        );
        return die_user_resolve(repo, state_dir, cli);
    }

    // `--continue` itself never prompts: `am_resolve()` commits the patch the
    // user just staged and then hands back to `am_run()`, which is where
    // `state->interactive` is consulted again — so a `-i --continue` asks about
    // the *next* patch and not about this one.
    // `repo_rerere(the_repository, 0)` immediately before `do_commit()`
    // (builtin/am.c:1982): the resolution the user just staged is recorded, so a
    // later patch that conflicts the same way replays it. The `0` is git's
    // "no override", i.e. `rerere.autoupdate` decides.
    super::rerere::repo_rerere(repo, None)?;

    if let Some(code) = do_commit(
        &ctx,
        repo,
        state_dir,
        &info,
        &ld,
        cli.no_verify,
        cli.ignore_date,
        cli.committer_date_is_author_date,
        sign_commit(repo, cli).as_deref(),
    )? {
        return Ok(code);
    }

    let mut cur = read_count(state_dir, "next")?;
    am_next(repo, state_dir, &mut cur)?;
    run_am_loop(repo, state_dir, cli, false)
}

/// `am_skip`: discard the current patch (reset the index/worktree to HEAD), then
/// continue with the rest.
fn am_skip(repo: &gix::Repository, state_dir: &Path, cli: &Cli) -> Result<ExitCode> {
    let ld = load_state(state_dir);
    let ctx = Ctx::new(repo, state_dir)?;
    am_rerere_clear(repo)?;
    // `clean_index(&head, &head)`: reset the index and worktree to HEAD,
    // discarding the failed patch's partial application (untracked files are
    // preserved). HEAD does not move, so nothing is written to its reflog.
    // `if (repo_get_oid(…, "HEAD", &head)) oidcpy(&head, the_hash_algo->empty_tree);`
    let head = repo
        .head_id()
        .map(|id| id.detach())
        .unwrap_or_else(|_| ObjectId::empty_tree(repo.object_hash()))
        .to_string();
    if !clean_index(repo, &ctx, &head, &head)? {
        report_clean_index_failure(repo);
        return Ok(ExitCode::from(128));
    }
    // `if (state->rebasing) { … fprintf(fp, "%s %s\n", orig_commit, head); }`
    // (builtin/am.c:2134): a skipped commit is rewritten *to the current HEAD*,
    // which is how `git rebase --skip` tells the `post-rewrite` hook the commit
    // was dropped rather than replaced.
    if ld.rebasing {
        if let (Some(orig), Some(head)) = (
            read_orig_commit(state_dir),
            repo.head_id().ok().map(|id| id.detach()),
        ) {
            record_rewritten(state_dir, orig, head)?;
        }
    }
    let mut cur = read_count(state_dir, "next")?;
    am_next(repo, state_dir, &mut cur)?;
    run_am_loop(repo, state_dir, cli, false)
}

/// `am_abort`: if it is safe, rewind the index/worktree and HEAD to `ORIG_HEAD`,
/// then destroy the session.
fn am_abort(repo: &gix::Repository, state_dir: &Path) -> Result<ExitCode> {
    if !safe_to_abort(repo, state_dir)? {
        std::fs::remove_dir_all(state_dir)?;
        return Ok(ExitCode::SUCCESS);
    }
    let ctx = Ctx::new(repo, state_dir)?;
    am_rerere_clear(repo)?;

    // ```c
    // curr_branch = refs_resolve_refdup(…, "HEAD", 0, &curr_head, NULL);
    // has_curr_head = curr_branch && !is_null_oid(&curr_head);
    // has_orig_head = !repo_get_oid(the_repository, "ORIG_HEAD", &orig_head);
    // if (clean_index(&curr_head, &orig_head))
    //         die(_("failed to clean index"));
    // if (has_orig_head)
    //         refs_update_ref(…, "am --abort", "HEAD", &orig_head,
    //                         has_curr_head ? &curr_head : NULL, 0,
    //                         UPDATE_REFS_DIE_ON_ERR);
    // ```
    //
    // (builtin/am.c:2185-2222.) Two things that are *not* `git reset --hard`,
    // which is what this used to delegate to:
    //
    //   * the reflog line is the literal `am --abort`, on `HEAD` **and** on the
    //     branch (`flags = 0`, so the update dereferences), not
    //     `reset: moving to ORIG_HEAD`;
    //   * `ORIG_HEAD` is only *read*. `reset --hard` rewrites it to the HEAD it
    //     is leaving, so aborting an `am` that had already applied a patch left
    //     `ORIG_HEAD` pointing at the half-applied tip instead of at the commit
    //     the session started from — the one thing `am --abort` exists to keep.
    //
    // [`clean_index`] is `clean_index()`'s index+worktree half alone, which is
    // why `--skip` already uses it.
    let orig_head = repo.rev_parse_single("ORIG_HEAD").ok().map(|id| id.detach());
    if let Some(orig_head) = orig_head {
        let curr_head = repo.head_id().ok().map(|id| id.detach());
        let head = curr_head
            .unwrap_or_else(|| ObjectId::empty_tree(repo.object_hash()))
            .to_string();
        if !clean_index(repo, &ctx, &head, &orig_head.to_string())? {
            report_clean_index_failure(repo);
            return Ok(ExitCode::from(128));
        }
        repo.edit_reference(RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: "am --abort".into(),
                },
                expected: match curr_head {
                    Some(old) => PreviousValue::MustExistAndMatch(Target::Object(old)),
                    None => PreviousValue::Any,
                },
                new: Target::Object(orig_head),
            },
            name: full_name("HEAD")?,
            deref: true,
        })?;
    }
    // The no-ORIG_HEAD case (aborting an am started on an unborn branch) would
    // delete the current branch ref; that is left to the user rather than guessed.
    std::fs::remove_dir_all(state_dir)?;
    Ok(ExitCode::SUCCESS)
}

/// `safe_to_abort`: refuse to rewind when the previous failure was a dirty index
/// or when HEAD has moved since.
fn safe_to_abort(repo: &gix::Repository, state_dir: &Path) -> Result<bool> {
    if state_dir.join("dirtyindex").exists() {
        return Ok(false);
    }
    let abort_safety = read_state(state_dir, "abort-safety");
    let head = repo
        .head_id()
        .ok()
        .map(|id| id.detach().to_hex().to_string())
        .unwrap_or_default();
    if head == abort_safety {
        return Ok(true);
    }
    eprintln!(
        "warning: You seem to have moved HEAD since the last 'am' failure.\nNot rewinding to \
         ORIG_HEAD"
    );
    Ok(false)
}

/// `am_rerere_clear`: drop rerere's in-progress resolution metadata.
fn am_rerere_clear(repo: &gix::Repository) -> Result<()> {
    let merge_rr = repo.git_dir().join("MERGE_RR");
    if merge_rr.exists() {
        std::fs::remove_file(&merge_rr)?;
    }
    Ok(())
}

/// `die_user_resolve`: the `advise_if_enabled(ADVICE_MERGE_CONFLICT, ...)` hint
/// block (stderr, `hint:`-prefixed), then exit 128. The `--allow-empty` line is
/// gated on `advice.amWorkDir` plus an empty patch with no staged changes.
fn die_user_resolve(repo: &gix::Repository, state_dir: &Path, cli: &Cli) -> Result<ExitCode> {
    // `if (state->resolvemsg) advise_if_enabled(ADVICE_MERGE_CONFLICT, "%s",
    // state->resolvemsg);` — the caller's text *replaces* the whole block, hints
    // and all. This is how `git rebase --apply` gets `git rebase --continue`
    // wording out of a failed `git am`.
    if let Some(msg) = &cli.resolvemsg {
        crate::advice::Advice::MergeConflict.advise_in(repo, msg);
        return Ok(ExitCode::from(128));
    }
    // `die_user_resolve()` builds one `strbuf` and hands it to a single
    // `advise_if_enabled(ADVICE_MERGE_CONFLICT, "%s", sb.buf)` (builtin/am.c:1179),
    // so the `Disable this message with …` trailer is decided once, for the whole
    // block, and only while `advice.mergeConflict` is unconfigured. The
    // `--allow-empty` line inside is the one part gated on `advice.amWorkDir`
    // (builtin/am.c:1172-1175).
    let cmdline = if cli.interactive { "git am -i" } else { "git am" };
    let mut sb = String::new();
    sb.push_str(&format!(
        "When you have resolved this problem, run \"{cmdline} --continue\".\n"
    ));
    sb.push_str(&format!(
        "If you prefer to skip this patch, run \"{cmdline} --skip\" instead.\n"
    ));
    let patch_empty = is_empty_or_missing(&state_dir.join("patch"));
    if crate::advice::enabled("amWorkDir") && patch_empty && index_has_no_changes(repo)? {
        sb.push_str(&format!(
            "To record the empty patch as an empty commit, run \"{cmdline} --allow-empty\".\n"
        ));
    }
    sb.push_str(&format!(
        "To restore the original branch and stop patching, run \"{cmdline} --abort\"."
    ));
    crate::advice::Advice::MergeConflict.advise_in(repo, &sb);
    Ok(ExitCode::from(128))
}

/// Port of `am_append_signoff()` (builtin/am.c:1189-1196): the raw message
/// bytes go into a strbuf, so a non-UTF-8 body keeps its bytes, and the flag is
/// 0, so a sign-off that is not the last trailer is added again.
fn am_append_signoff(repo: &gix::Repository, msg: &mut Vec<u8>) -> Result<()> {
    let sig = repo
        .committer()
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("unable to auto-detect email address"))?;
    let ident = format!("{} <{}>", sig.name, sig.email);
    super::commit::append_signoff_bytes(msg, ident.as_bytes(), 0, false);
    Ok(())
}

/// `am_load`'s `read_am_author_script`/`read_commit_msg` plus
/// `validate_resume_state`: read the current patch's message and authorship back
/// from the state directory. `None` means git died (`cannot resume: … does not
/// exist.`) and the message has been printed.
fn load_current(repo: &gix::Repository, state_dir: &Path, cli: &Cli) -> Result<Option<CommitInfo>> {
    let msg = match std::fs::read(state_dir.join("final-commit")) {
        // `if (state.signoff == SIGNOFF_EXPLICIT) am_append_signoff(&state);`
        // (builtin/am.c:2489-2490): a `--signoff` typed on the resuming command
        // signs the loaded message in memory; `final-commit` keeps its bytes.
        Ok(mut m) => {
            if cli.signoff == Some(true) {
                am_append_signoff(repo, &mut m)?;
            }
            m
        }
        Err(_) => {
            eprintln!(
                "fatal: cannot resume: {} does not exist.",
                display_dir(repo, &state_dir.join("final-commit"))
            );
            return Ok(None);
        }
    };

    let (mut name, mut email, mut date): (Option<BString>, Option<BString>, Option<BString>) =
        (None, None, None);
    // Read as bytes: an `author-script` written for a Latin-1 mail is not valid
    // UTF-8, and `read_to_string` would refuse the whole file and turn a
    // resumable session into `cannot resume`.
    if let Ok(script) = std::fs::read(state_dir.join("author-script")) {
        for line in script.split(|&b| b == b'\n') {
            if let Some(v) = line.strip_prefix(b"GIT_AUTHOR_NAME=") {
                name = Some(sq_dequote_bytes(v).into());
            } else if let Some(v) = line.strip_prefix(b"GIT_AUTHOR_EMAIL=") {
                email = Some(sq_dequote_bytes(v).into());
            } else if let Some(v) = line.strip_prefix(b"GIT_AUTHOR_DATE=") {
                date = Some(sq_dequote_bytes(v).into());
            }
        }
    }
    match (name, email, date) {
        (Some(author_name), Some(author_email), Some(author_date)) => Ok(Some(CommitInfo {
            msg,
            author_name,
            author_email,
            author_date,
        })),
        _ => {
            eprintln!(
                "fatal: cannot resume: {} does not exist.",
                display_dir(repo, &state_dir.join("author-script"))
            );
            Ok(None)
        }
    }
}

/// `write_author_script`: the sq-quoted `GIT_AUTHOR_*` lines a resume reads back.
fn write_author_script(state_dir: &Path, info: &CommitInfo) -> Result<()> {
    let mut body: Vec<u8> = Vec::new();
    for (key, value) in [
        (&b"GIT_AUTHOR_NAME="[..], &info.author_name),
        (&b"GIT_AUTHOR_EMAIL="[..], &info.author_email),
        (&b"GIT_AUTHOR_DATE="[..], &info.author_date),
    ] {
        body.extend_from_slice(key);
        body.extend_from_slice(&sq_quote_one(value));
        body.push(b'\n');
    }
    std::fs::write(state_dir.join("author-script"), body)?;
    Ok(())
}

/// `sq_quote_buf`: wrap in single quotes, escaping embedded quotes as `'\''`.
fn sq_quote_one(s: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in s {
        if b == b'\'' {
            out.extend_from_slice(br"'\''");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}

/// [`sq_dequote`] over raw bytes, joined the way its one `am` caller joins the
/// tokens it returns. The `author-script` an `am` session writes can carry a
/// Latin-1 author name, which never round-trips through a `str`.
fn sq_dequote_bytes(s: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        while i < s.len() && s[i] == b' ' {
            i += 1;
        }
        while i < s.len() && s[i] != b' ' {
            match s[i] {
                b'\'' => {
                    i += 1;
                    while i < s.len() && s[i] != b'\'' {
                        out.push(s[i]);
                        i += 1;
                    }
                    if i < s.len() {
                        i += 1; // closing quote
                    }
                }
                b'\\' => {
                    // `'\''` emits a backslash-escaped quote between two quoted runs.
                    i += 1;
                    if i < s.len() {
                        out.push(s[i]);
                        i += 1;
                    }
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
    }
    out
}

/// A byte string as an `OsStr`, for the `GIT_AUTHOR_*` variables `do_commit`
/// hands `commit-tree`: the values are mail headers, not text, and must reach
/// the child exactly as they arrived.
fn os_bytes(s: &BString) -> &std::ffi::OsStr {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(s)
}

/// `sq_dequote`: inverse of `sq_quote` over one or more space-separated tokens.
///
/// Shared with `bisect replay`, whose `BISECT_LOG` records the `start` operands
/// sq-quoted and hands them back through `sq_dequote_to_strvec()`.
pub(super) fn sq_dequote(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i] == b' ' {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let mut tok: Vec<u8> = Vec::new();
        while i < b.len() && b[i] != b' ' {
            match b[i] {
                b'\'' => {
                    i += 1;
                    while i < b.len() && b[i] != b'\'' {
                        tok.push(b[i]);
                        i += 1;
                    }
                    if i < b.len() {
                        i += 1; // closing quote
                    }
                }
                b'\\' => {
                    // `'\''` emits a backslash-escaped quote between two quoted runs.
                    i += 1;
                    if i < b.len() {
                        tok.push(b[i]);
                        i += 1;
                    }
                }
                c => {
                    tok.push(c);
                    i += 1;
                }
            }
        }
        out.push(String::from_utf8_lossy(&tok).into_owned());
    }
    out
}

/// The first line of a commit message, for git's `%.*s`/`linelen` echoes.
fn first_line(msg: &[u8]) -> &[u8] {
    let end = msg.iter().position(|&b| b == b'\n').unwrap_or(msg.len());
    &msg[..end]
}

/// `printf(_("<prefix>%.*s\n"), linelen(state->msg), state->msg)` — the subject
/// goes to stdout as the bytes `mailinfo` produced, whatever they are.
///
/// A mail whose `Subject:` is raw 8-bit in a non-UTF-8 charset stays raw:
/// `decode_header()` only re-codes RFC 2047 encoded words, so git prints
/// `Applying: caf\xe9 change` byte for byte. Rendering it through
/// `String::from_utf8_lossy` instead would print U+FFFD and lose the byte.
/// A `%s` conversion stops at the first NUL, precision or not, so a subject carrying one is
/// printed up to it.
fn say_subject(prefix: &str, subject: &[u8]) {
    let subject = subject.split(|b| *b == 0).next().unwrap_or_default();
    let mut line = Vec::with_capacity(prefix.len() + subject.len() + 1);
    line.extend_from_slice(prefix.as_bytes());
    line.extend_from_slice(subject);
    line.push(b'\n');
    crate::cstdio::write_bytes(&line);
}

/// `is_empty_or_missing_file`: true when the file is absent or zero-length.
fn is_empty_or_missing(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.len() == 0).unwrap_or(true)
}

/// `!repo_index_has_changes(...)`: the index matches HEAD (no staged changes).
fn index_has_no_changes(repo: &gix::Repository) -> Result<bool> {
    let index = repo.index_or_empty()?;
    Ok(dirty_paths(repo, &index)?.is_empty())
}

/// `unmerged_index(...)`: any entry at a nonzero stage.
fn has_unmerged(repo: &gix::Repository) -> Result<bool> {
    let index = repo.index_or_empty()?;
    Ok(index.entries().iter().any(|e| e.stage_raw() != 0))
}

/// `die(_("failed to clean index"))`, unless the index lock is held: `fast_forward_to()` and
/// `merge_tree()` take it with `LOCK_DIE_ON_ERROR` (builtin/am.c:2006, :2046), and the child that
/// stands in for them has said so.
fn report_clean_index_failure(repo: &gix::Repository) {
    if !crate::lock::index_lock_exists(repo) {
        eprintln!("fatal: failed to clean index");
    }
}

/// `clean_index(head, remote)` (builtin/am.c:2071-2107): bring the index and
/// worktree from `head` to `remote` without touching what the two trees agree on,
/// **moving no ref**. Returns success; the caller dies with `failed to clean index`.
///
/// git does it in four unpack steps, each a plumbing child here:
///
/// ```c
/// repo_read_index_unmerged(the_repository);
/// if (fast_forward_to(head_tree, head_tree, 1))          // read-tree -u --reset H H
///         return -1;
/// if (write_index_as_tree(&index, …))                    // write-tree
///         return -1;
/// if (fast_forward_to(index_tree, remote_tree, 0))       // read-tree -u -m T R
///         return -1;
/// if (merge_tree(remote_tree))                           // read-tree -m R
///         return -1;
/// remove_branch_state(the_repository, 0);
/// ```
///
/// The middle step is observable: the index — still carrying whatever the
/// failed patch staged — is written out as tree objects before it is unwound,
/// so `am --skip`/`--abort` after a `pre-applypatch` refusal leave that tree in
/// the object store. A single `read-tree -u --reset <remote>` reached the same
/// index and worktree but wrote no tree.
///
/// `fast_forward_to(…, 1)` resets with `UNPACK_RESET_PROTECT_UNTRACKED` where
/// `read-tree --reset` overwrites untracked files. They part only where the
/// index lacks a path both trees hold and an untracked file sits there.
fn clean_index(repo: &gix::Repository, ctx: &Ctx, head: &str, remote: &str) -> Result<bool> {
    let run = |args: &[&str]| -> Result<bool> {
        Ok(ctx
            .cmd("read-tree")
            .args(args)
            .status()
            .map_err(|e| anyhow::anyhow!("failed to run read-tree: {e}"))?
            .success())
    };
    if !run(&["-u", "--reset", head, head])? {
        return Ok(false);
    }
    let Some(index_tree) = capture(ctx.cmd("write-tree"))? else {
        return Ok(false);
    };
    if !run(&["-u", "-m", &index_tree, remote])? {
        return Ok(false);
    }
    if !run(&["-m", remote])? {
        return Ok(false);
    }
    // `clean_index()` ends in `remove_branch_state(the_repository, 0)`, which is
    // `remove_merge_branch_state()` plus `SQUASH_MSG` (branch.c:803-829). Without
    // it the `AUTO_MERGE` the three-way fallback recorded for the conflict being
    // discarded survives the skip, and `git diff AUTO_MERGE` then reports against
    // a merge that no longer exists. Its last step is `save_autostash_ref(r,
    // "MERGE_AUTOSTASH")` (branch.c:871).
    super::reset::remove_branch_state(repo, false)?;
    Ok(true)
}

/// Run a child capturing stdout (stderr inherited), returning the trimmed output
/// or `None` on a nonzero exit.
fn capture(mut cmd: Command) -> Result<Option<String>> {
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run child: {e}"))?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

/// Read one of the numeric state files (`next`, `last`).
fn read_count(state_dir: &Path, name: &str) -> Result<usize> {
    let raw = std::fs::read_to_string(state_dir.join(name))?;
    Ok(raw.trim().parse::<usize>()?)
}

/// `repo_index_has_changes()`: the paths where the index differs from `HEAD`,
/// in index (byte-sorted) order. Unmerged paths always count as differing.
fn dirty_paths(repo: &gix::Repository, state: &gix::index::State) -> Result<Vec<BString>> {
    let Some(tree) = repo.head_tree_id().ok().map(|id| id.detach()) else {
        // Without a HEAD to compare against git lists every cached path.
        let mut all: BTreeSet<BString> = BTreeSet::new();
        for e in state.entries() {
            all.insert(e.path(state).to_owned());
        }
        return Ok(all.into_iter().collect());
    };

    let base = repo.index_from_tree(&tree)?;
    let backing = base.path_backing();
    let mut want: BTreeMap<BString, (u32, ObjectId)> = base
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.mode.bits(), e.id)))
        .collect();

    let mut changed: BTreeSet<BString> = BTreeSet::new();
    for e in state.entries() {
        let path = e.path(state).to_owned();
        if e.stage_raw() != 0 {
            want.remove(&path);
            changed.insert(path);
            continue;
        }
        match want.remove(&path) {
            Some((mode, id)) if mode == e.mode.bits() && id == e.id => {}
            _ => {
                changed.insert(path);
            }
        }
    }
    // Whatever HEAD still holds that the index does not is a deletion.
    changed.extend(want.into_keys());
    Ok(changed.into_iter().collect())
}

// ---------------------------------------------------------------------------
// show_patch
// ---------------------------------------------------------------------------

fn show_patch(repo: &gix::Repository, state_dir: &Path, sub: Sub) -> Result<ExitCode> {
    // `if (!is_null_oid(&state->orig_commit)) { run "show <oid> --"; }`
    // (builtin/am.c:2229). A `--rebasing` session shows the *original commit*,
    // not the regenerated patch, and it ignores the raw/diff distinction.
    if let Some(oid) = read_orig_commit(state_dir) {
        let ctx = Ctx::new(repo, state_dir)?;
        crate::cstdio::before_spawn();
        let ok = ctx
            .cmd("show")
            .arg(oid.to_hex().to_string())
            .arg("--")
            .status()
            .map_err(|e| anyhow::anyhow!("failed to run show: {e}"))?
            .success();
        return Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    let path = match sub {
        // `msgnum()`: the zero-padded number held in `next`.
        Sub::Raw => state_dir.join(format!("{:04}", current_patch_number(state_dir)?)),
        Sub::Diff => state_dir.join("patch"),
    };
    match std::fs::read(&path) {
        Ok(bytes) => {
            std::io::stdout().write_all(&bytes)?;
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            eprintln!("fatal: failed to read '{}': {e}", path.display());
            Ok(ExitCode::from(128))
        }
    }
}

/// `msgnum()` reads `next`, the 1-based index of the patch being applied.
fn current_patch_number(state_dir: &Path) -> Result<usize> {
    read_count(state_dir, "next")
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn read_stdin() -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    std::io::stdin().read_to_end(&mut buf)?;
    Ok(buf)
}

/// `write_state_text()`, which is `write_file()` and therefore terminates a
/// non-empty body with a newline and writes an empty body as an empty file.
fn write_text(dir: &Path, name: &str, body: &str) -> Result<()> {
    let mut out = body.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    std::fs::write(dir.join(name), out)?;
    Ok(())
}

fn write_bool(dir: &Path, name: &str, v: bool) -> Result<()> {
    write_text(dir, name, if v { "t" } else { "f" })
}

/// `sq_quote_argv()`: each element single-quoted and prefixed with a space.
fn sq_quote_argv(argv: &[String]) -> String {
    let mut out = String::new();
    for a in argv {
        out.push_str(" '");
        out.push_str(&a.replace('\'', r"'\''"));
        out.push('\'');
    }
    out
}

fn full_name(name: &str) -> Result<FullName> {
    name.try_into()
        .map_err(|e| anyhow::anyhow!("invalid ref name {name}: {e}"))
}

/// Render the state directory the way git names it in diagnostics: relative to
/// the worktree root (`.git/rebase-apply`) when it lives inside it, else absolute.
fn display_dir(repo: &gix::Repository, dir: &Path) -> String {
    repo.workdir()
        .and_then(|w| dir.strip_prefix(w).ok())
        .unwrap_or(dir)
        .display()
        .to_string()
}

/// git renders `errno` with `strerror`, which has no `(os error N)` suffix.
fn errno_msg(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(at) => s[..at].to_string(),
        None => s,
    }
}
