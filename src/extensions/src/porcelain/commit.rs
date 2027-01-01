use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::process::ExitCode;

/// `parse_options` rejecting an option: `error: <message>` and the usage table on
/// stderr, exit 129. Distinct from a `die()` — different stream shape, different
/// code — so it goes out here and unwinds carrying only the code.
fn usage_error(msg: String) -> anyhow::Error {
    eprintln!("error: {msg}");
    eprint!("{USAGE}");
    anyhow::Error::new(crate::fatal::Silent(129))
}

/// `usage_with_options()` rendering of `builtin/commit.c`'s option table,
/// verbatim. `parse_options` writes it after an `error:` line for an unknown
/// option or a malformed value (exit 129), and to stdout for `-h` (exit 0).
pub(super) const USAGE: &str = r"usage: git commit [-a | --interactive | --patch] [-s] [-v] [-u[<mode>]] [--amend]
                  [--dry-run] [(-c | -C | --squash) <commit> | --fixup [(amend|reword):]<commit>]
                  [-F <file> | -m <msg>] [--reset-author] [--allow-empty]
                  [--allow-empty-message] [--no-verify] [-e] [--author=<author>]
                  [--date=<date>] [--cleanup=<mode>] [--[no-]status]
                  [-i | -o] [--pathspec-from-file=<file> [--pathspec-file-nul]]
                  [(--trailer <token>[(=|:)<value>])...] [-S[<keyid>]]
                  [--] [<pathspec>...]

    -q, --[no-]quiet      suppress summary after successful commit
    -v, --[no-]verbose    show diff in commit message template

Commit message options
    -F, --[no-]file <file>
                          read message from file
    --[no-]author <author>
                          override author for commit
    --[no-]date <date>    override date for commit
    -m, --[no-]message <message>
                          commit message
    -c, --[no-]reedit-message <commit>
                          reuse and edit message from specified commit
    -C, --[no-]reuse-message <commit>
                          reuse message from specified commit
    --[no-]fixup [(amend|reword):]commit
                          use autosquash formatted message to fixup or amend/reword specified commit
    --[no-]squash <commit>
                          use autosquash formatted message to squash specified commit
    --[no-]reset-author   the commit is authored by me now (used with -C/-c/--amend)
    --[no-]trailer <trailer>
                          add custom trailer(s)
    -s, --[no-]signoff    add a Signed-off-by trailer
    -t, --[no-]template <file>
                          use specified template file
    -e, --[no-]edit       force edit of commit
    --[no-]cleanup <mode> how to strip spaces and #comments from message
    --[no-]status         include status in commit message template
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG sign commit

Commit contents options
    -a, --[no-]all        commit all changed files
    -i, --[no-]include    add specified files to index for commit
    --[no-]interactive    interactively add files
    -p, --[no-]patch      interactively add changes
    -U, --unified <n>     generate diffs with <n> lines context
    --inter-hunk-context <n>
                          show context between diff hunks up to the specified number of lines
    -o, --[no-]only       commit only specified files
    -n, --no-verify       bypass pre-commit and commit-msg hooks
    --verify              opposite of --no-verify
    --[no-]dry-run        show what would be committed
    --[no-]short          show status concisely
    --[no-]branch         show branch information
    --[no-]ahead-behind   compute full ahead/behind values
    --[no-]porcelain      machine-readable output
    --[no-]long           show status in long format (default)
    -z, --[no-]null       terminate entries with NUL
    --[no-]amend          amend previous commit
    --no-post-rewrite     bypass post-rewrite hook
    --post-rewrite        opposite of --no-post-rewrite
    -u, --[no-]untracked-files[=<mode>]
                          show untracked files, optional modes: all, normal, no. (Default: all)
    --[no-]pathspec-from-file <file>
                          read pathspec from file
    --[no-]pathspec-file-nul
                          with --pathspec-from-file, pathspec elements are separated with NUL character

";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]allow-empty`, `--[no-]allow-empty-message`.
/// Captured byte-for-byte from stock git 2.55.0's `git commit --help-all`.
pub(super) const USAGE_ALL: &str = r#"usage: git commit [-a | --interactive | --patch] [-s] [-v] [-u[<mode>]] [--amend]
                  [--dry-run] [(-c | -C | --squash) <commit> | --fixup [(amend|reword):]<commit>]
                  [-F <file> | -m <msg>] [--reset-author] [--allow-empty]
                  [--allow-empty-message] [--no-verify] [-e] [--author=<author>]
                  [--date=<date>] [--cleanup=<mode>] [--[no-]status]
                  [-i | -o] [--pathspec-from-file=<file> [--pathspec-file-nul]]
                  [(--trailer <token>[(=|:)<value>])...] [-S[<keyid>]]
                  [--] [<pathspec>...]

    -q, --[no-]quiet      suppress summary after successful commit
    -v, --[no-]verbose    show diff in commit message template

Commit message options
    -F, --[no-]file <file>
                          read message from file
    --[no-]author <author>
                          override author for commit
    --[no-]date <date>    override date for commit
    -m, --[no-]message <message>
                          commit message
    -c, --[no-]reedit-message <commit>
                          reuse and edit message from specified commit
    -C, --[no-]reuse-message <commit>
                          reuse message from specified commit
    --[no-]fixup [(amend|reword):]commit
                          use autosquash formatted message to fixup or amend/reword specified commit
    --[no-]squash <commit>
                          use autosquash formatted message to squash specified commit
    --[no-]reset-author   the commit is authored by me now (used with -C/-c/--amend)
    --[no-]trailer <trailer>
                          add custom trailer(s)
    -s, --[no-]signoff    add a Signed-off-by trailer
    -t, --[no-]template <file>
                          use specified template file
    -e, --[no-]edit       force edit of commit
    --[no-]cleanup <mode> how to strip spaces and #comments from message
    --[no-]status         include status in commit message template
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG sign commit

Commit contents options
    -a, --[no-]all        commit all changed files
    -i, --[no-]include    add specified files to index for commit
    --[no-]interactive    interactively add files
    -p, --[no-]patch      interactively add changes
    -U, --unified <n>     generate diffs with <n> lines context
    --inter-hunk-context <n>
                          show context between diff hunks up to the specified number of lines
    -o, --[no-]only       commit only specified files
    -n, --no-verify       bypass pre-commit and commit-msg hooks
    --verify              opposite of --no-verify
    --[no-]dry-run        show what would be committed
    --[no-]short          show status concisely
    --[no-]branch         show branch information
    --[no-]ahead-behind   compute full ahead/behind values
    --[no-]porcelain      machine-readable output
    --[no-]long           show status in long format (default)
    -z, --[no-]null       terminate entries with NUL
    --[no-]amend          amend previous commit
    --no-post-rewrite     bypass post-rewrite hook
    --post-rewrite        opposite of --no-post-rewrite
    -u, --[no-]untracked-files[=<mode>]
                          show untracked files, optional modes: all, normal, no. (Default: all)
    --[no-]pathspec-from-file <file>
                          read pathspec from file
    --[no-]pathspec-file-nul
                          with --pathspec-from-file, pathspec elements are separated with NUL character
    --[no-]allow-empty    ok to record an empty change
    --[no-]allow-empty-message
                          ok to record a change with an empty message

"#;

use gix::bstr::{BString, ByteSlice};
use gix::index::entry::{Flags, Mode, Stage, Stat};
use gix::objs::tree::EntryMode;

use super::interpret_trailers::TrailerConfig;
use super::{Arg, LongOpt};

/// `builtin_commit_options[]`'s short options, the same table read a character
/// at a time: `-m`, `-F`, `-C`, `-c`, `-t` and the `OPT_DIFF_UNIFIED` `-U`
/// require a value, while `-u`/`--untracked-files` and `-S`/`--gpg-sign` are
/// `PARSE_OPT_OPTARG` and take only an *attached* one.
const SHORT_OPTS: crate::parseopt::Shorts<'static> =
    crate::parseopt::Shorts { flags: "aqnsveoizph", values: "mFCctU", optargs: "uS", number: false };

/// `cmd_commit()`'s `struct option builtin_commit_options[]` (builtin/commit.c),
/// in table order, as [`super::resolve_long`] reads it.
///
/// `--unified` and `--inter-hunk-context` come from `OPT_DIFF_UNIFIED` /
/// `OPT_DIFF_INTERHUNK_CONTEXT`, both `PARSE_OPT_NONEG`; `no-verify` and
/// `no-post-rewrite` are entries spelled with their own `no-`, which parse-options
/// reads as the *unset* sense of `verify` / `post-rewrite`.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "verbose",                     neg: true,  arg: Arg::None },
    LongOpt { name: "file",                        neg: true,  arg: Arg::Required },
    LongOpt { name: "author",                      neg: true,  arg: Arg::Required },
    LongOpt { name: "date",                        neg: true,  arg: Arg::Required },
    LongOpt { name: "message",                     neg: true,  arg: Arg::Required },
    LongOpt { name: "reedit-message",              neg: true,  arg: Arg::Required },
    LongOpt { name: "reuse-message",               neg: true,  arg: Arg::Required },
    LongOpt { name: "fixup",                       neg: true,  arg: Arg::Required },
    LongOpt { name: "squash",                      neg: true,  arg: Arg::Required },
    LongOpt { name: "reset-author",                neg: true,  arg: Arg::None },
    LongOpt { name: "trailer",                     neg: true,  arg: Arg::Required },
    LongOpt { name: "signoff",                     neg: true,  arg: Arg::None },
    LongOpt { name: "template",                    neg: true,  arg: Arg::Required },
    LongOpt { name: "edit",                        neg: true,  arg: Arg::None },
    LongOpt { name: "cleanup",                     neg: true,  arg: Arg::Required },
    LongOpt { name: "status",                      neg: true,  arg: Arg::None },
    LongOpt { name: "gpg-sign",                    neg: true,  arg: Arg::Optional },
    LongOpt { name: "all",                         neg: true,  arg: Arg::None },
    LongOpt { name: "include",                     neg: true,  arg: Arg::None },
    LongOpt { name: "interactive",                 neg: true,  arg: Arg::None },
    LongOpt { name: "patch",                       neg: true,  arg: Arg::None },
    LongOpt { name: "unified",                     neg: false, arg: Arg::Required },
    LongOpt { name: "inter-hunk-context",          neg: false, arg: Arg::Required },
    LongOpt { name: "only",                        neg: true,  arg: Arg::None },
    LongOpt { name: "no-verify",                   neg: true,  arg: Arg::None },
    LongOpt { name: "dry-run",                     neg: true,  arg: Arg::None },
    LongOpt { name: "short",                       neg: true,  arg: Arg::None },
    LongOpt { name: "branch",                      neg: true,  arg: Arg::None },
    LongOpt { name: "ahead-behind",                neg: true,  arg: Arg::None },
    LongOpt { name: "porcelain",                   neg: true,  arg: Arg::None },
    LongOpt { name: "long",                        neg: true,  arg: Arg::None },
    LongOpt { name: "null",                        neg: true,  arg: Arg::None },
    LongOpt { name: "amend",                       neg: true,  arg: Arg::None },
    LongOpt { name: "no-post-rewrite",             neg: true,  arg: Arg::None },
    LongOpt { name: "untracked-files",             neg: true,  arg: Arg::Optional },
    LongOpt { name: "pathspec-from-file",          neg: true,  arg: Arg::Required },
    LongOpt { name: "pathspec-file-nul",           neg: true,  arg: Arg::None },
    LongOpt { name: "allow-empty",                 neg: true,  arg: Arg::None },
    LongOpt { name: "allow-empty-message",         neg: true,  arg: Arg::None },
];
use gix::prelude::ObjectIdExt;
use gix::ObjectId;
use crate::sequencer::read_state_oid;

/// git's `status_format` for `git commit`'s report (builtin/commit.c). `None` is
/// the unset default and the only value that still records a commit; every other
/// value implies `--dry-run`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusFormat {
    /// Unset — commit for real unless `--dry-run` was given.
    None,
    /// `--long` — git's default report shape.
    Long,
    /// `-s`/`--short`.
    Short,
    /// `--porcelain` (v1; commit's `--porcelain` takes no version).
    Porcelain,
}

/// git's `sign_commit` pointer as a tri-state: unspecified (so `commit.gpgSign`
/// decides), explicitly off (`--no-gpg-sign`), or on with an optional key id.
enum GpgSign {
    /// No `-S`/`--no-gpg-sign` on the command line.
    Unset,
    /// `--no-gpg-sign`, which also overrides `commit.gpgSign`.
    Off,
    /// `-S` / `-S<keyid>` / `--gpg-sign=<keyid>`.
    On(Option<String>),
}

/// `sign_buffer()`'s backend for this repository, with `-S<keyid>` folded in.
///
/// The whole `gpg.format` table lives in [`crate::gitsig::Signer`] — `openpgp`
/// signs with `gpg.program` / `gpg.openpgp.program` (default `gpg`), `x509` with
/// `gpg.x509.program` (default `gpgsm`, which `gpg.program` does *not* override),
/// and `ssh` with `gpg.ssh.program` (default `ssh-keygen`) through an entirely
/// different argument vector that leaves an `SSH SIGNATURE` block rather than an
/// armored PGP one. Resolving only `gpg.program` here, as this used to, meant
/// `git commit -S` under `gpg.format = ssh` ran `gpg -bsa` against an ssh *public
/// key* and died with `gpg: skipped …: No secret key`.
///
/// `sign_buffer(…, signing_key, SIGN_BUFFER_USE_DEFAULT_KEY)` (gpg-interface.c:977)
/// uses the caller's key when it is non-empty and falls back to `get_signing_key()`
/// otherwise, which is exactly what overwriting `key` here expresses: `-S<keyid>`
/// wins over `user.signingKey`, and neither leaves the format's own default in
/// charge.
fn resolve_signer(repo: &gix::Repository, key: Option<String>) -> crate::gitsig::Signer {
    let mut signer = crate::gitsig::Signer::resolve(repo);
    if let Some(key) = key.filter(|k| !k.is_empty()) {
        signer.key = Some(key);
    }
    signer
}

/// `opts->gpg_sign` as a signing backend, for the sequencer's in-process commit.
///
/// `try_to_commit()` hands the field straight to `commit_tree_extended()`
/// (sequencer.c:1685), whose `sign_commit` parameter is NULL-or-key with exactly
/// the same three states: absent means do not sign, empty means sign with
/// `get_signing_key()`'s choice, and a key names one.
pub(crate) fn sequencer_signer(
    repo: &gix::Repository,
    gpg_sign: Option<&str>,
) -> Option<crate::gitsig::Signer> {
    gpg_sign.map(|key| resolve_signer(repo, Some(key.to_string())))
}

/// Everything `dry_run_commit()` needs: the report shape plus which index the
/// report is taken against (`-a`, `-i`/`--include`, or a pathspec-limited commit).
struct DryRun {
    /// The resolved `status_format`.
    format: StatusFormat,
    /// `-z`/`--null`.
    null_term: bool,
    /// `-b`/`--branch`, unset when the config default should apply.
    branch_header: Option<bool>,
    /// `--[no-]ahead-behind`, unset when the config default should apply.
    ahead_behind: Option<bool>,
    /// The raw `-u`/`--untracked-files` argument, validated by the status engine.
    untracked: Option<String>,
    /// `-a`/`--all`.
    all: bool,
    /// `-i`/`--include`.
    include: bool,
    /// The pathspecs, if any.
    pathspecs: Vec<String>,
    /// `--amend`, which points the report at `HEAD^1` instead of `HEAD`
    /// (builtin/commit.c:571-574).
    amend: bool,
    /// `-v`/`--verbose`, which `run_status()` forwards as `s->verbose`
    /// (builtin/commit.c:575) so the report ends with the staged patch. A count,
    /// because `OPT__VERBOSE` is `OPT_COUNTUP`: a second `-v` labels that patch
    /// and appends the unstaged one.
    verbose: u32,
}

/// git's `enum commit_whence` (commit.h): where the commit being recorded came
/// from. Anything but [`Whence::Commit`] means an operation is in progress and
/// `git commit` is *concluding* it — which changes the parent list, the default
/// message, which options are legal, and what state is torn down afterwards.
///
/// `FROM_CHERRY_PICK_MULTI` is deliberately absent: `sequencer_determine_whence()`
/// assigns it when `.git/sequencer` exists and then unconditionally overwrites it
/// from the `if/else` immediately below, so in git 2.55.0 the value can never
/// reach `cmd_commit`. Porting the dead store would only add an unreachable arm.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Whence {
    /// `FROM_COMMIT` — an ordinary commit.
    Commit,
    /// `FROM_MERGE` — `MERGE_HEAD` exists; this commit concludes a merge.
    Merge,
    /// `FROM_CHERRY_PICK_SINGLE` — `CHERRY_PICK_HEAD` exists (cherry-pick or revert).
    CherryPick,
    /// `FROM_REBASE_PICK` — `CHERRY_PICK_HEAD` exists and equals `REBASE_HEAD`
    /// while a `rebase-merge` directory is present.
    RebasePick,
}

impl Whence {
    /// git's `is_from_cherry_pick()`.
    fn is_cherry_pick(self) -> bool {
        self == Whence::CherryPick
    }

    /// git's `is_from_rebase()`.
    fn is_rebase(self) -> bool {
        self == Whence::RebasePick
    }

    /// The noun git puts in "cannot do a partial commit during a %s.",
    /// "You are in the middle of a %s -- cannot amend." and friends.
    fn noun(self) -> &'static str {
        match self {
            Whence::Commit => "commit",
            Whence::Merge => "merge",
            Whence::CherryPick => "cherry-pick",
            Whence::RebasePick => "rebase",
        }
    }
}

/// git's `determine_whence()` (builtin/commit.c) plus `sequencer_determine_whence()`.
/// `lookup_commit_or_die(&oid, "HEAD")` (commit.c:81-91) as `cmd_commit()` calls
/// it (builtin/commit.c:1816): `HEAD` may be unborn, but if it names an object
/// that object has to be a commit.
///
/// Returns `Some(128)` once the diagnostics are on stderr, `None` when there is
/// nothing to complain about. The two shapes are `lookup_commit_reference_gently`'s
/// (commit.c:50-67):
///
///   * a `HEAD` the odb cannot find fails inside `peel_object_ext()`, which takes
///     the `default: return NULL` arm *before* the type test — so only
///     `die(_("could not parse %s"), ref_name)` is printed;
///   * a `HEAD` on a blob or a tree peels fine and then fails the `type !=
///     OBJ_COMMIT` test, which prints `error(_("object %s is a %s, not a %s"))`
///     first and lets the `die()` follow.
///
/// Neither is a `status` diagnostic: `git status` in the same repository peels
/// `HEAD` to a *tree* and reports normally (see [`super::status`]). It is
/// `git commit` alone that needs a commit, because it is about to take one as a
/// parent.
fn die_unless_head_is_a_commit(repo: &gix::Repository) -> Result<Option<ExitCode>> {
    // `repo_get_oid()` resolving is the whole of the unborn test; it reads no
    // object, so a dangling `HEAD` gets past it exactly as git's does.
    let Ok(id) = repo.rev_parse_single("HEAD") else {
        return Ok(None);
    };
    let kind = match repo.try_find_object(id.detach())? {
        Some(object) => object.peel_tags_to_end().ok().map(|peeled| peeled.kind),
        None => None,
    };
    match kind {
        Some(gix::object::Kind::Commit) => Ok(None),
        Some(other) => {
            eprintln!("error: object {} is a {other}, not a commit", id.detach());
            eprintln!("fatal: could not parse HEAD");
            Ok(Some(ExitCode::from(128)))
        }
        None => {
            eprintln!("fatal: could not parse HEAD");
            Ok(Some(ExitCode::from(128)))
        }
    }
}

pub(super) fn determine_whence(repo: &gix::Repository) -> Whence {
    let git_dir = repo.git_dir();
    if git_dir.join("MERGE_HEAD").exists() {
        return Whence::Merge;
    }
    let cherry = match read_state_oid(repo, "CHERRY_PICK_HEAD") {
        Some(id) => id,
        None => return Whence::Commit,
    };
    // `file_exists(rebase_path())` is `.git/rebase-merge`; `REBASE_HEAD` must name
    // the very commit being picked for this to be a rebase rather than a plain
    // cherry-pick that happens to run inside one.
    let in_rebase = git_dir.join("rebase-merge").exists()
        && read_state_oid(repo, "REBASE_HEAD") == Some(cherry);
    if in_rebase {
        Whence::RebasePick
    } else {
        Whence::CherryPick
    }
}

/// git's `refresh_cache_or_die()` → `die_resolve_conflict("commit")`: the exact
/// output `git commit` produces while unmerged entries remain in the index.
///
/// The `U<TAB><path>` lines are `refresh_index()`'s `REFRESH_IN_PORCELAIN`
/// report and go to **stdout**, one per conflicted path; the diagnosis and the
/// `advice.resolveConflict` hint go to stderr, and the exit status is 128.
///
/// The `U` lines sit in stdio's buffer until the `die()`'s `exit()`, so off a
/// terminal they come out after the stderr lines; the buffer is armed here and
/// flushed when the command returns.
pub(super) fn die_resolve_conflict(index: &gix::index::File) -> ExitCode {
    crate::cstdio::defer();
    let backing = index.path_backing();
    let mut last: Option<&gix::bstr::BStr> = None;
    for entry in index.entries() {
        if entry.stage() == gix::index::entry::Stage::Unconflicted {
            continue;
        }
        let path = entry.path_in(backing);
        // The index holds up to three stages per conflicted path; git skips
        // forward over the run so each path is reported once.
        if last == Some(path) {
            continue;
        }
        crate::cstdio::println!("U\t{path}");
        last = Some(path);
    }
    eprintln!("error: Committing is not possible because you have unmerged files.");
    crate::advice::Advice::ResolveConflict.advise_plain(
        "Fix them up in the work tree, and then use 'git add/rm <file>'\n\
         as appropriate to mark resolution and make a commit.",
    );
    eprintln!("fatal: Exiting because of an unresolved conflict.");
    ExitCode::from(128)
}

/// git's `apply_autostash_ref(r, "MERGE_AUTOSTASH", …)` — the last thing
/// `cmd_commit` does. `git merge --autostash` that stopped on a conflict parked
/// the dirty worktree under `MERGE_AUTOSTASH`; the commit that concludes the
/// merge puts it back.
///
/// The ref goes away either way: a clean apply reports `Applied autostash.`, and
/// a conflicting one hands the commit to `git stash store` so it stays reachable
/// through `refs/stash` (`apply_save_autostash_oid()`).
pub(crate) fn apply_merge_autostash(repo: &gix::Repository) -> Result<()> {
    let Some(stash) = read_state_oid(repo, "MERGE_AUTOSTASH") else {
        return Ok(());
    };
    // The apply is a `git stash apply` child (sequencer.c:4735-4751), so
    // `start_command()`'s `fflush(NULL)` (run-command.c:743) puts the buffered
    // `[<branch> <oid>] <subject>` summary out ahead of `Applied autostash.`.
    crate::cstdio::before_spawn();
    let applied = super::stash::apply_autostash(repo, stash, true)?;
    if let super::stash::AutostashApply::Failed = applied {
        // Stored and reported by the apply itself (sequencer.c:4843-4865).
    } else if let super::stash::AutostashApply::Clean = applied {
        eprintln!("Applied autostash.");
    } else {
        let args = ["store", "-m", "autostash", "-q", &stash.to_string()]
            .map(str::to_string)
            .to_vec();
        if super::stash::stash(&args).is_err() {
            eprintln!("error: cannot store {stash}");
        } else {
            eprintln!(
                "Your local changes are stashed, however applying them\n\
                 resulted in conflicts.  You can either resolve the conflicts\n\
                 and then discard the stash with \"git stash drop\", or, if you\n\
                 do not want to resolve them now, run \"git reset --hard\" and\n\
                 apply the local changes later by running \"git stash pop\"."
            );
        }
    }
    crate::sequencer::delete_state_ref_expecting(repo, "MERGE_AUTOSTASH", Some(stash))?;
    Ok(())
}

/// git's `get_merge_parent()` loop over `MERGE_HEAD`: one object id per line.
fn read_merge_heads(repo: &gix::Repository) -> Result<Vec<ObjectId>> {
    let path = repo.git_dir().join("MERGE_HEAD");
    let text = std::fs::read_to_string(&path)?;
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let id = repo
            .rev_parse_single(line)
            .map_err(|_| anyhow::anyhow!("Corrupt MERGE_HEAD file ({line})"))?;
        out.push(repo.find_commit(id.detach())?.id);
    }
    Ok(out)
}

/// git's `reduce_heads_replace()` on the parent list: drop every parent that is
/// already an ancestor of another, keeping the first occurrence's order.
///
/// Skipped when `MERGE_MODE` says `no-ff`, because the user asked for a merge
/// commit even where a fast-forward would have done.
fn reduce_heads(repo: &gix::Repository, parents: Vec<ObjectId>) -> Result<Vec<ObjectId>> {
    let mut kept: Vec<ObjectId> = Vec::new();
    for (i, cand) in parents.iter().enumerate() {
        if parents.iter().take(i).any(|p| p == cand) {
            continue;
        }
        let redundant = parents.iter().enumerate().any(|(j, other)| {
            i != j && other != cand && is_ancestor(repo, *cand, *other).unwrap_or(false)
        });
        if !redundant {
            kept.push(*cand);
        }
    }
    Ok(kept)
}

/// True when `ancestor` is reachable from `tip` (or is `tip` itself) — the same
/// merge-base test `in_merge_bases()` performs, which stops at the common
/// ancestor instead of walking the whole history.
fn is_ancestor(repo: &gix::Repository, ancestor: ObjectId, tip: ObjectId) -> Result<bool> {
    if ancestor == tip {
        return Ok(true);
    }
    Ok(matches!(repo.merge_base(ancestor, tip), Ok(base) if base.detach() == ancestor))
}

/// `git commit` — record a commit from the staged index.
///
/// Supported invocation forms (the ones the meta workflow relies on):
///   * `git commit -m <msg>` (repeatable; paragraphs joined by a blank line)
///   * `--message=<msg>` / `-m<msg>` (attached value)
///   * `-F <file>` / `--file=<file>` (message from a file; `-` is stdin)
///   * `-C <commit>` / `-c <commit>` (reuse a commit's message + author; `-c`
///     opens the editor), `--reset-author`, `--author=<ident>`, `--date=<date>`.
///     An `--author` value with no `>` in it is a *search*, not an ident:
///     `find_author_by_nickname()` walks every commit reachable from any ref,
///     matching the pattern case-insensitively against mailmapped author lines,
///     and takes the first match's `%aN <%aE>`; a pattern that matches nothing is
///     `fatal: --author '<p>' is not 'Name <email>' and matches no existing
///     author`
///   * `--amend` (replace `HEAD`; `--no-edit` keeps its message)
///   * `--allow-empty`, `--allow-empty-message`, `-q`/`--quiet`
///   * `-a`/`--all` (auto-stage tracked modifications and deletions)
///   * bundled short flags, e.g. `-am <msg>` / `-qam <msg>` / `-C<commit>`
///
/// The tree is built from the current index (staging area), the commit is
/// written with `author`/`committer` from configuration, and `HEAD` is advanced
/// exactly like `git`: write-through to the branch it points at, or the detached
/// `HEAD` directly, with a matching reflog entry.
///
/// The summary line and short-stat output match stock `git commit` for the
/// common add/modify/delete/mode-change cases. Rename detection is NOT performed
/// (a rename is reported as a delete plus a create), and binary blobs contribute
/// `0` insertions/deletions to the short-stat, just as `git` does.
///
/// With no `-m`, the message is captured from an editor exactly as git does:
/// a template (`commit.template` plus a status header, unless `commit.status` is
/// false) is opened with the `GIT_EDITOR` → `core.editor` → `$VISUAL` →
/// `$EDITOR` editor, then cleaned up per `commit.cleanup` (default: strip
/// comment/blank lines) with the comment prefix taken from `core.commentString`
/// or `core.commentChar`.
///
/// `-s`/`--signoff` (`--no-signoff`) appends a `Signed-off-by:` trailer with the
/// committer identity, a faithful port of `append_signoff()`. `--squash <commit>`
/// and `--fixup <commit>` (including `--fixup=amend:<commit>`) build git's
/// autosquash-formatted message from the referenced commit.
/// `--trailer <token>[(=|:)<value>]` runs the message through the same engine
/// `git interpret-trailers --in-place --no-divider` uses, exactly as git spawns it.
///
/// `git commit [--only|-o] <paths>` (the default when paths are given) records a
/// pathspec-limited commit: the tree is HEAD's tree with only the listed paths
/// taken from the worktree, other paths' staged changes disregarded, and the same
/// paths are then staged into the real index. `-i`/`--include <paths>` instead
/// adds the listed paths to the index first and then commits the whole index.
/// `-a` together with paths (or with `-o`/`-i`) is refused, and `--amend` with
/// paths is allowed. `--pathspec-from-file=<file>` (`--pathspec-file-nul`) reads
/// the same pathspecs from a file or, for `-`, from stdin.
///
/// `--dry-run` (and the formats that imply it — `--short`, `--long`,
/// `--porcelain`, `-z`) prints the would-be commit's status through the very
/// engine `git status` uses and exits `0` when something is committable, `1`
/// when nothing is; `--branch`, `--ahead-behind` and `-u<mode>` tune that report.
/// The prepared index (`-a`, `-i`, `--only`) is installed for the report and the
/// real one restored afterward, so a dry run never changes the repository.
///
/// `--cleanup=<mode>` (`commit.cleanup`) selects git's message cleanup, resolved
/// against whether an editor is used, and `-t`/`--template` (`commit.template`)
/// seeds it — an unedited template aborts the commit exactly as git's
/// `template_untouched()` does. `-e`/`--edit` and `--no-edit` force the editor on
/// and off, `--status`/`--no-status` (`commit.status`) gate the commented status
/// block, and `-v`/`--verbose` (`commit.verbose`) appends the staged diff below a
/// scissors line. `-n`/`--no-verify` and `--verify` toggle the `pre-commit` and
/// `commit-msg` hooks — and only those two: `prepare-commit-msg` runs on every
/// path that produces a message, right after the template reaches
/// `COMMIT_EDITMSG` and before any editor opens, carrying the two arguments that
/// name where the message came from. `--no-post-rewrite` suppresses the whole of
/// `commit_post_rewrite()` an `--amend` otherwise fires: both the notes
/// `notes.rewriteRef`/`GIT_NOTES_REWRITE_REF` carries onto the replacement commit
/// and the `post-rewrite` hook. `-S`/`--gpg-sign[=<keyid>]` (`commit.gpgSign`,
/// `user.signingKey`) writes a `gpgsig` header through [`crate::gitsig::Signer`],
/// so the whole `gpg.format` table applies: `openpgp` via `gpg.program` or
/// `gpg.openpgp.program`, `x509` via `gpg.x509.program` (default `gpgsm`), and
/// `ssh` via `gpg.ssh.program` (default `ssh-keygen`), which produces an
/// `SSH SIGNATURE` block rather than an armored PGP one.
///
/// `post-commit` runs before the `post-rewrite amend` an `--amend` fires, which
/// is git's order (builtin/commit.c:1966-1970) and matters because each hook can
/// see what the other left.
///
/// `core.commentChar = auto` is honoured: [`adjust_comment_line_char`] re-picks
/// the comment character against the message body once it exists, so a body line
/// starting with `#` is text rather than something the `strip` cleanup deletes.
///
/// `-p`/`--patch` stages through the hunk selector ([`super::add_patch`]) and
/// plain `--interactive` through the numbered menu ([`super::add_interactive`]),
/// with `-U`/`--unified` and `--inter-hunk-context` shaping the diff they show;
/// outside patch mode those two are refused, as git refuses them. The selection
/// is rolled back when the commit does not go through — see [`InteractiveStage`].
///
/// `--fixup=reword:<commit>` shapes its message exactly like `--fixup=amend:` —
/// git gives both the same `fixup_prefix` — and adds the `allow_empty` and
/// pathless `--only` that make it record HEAD's tree, leaving whatever is staged
/// staged.
///
/// A commit that *concludes an operation* — [`determine_whence`] — is not an
/// ordinary commit. Concluding a merge takes `HEAD` plus every id in `MERGE_HEAD`
/// as its parents (reduced with `reduce_heads_replace()` unless `MERGE_MODE` says
/// `no-ff`), defaults its message to `MERGE_MSG` (behind `SQUASH_MSG`, when a
/// `merge --squash` left one), is exempt from the nothing-to-commit guard, and
/// prints no diffstat. Concluding a cherry-pick or rebase pick keeps the picked
/// commit's authorship and writes a `commit (cherry-pick)`/`commit (rebase)`
/// reflog line. Afterwards the state is torn down exactly as git tears it down:
/// `CHERRY_PICK_HEAD`, `REVERT_HEAD` and `AUTO_MERGE` are deleted (with the
/// `sequencer` directory once the last pick is in), then `MERGE_HEAD`,
/// `MERGE_MSG`, `MERGE_MODE` and `SQUASH_MSG`; rerere records the resolutions;
/// and `MERGE_AUTOSTASH` is put back. `--amend` and a pathspec-limited commit are
/// both refused while an operation is in progress, and unmerged index entries
/// refuse the commit with git's `U<TAB><path>` report and exit 128.
pub fn commit(args: &[String]) -> Result<ExitCode> {
    // A `die()` inside the ref store exits with the index already staged for `-a` and `-i`;
    // unwinding to here first lets the guards put it back, as `rollback_index_files()` does
    // from git's `atexit` handler.
    crate::hosted::catch_exit(|| commit_guarded(args)).unwrap_or_else(|code| crate::hosted::exit(code))
}

fn commit_guarded(args: &[String]) -> Result<ExitCode> {
    // --- argument parsing ------------------------------------------------
    let mut messages: Vec<String> = Vec::new();
    let mut allow_empty = false;
    let mut allow_empty_message = false;
    let mut quiet = false;
    let mut all = false;
    // `--verify` / `-n`/`--no-verify`, last occurrence winning, gating the
    // `pre-commit` and `commit-msg` hooks.
    let mut verify = true;
    let mut amend = false;
    // git's tri-state `edit_flag`: `Some(true)` from `-e`/`--edit`, `Some(false)`
    // from `--no-edit`, `None` when unspecified (the message source decides).
    let mut edit_flag: Option<bool> = None;
    let mut reset_author = false;
    let mut author_arg: Option<String> = None;
    let mut date_arg: Option<String> = None;
    // `-C`/`-c` reuse an existing commit's message (and author); `-c` also opens
    // the editor. `-F` reads the message from a file. All are message *sources*
    // like `-m`, resolved once the repo is open.
    // They are two *separate* `OPT_STRING` slots in git — `use_message` for `-C`
    // and `edit_message` for `-c` (builtin/commit.c:121-122) — which is why giving
    // both is a conflict (`die_for_incompatible_opt4(!!use_message, "-C",
    // !!edit_message, "-c", …)`, builtin/commit.c:1341) and why each `--no-` form
    // clears only its own slot. They are folded into one only afterwards, by
    // `if (edit_message) use_message = edit_message;` (builtin/commit.c:1351-1352).
    let mut use_message_arg: Option<String> = None;
    let mut edit_message_arg: Option<String> = None;
    // `logfile`: `-F`/`--file`, an `OPT_FILENAME`, so the last value wins and an
    // empty one or a missing `:(optional)<file>` behaves as `opt_filename()` says.
    let mut logfile_arg: Option<String> = None;
    // `-s`/`--signoff` adds a `Signed-off-by:` trailer with the committer ident;
    // `--squash`/`--fixup` build an autosquash-formatted message from a commit.
    let mut signoff = false;
    let mut squash_arg: Option<String> = None;
    let mut fixup_arg: Option<String> = None;
    // Pathspec-limited (git's default `--only`/`-o`) mode: the trailing `<paths>`
    // (bare positionals and everything after `--`). When any are given, the commit
    // tree is HEAD's tree with only these paths replaced by their worktree content.
    let mut pathspecs: Vec<String> = Vec::new();
    let mut positional_only = false;
    // `--dry-run` and the status-report options it drives. `status_format` other
    // than `None` implies a dry run, exactly as `parse_and_validate_options()`
    // does; `-z` promotes an unset/long format to porcelain first.
    let mut dry_run = false;
    let mut status_format = StatusFormat::None;
    let mut null_term = false;
    let mut branch_header: Option<bool> = None;
    let mut ahead_behind: Option<bool> = None;
    let mut untracked_arg: Option<String> = None;
    // `-o`/`--only` (the default when paths are given) vs `-i`/`--include`.
    let mut only_flag = false;
    let mut include_flag = false;
    // Message shaping: `--cleanup=<mode>`, `--trailer`, `-t`/`--template`,
    // `--status`, `-v`/`--verbose`.
    let mut cleanup_arg: Option<String> = None;
    let mut trailer_args: Vec<String> = Vec::new();
    let mut template_arg: Option<String> = None;
    // Whether a `-t` assigned `template_file`, which `git_commit_config()` seeded
    // from `commit.template` before `parse_and_validate_options()` ran
    // (builtin/commit.c:1808, :1821): `-t ''` clears the configured template,
    // while `--no-template` and a missing `:(optional)<file>` leave it standing.
    let mut template_assigned = false;
    let mut status_flag: Option<bool> = None;
    // `verbose = -1; /* unspecified */` (builtin/commit.c:1820) before
    // `OPT__VERBOSE`, which is `OPT_COUNTUP`: each `-v` adds one from a floor of
    // zero and `--no-verbose` resets to zero, so `None` here is git's `-1`.
    let mut verbose: Option<u32> = None;
    // `--no-post-rewrite` suppresses the `post-rewrite` hook an amend fires.
    let mut post_rewrite = true;
    let mut gpg_sign = GpgSign::Unset;
    // `--pathspec-from-file=<file>` (`-` = stdin) with `--pathspec-file-nul`.
    let mut pathspec_from_file: Option<String> = None;
    let mut pathspec_file_nul = false;
    // `-p`/`--patch` and `--interactive` (git's `patch_interactive` and
    // `interactive`; both `OPT_BOOL`, so the `--no-` forms clear them). They hand
    // staging to the hunk selector before the message is read.
    let mut patch_interactive = false;
    let mut interactive = false;
    // `-U`/`--unified` and `--inter-hunk-context` shape the selector's diff.
    // git's `commit` has no `--auto-advance`, unlike `add`/`reset`/`checkout`.
    let mut patch_opts = super::reset::PatchDiffOpts::without_auto_advance();

    // `parse_short_opt()`'s character loop (parse-options.c:426-461). It used to
    // be written out again below, over a hand-written character list that did
    // not know `-U` takes a value, so `git commit -aU 3 -p` refused ``switch
    // `U'`` where stock reaches the `--unified` requires `--patch` fatal.
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];

    let mut i = 0;
    while i < args.len() {
        // A value still owed to `-U`/`--unified`/`--inter-hunk-context` is taken
        // verbatim, even past `--`, the way parse-options takes it — and precisely
        // because it is a value, it is never resolved as an option name.
        if patch_opts.awaiting_value() {
            match patch_opts.take_arg(args[i].as_str()) {
                Err(code) => return Ok(code),
                Ok(true) => {
                    i += 1;
                    continue;
                }
                Ok(false) => {}
            }
        }
        if positional_only {
            pathspecs.push(args[i].clone());
            i += 1;
            continue;
        }
        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): tested on the token as typed, ahead of the
        // abbreviation resolver, because it is a `strcmp` — `--help-a` and
        // `--help-all=x` stay unknown options. It renders `USAGE_FULL`, which
        // for `commit` keeps the hidden `--allow-empty[-message]`.
        if args[i] == "--help-all" {
            return Ok(super::show_usage(USAGE_ALL));
        }
        // `at` is this argument's own index; `i` steps past it here so that it is
        // already `parse_opt_ctx_t`'s "next unread argument" and the shared port
        // of `get_arg()` can advance it over a value. Every value-taking option
        // below used to read `args.get(i)` after its own `i += 1` and word its
        // own refusal, which is how they ended up saying ``option `-m'`` where
        // stock says ``switch `m'``.
        let at = i;
        i += 1;
        // Respell a unique abbreviation as the name it resolves to, ahead of both
        // the shared value-option handler and the match below, so `--allow-empty-m`
        // reaches the same arm as `--allow-empty-message`.
        let canonical;
        if let Some(code) = super::long_takes_no_value(args[at].as_str(), LONG_OPTS) {
            return Ok(code);
        }
        let a = match super::canonical_long(args[at].as_str(), LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(&args[at], &first, &second, USAGE))
            }
        };
        match patch_opts.take_arg(a) {
            Err(code) => return Ok(code),
            Ok(true) => continue,
            Ok(false) => {}
        }
        match a {
            "-m" | "--message" => messages.push(super::take_value(args, &mut i, a)?.to_string()),
            "-F" | "--file" => {
                let v = super::take_value(args, &mut i, a)?;
                crate::parseopt::opt_filename(&mut logfile_arg, v, crate::parseopt::discovered_prefix)?;
            }
            "-C" | "--reuse-message" => {
                use_message_arg = Some(super::take_value(args, &mut i, a)?.to_string())
            }
            "-c" | "--reedit-message" => {
                edit_message_arg = Some(super::take_value(args, &mut i, a)?.to_string());
            }
            "--date" => date_arg = Some(super::take_value(args, &mut i, a)?.to_string()),
            s if s.starts_with("--file=") => {
                crate::parseopt::opt_filename(&mut logfile_arg, &s["--file=".len()..], crate::parseopt::discovered_prefix)?;
            }
            s if s.starts_with("--reuse-message=") => {
                use_message_arg = Some(s["--reuse-message=".len()..].to_string())
            }
            s if s.starts_with("--reedit-message=") => {
                edit_message_arg = Some(s["--reedit-message=".len()..].to_string());
            }
            s if s.starts_with("--date=") => date_arg = Some(s["--date=".len()..].to_string()),
            "--allow-empty" => allow_empty = true,
            "--allow-empty-message" => allow_empty_message = true,
            "-q" | "--quiet" => quiet = true,
            // The unset halves of the message-source options. Each is exactly what
            // parse-options writes for that entry's type, so a later `--no-<x>`
            // is never an unknown option:
            //
            //   `-m` is an `OPT_CALLBACK` over `opt_parse_m()`, whose unset arm
            //     clears the accumulated buffer (builtin/commit.c:172-174);
            //   `--author`, `--date`, `-c`, `-C`, `--fixup`, `--squash` are
            //     `OPT_STRING`s, whose unset writes NULL over the slot
            //     (parse-options.c:200-202);
            //   `-F`/`--file` is an `OPT_FILENAME`, whose unset value is NULL and
            //     `if (!value) return 0;` leaves the earlier file in place
            //     (parse-options.c:214-224);
            //   `--reset-author` and the two hidden `--allow-empty*` are
            //     `OPT_BOOL`/`OPT_HIDDEN_BOOL`, whose unset writes 0;
            //   `-q` is an `OPT__QUIET` (`OPT_COUNTUP`), whose unset resets to 0.
            "--no-message" => messages.clear(),
            "--no-file" => {}
            "--no-reuse-message" => use_message_arg = None,
            "--no-reedit-message" => edit_message_arg = None,
            "--no-date" => date_arg = None,
            "--no-author" => author_arg = None,
            "--no-fixup" => fixup_arg = None,
            "--no-squash" => squash_arg = None,
            "--no-reset-author" => reset_author = false,
            "--no-allow-empty" => allow_empty = false,
            "--no-allow-empty-message" => allow_empty_message = false,
            "--no-quiet" => quiet = false,
            "-a" | "--all" => all = true,
            "--no-all" => all = false,
            // `-n`/`--no-verify` skips `pre-commit` + `commit-msg`; `--verify` is
            // its opposite, and the last one on the command line wins.
            "-n" | "--no-verify" => verify = false,
            "--verify" => verify = true,
            "-s" | "--signoff" => signoff = true,
            "--no-signoff" => signoff = false,
            "--squash" => squash_arg = Some(super::take_value(args, &mut i, a)?.to_string()),
            "--fixup" => fixup_arg = Some(super::take_value(args, &mut i, a)?.to_string()),
            s if s.starts_with("--squash=") => {
                squash_arg = Some(s["--squash=".len()..].to_string())
            }
            s if s.starts_with("--fixup=") => fixup_arg = Some(s["--fixup=".len()..].to_string()),
            // `-v`/`--verbose` appends the staged diff below a scissors line in the
            // commit-message editor and truncates the message there afterward.
            "-v" | "--verbose" => verbose = Some(verbose.unwrap_or(0) + 1),
            "--no-verbose" => verbose = Some(0),
            // Everything after `--` is a pathspec, even if it looks like a flag.
            "--" => positional_only = true,
            "--amend" => amend = true,
            "--no-amend" => amend = false,
            "-e" | "--edit" => edit_flag = Some(true),
            "--no-edit" => edit_flag = Some(false),
            "--reset-author" => reset_author = true,
            "--author" => author_arg = Some(super::take_value(args, &mut i, a)?.to_string()),
            s if s.starts_with("--author=") => {
                author_arg = Some(s["--author=".len()..].to_string())
            }
            s if s.starts_with("--message=") => messages.push(s["--message=".len()..].to_string()),
            // --- the status-report family (git's `dry_run` + `status_format`) ---
            "--dry-run" => dry_run = true,
            "--no-dry-run" => dry_run = false,
            "--short" => status_format = StatusFormat::Short,
            "--long" => status_format = StatusFormat::Long,
            "--porcelain" => status_format = StatusFormat::Porcelain,
            // Every `--no-` form resets the format to git's `STATUS_FORMAT_NONE`,
            // which is also the "commit for real" state.
            "--no-short" | "--no-long" | "--no-porcelain" => status_format = StatusFormat::None,
            // Unlike `git status`, commit's `--porcelain` is a plain switch.
            s if s.starts_with("--porcelain=") => {
                {
                    // A malformed *value* is an `error:` and 129, but without the
                    // usage table — `parse_options` only appends that when it
                    // cannot make sense of the option itself.
                    eprintln!("error: option `porcelain' takes no value");
                    return Err(anyhow::Error::new(crate::fatal::Silent(129)));
                }
            }
            "-z" | "--null" => null_term = true,
            "--no-null" => null_term = false,
            // `--branch` has no short name in `builtin_commit_options`; `-b` used
            // to be accepted here and silently ran the commit, where stock refuses
            // it with ``unknown switch `b'``.
            "--branch" => branch_header = Some(true),
            "--no-branch" => branch_header = Some(false),
            "--ahead-behind" => ahead_behind = Some(true),
            "--no-ahead-behind" => ahead_behind = Some(false),
            // `-u`/`--untracked-files` is an OPTARG string defaulting to `all`;
            // the `--no-` form resets it to unspecified.
            "-u" | "--untracked-files" => untracked_arg = Some("all".to_string()),
            "--no-untracked-files" => untracked_arg = None,
            s if s.starts_with("--untracked-files=") => {
                untracked_arg = Some(s["--untracked-files=".len()..].to_string())
            }
            // --- what gets committed ------------------------------------------
            "-o" | "--only" => only_flag = true,
            "--no-only" => only_flag = false,
            "-i" | "--include" => include_flag = true,
            "--no-include" => include_flag = false,
            // Interactive staging: `-p` runs the hunk selector (`add-patch.c`),
            // plain `--interactive` runs the numbered menu (`add-interactive.c`).
            "-p" | "--patch" => patch_interactive = true,
            "--no-patch" => patch_interactive = false,
            "--interactive" => interactive = true,
            "--no-interactive" => interactive = false,
            // `OPT_PATHSPEC_FROM_FILE` is an `OPT_FILENAME` (parse-options.c:223-233).
            "--pathspec-from-file" => {
                let v = super::take_value(args, &mut i, a)?;
                crate::parseopt::opt_filename(&mut pathspec_from_file, v, crate::parseopt::discovered_prefix)?;
            }
            s if s.starts_with("--pathspec-from-file=") => {
                let v = &s["--pathspec-from-file=".len()..];
                crate::parseopt::opt_filename(&mut pathspec_from_file, v, crate::parseopt::discovered_prefix)?;
            }
            // accepted and ignored: measured against stock, an earlier --pathspec-from-file survives it.
            "--no-pathspec-from-file" => {}
            "--pathspec-file-nul" => pathspec_file_nul = true,
            "--no-pathspec-file-nul" => pathspec_file_nul = false,
            // --- message shaping -----------------------------------------------
            "--cleanup" => cleanup_arg = Some(super::take_value(args, &mut i, a)?.to_string()),
            s if s.starts_with("--cleanup=") => {
                cleanup_arg = Some(s["--cleanup=".len()..].to_string())
            }
            "--no-cleanup" => cleanup_arg = None,
            "--trailer" => trailer_args.push(super::take_value(args, &mut i, a)?.to_string()),
            s if s.starts_with("--trailer=") => {
                trailer_args.push(s["--trailer=".len()..].to_string())
            }
            "--no-trailer" => trailer_args.clear(),
            // `-t`/`--template` is an `OPT_FILENAME` (parse-options.c:209-235): an
            // empty or missing `:(optional)` name is `opt_filename()`'s to settle,
            // and the unset form leaves the earlier template in place.
            "-t" | "--template" => {
                let v = super::take_value(args, &mut i, a)?;
                template_assigned |= crate::parseopt::opt_filename(&mut template_arg, v, crate::parseopt::discovered_prefix)?;
            }
            s if s.starts_with("--template=") => {
                let v = &s["--template=".len()..];
                template_assigned |= crate::parseopt::opt_filename(&mut template_arg, v, crate::parseopt::discovered_prefix)?;
            }
            "--no-template" => {}
            "--status" => status_flag = Some(true),
            "--no-status" => status_flag = Some(false),
            // --- hooks and signing ---------------------------------------------
            "--post-rewrite" => post_rewrite = true,
            "--no-post-rewrite" => post_rewrite = false,
            "-S" | "--gpg-sign" => gpg_sign = GpgSign::On(None),
            s if s.starts_with("--gpg-sign=") => {
                gpg_sign = GpgSign::On(Some(s["--gpg-sign=".len()..].to_string()))
            }
            "--no-gpg-sign" => gpg_sign = GpgSign::Off,
            s if s.starts_with("--") => {
                return Err(usage_error(format!("unknown option `{}'", s.trim_start_matches('-'))))
            }
            // `-S<keyid>` and `-u<mode>` take an *attached* value only, so they are
            // resolved before the generic short-cluster split below.
            s if s.starts_with("-S") && s.len() > 2 => {
                gpg_sign = GpgSign::On(Some(s[2..].to_string()))
            }
            s if s.starts_with("-u") && s.len() > 2 => {
                untracked_arg = Some(s[2..].to_string())
            }
            // `if (internal_help && *ctx->opt == 'h') goto show_usage`
            // (parse-options.c:1069-1070, 1087-1088): reached once the clump
            // loop has applied everything in front of it, on stdout at exit 0 with
            // no `error:` line — a help request is not a rejection.
            "-h" => return Ok(super::show_usage(USAGE)),
            // `PARSE_OPT_UNKNOWN` for the character parsing stopped at. The
            // clump loop has already handed this arm the synthetic `-<rest>`
            // token the C builds at parse-options.c:1095, which also carries
            // the non-ASCII case, where git names the whole token.
            s if s.starts_with('-') && s != "-" => {
                return Ok(super::unknown_option(s, USAGE))
            }
            // A bare positional argument is a pathspec (git's `--only` mode).
            _ => pathspecs.push(args[at].clone()),
        }
    }

    // --- option validation (git's `parse_and_validate_options`) ----------
    if let Err(code) = patch_opts.finish() {
        return Ok(code);
    }

    // `cmd_commit()` runs under `RUN_SETUP | NEED_WORK_TREE` (git.c:560), so the
    // repository is found before a single option is judged, and every refusal
    // below — `parse_and_validate_options()` (builtin/commit.c:1309-1425), then
    // `get_cleanup_mode()` and `prepare_index()` — comes out in git's order
    // behind the "not a git repository" one.
    let mut repo = crate::setup::discover()?;
    // `fmt_ident(…, IDENT_STRICT)` for the author in `determine_author_info()`
    // (builtin/commit.c:683-684) and `git_committer_info(IDENT_STRICT)` in
    // `prepare_to_commit()` (builtin/commit.c:941) judge the configured identity, so
    // both verdicts are taken before the identity the commit is written with is
    // injected, and each is reported where git asks — a `git commit` a pick runs
    // in-process keeps the verdict its parent took.
    crate::settle_commit_identity(&mut repo);
    let (author_refusal, committer_refusal) = crate::commit_ident_verdicts();

    // `status_init_config(&s, git_commit_config)` (builtin/commit.c:1808) chains
    // into `git_status_config`, so `git commit` validates `status.showUntrackedFiles`
    // exactly as `git status` does — and dies on a bad value even when no report
    // will be rendered, as a plain `-m <msg>` commit does not.
    if let Some(code) = super::status::validate_show_untracked_files(&repo) {
        return Ok(code);
    }

    // --- `determine_whence()` --------------------------------------------
    // The last act of `status_init_config()` (builtin/commit.c:213). A merge,
    // cherry-pick, revert or rebase left in the index is what this commit
    // concludes; everything downstream (parents, default message, which options
    // are legal, what state is torn down) keys off this.
    let whence = determine_whence(&repo);

    // ```c
    // if (repo_get_oid(the_repository, "HEAD", &oid))
    //         current_head = NULL;
    // else {
    //         current_head = lookup_commit_or_die(&oid, "HEAD");
    // ```
    //
    // (builtin/commit.c:1813-1816.) Before `parse_and_validate_options()`.
    // `repo_get_oid()` only turns the name into an oid, so an unborn `HEAD` is
    // the ordinary root-commit case; anything else has to be a commit, and
    // `lookup_commit_reference()` says so in two separate voices when it is not
    // (commit.c:61-67, :84-85):
    //
    //   * the object exists but is a blob/tree — `error("object %s is a %s, not
    //     a %s")` first, then `die("could not parse HEAD")`;
    //   * the object is missing entirely — `peel_object_ext()` fails before the
    //     type test, so only the `die()` is printed.
    //
    // Both exit 128, and both happen here rather than at the first use, which is
    // why a `--dry-run` of a repository in this state never reaches the report.
    if let Some(code) = die_unless_head_is_a_commit(&repo)? {
        return Ok(code);
    }
    let current_head = repo.head()?.try_peel_to_id()?.is_some();

    // `-z` promotes an unset format to porcelain and refuses an explicitly long
    // one — git's `finalize_deferred_config()`, the first call after
    // `parse_options()` in `parse_and_validate_options()`:
    //
    // ```c
    // if (s->null_termination) {
    //         if (status_format == STATUS_FORMAT_NONE ||
    //             status_format == STATUS_FORMAT_UNSPECIFIED)
    //                 status_format = STATUS_FORMAT_PORCELAIN;
    //         else if (status_format == STATUS_FORMAT_LONG)
    //                 die(_("options '%s' and '%s' cannot be used together"), "--long", "-z");
    // }
    // ```
    //
    // (builtin/commit.c:1262-1268.) `--short` and `--porcelain` pass through, so
    // only the long format — which has no NUL-delimited spelling — is fatal.
    if null_term {
        match status_format {
            StatusFormat::Long => {
                crate::git_fatal!("options '--long' and '-z' cannot be used together")
            }
            StatusFormat::None => status_format = StatusFormat::Porcelain,
            _ => {}
        }
    }

    // ```c
    // if (force_author && !strchr(force_author, '>'))
    //         force_author = find_author_by_nickname(force_author);
    //
    // if (force_author && renew_authorship)
    //         die(_("options '%s' and '%s' cannot be used together"), "--reset-author", "--author");
    // ```
    //
    // (builtin/commit.c:1317-1323.) The nickname lookup is a revision walk, and
    // it runs ahead of every other refusal in this block.
    if let Some(a) = &author_arg {
        if !a.contains('>') {
            author_arg = Some(find_author_by_nickname(&repo, a)?);
        }
    }
    if author_arg.is_some() && reset_author {
        crate::git_fatal!("options '--reset-author' and '--author' cannot be used together");
    }

    // ```c
    // if (amend && !current_head)
    //         die(_("You have nothing to amend."));
    // ```
    //
    // (builtin/commit.c:1329-1330.)
    if amend && !current_head {
        crate::git_fatal!("You have nothing to amend.");
    }
    // An in-progress operation forbids `--amend`, because the commit being
    // replaced is not the one the operation is building (builtin/commit.c:1331-1338).
    if amend && whence != Whence::Commit {
        crate::git_fatal!("You are in the middle of a {} -- cannot amend.", whence.noun());
    }
    // `if (fixup_message && squash_message) die(…, "--squash", "--fixup");`
    // (builtin/commit.c:1339-1340).
    if squash_arg.is_some() && fixup_arg.is_some() {
        crate::git_fatal!("options '--squash' and '--fixup' cannot be used together");
    }
    // ```c
    // die_for_incompatible_opt4(!!use_message, "-C", !!edit_message, "-c",
    //                           !!logfile, "-F", !!fixup_message, "--fixup");
    // die_for_incompatible_opt4(have_option_m, "-m", !!edit_message, "-c",
    //                           !!use_message, "-C", !!logfile, "-F");
    // ```
    //
    // (builtin/commit.c:1341-1348, inside `parse_and_validate_options()`.) The message *sources*
    // are mutually exclusive, and the check runs before any of them is resolved — which is why
    // `git commit -C nosuchref -m x` reports the option conflict rather than the missing ref.
    // `die_for_incompatible_opt4()` names the first two that are set, in the order it was given
    // them.
    {
        let use_message = use_message_arg.is_some();
        let edit_message = edit_message_arg.is_some();
        let logfile = logfile_arg.is_some();
        let have_option_m = !messages.is_empty();
        let first_two = |set: &[(bool, &str)]| -> Option<(String, String)> {
            let mut given = set.iter().filter(|(on, _)| *on).map(|(_, name)| *name);
            match (given.next(), given.next()) {
                (Some(a), Some(b)) => Some((a.to_string(), b.to_string())),
                _ => None,
            }
        };
        for set in [
            [
                (use_message, "-C"),
                (edit_message, "-c"),
                (logfile, "-F"),
                (fixup_arg.is_some(), "--fixup"),
            ],
            [
                (have_option_m, "-m"),
                (edit_message, "-c"),
                (use_message, "-C"),
                (logfile, "-F"),
            ],
        ] {
            if let Some((a, b)) = first_two(&set) {
                crate::git_fatal!("options '{a}' and '{b}' cannot be used together");
            }
        }
    }
    // `if (edit_message) use_message = edit_message;` (builtin/commit.c:1351-1352).
    // At most one of the two survived the conflict check above, so from here on a
    // single slot plus the `reedit` flag (which is what makes `-c` open the editor)
    // carries both spellings.
    let reedit = edit_message_arg.is_some();
    let reuse_arg: Option<String> = edit_message_arg.or(use_message_arg);

    // ```c
    // if (amend && !use_message && !fixup_message)
    //         use_message = "HEAD";
    // if (!use_message && !is_from_cherry_pick(whence) &&
    //     !is_from_rebase(whence) && renew_authorship)
    //         die(_("--reset-author can be used only with -C, -c or --amend."));
    // ```
    //
    // (builtin/commit.c:1353-1357.) There has to be an authorship to reset: `-C`/`-c`
    // name one, `--amend` reuses HEAD's, and a stopped cherry-pick or rebase carries the
    // picked commit's. Note the trailing full stop, which the surrounding `die()`s do not
    // have.
    if reset_author
        && reuse_arg.is_none()
        && !(amend && fixup_arg.is_none())
        && !whence.is_cherry_pick()
        && !whence.is_rebase()
    {
        crate::git_fatal!("--reset-author can be used only with -C, -c or --amend.");
    }
    // `-C`/`-c <commit>`: resolve the commit whose message and author are reused.
    // ```c
    // commit = lookup_commit_reference_by_name(name);
    // if (!commit)
    //         die(_("could not lookup commit '%s'"), name);
    // ```
    //
    // (`read_commit_message()`, builtin/commit.c:1358-1362.) An object that is not a commit has
    // already been reported by `object_as_type()`'s `error: object %s is a %s, not a %s`,
    // so the death is the *second* line of two.
    // `lookup_commit_reference_by_name()` *peels* — so `-C <annotated tag>` reuses
    // the tagged commit's message and author rather than dying, and only what the
    // chain ends at has to be a commit.
    let reuse_commit = match &reuse_arg {
        Some(spec) => match lookup_commit_reference_by_name(&repo, spec.as_str()) {
            Some(commit) => Some(commit),
            None => crate::git_fatal!("could not lookup commit '{spec}'"),
        },
        None => None,
    };
    // `determine_author_info()` asks for the default author only when neither
    // `author_message` — the `-C`/`-c`/`--amend` commit, or `CHERRY_PICK_HEAD` for a
    // pick being concluded, unless `--reset-author` (builtin/commit.c:1353-1368) — nor
    // `--author` named one (builtin/commit.c:643-674).
    let author_message = !reset_author
        && (reuse_arg.is_some()
            || (amend && fixup_arg.is_none())
            || whence.is_cherry_pick()
            || whence.is_rebase());

    // `-p` implies `--interactive`, and the four ways of choosing what to stage
    // are mutually exclusive (git's `die_for_incompatible_opt4(also, only, all,
    // interactive)`, which names them in that order).
    if patch_interactive {
        interactive = true;
    }
    if only_flag && include_flag {
        crate::git_fatal!("options '-i/--include' and '-o/--only' cannot be used together");
    }
    if all && only_flag {
        crate::git_fatal!("options '-o/--only' and '-a/--all' cannot be used together");
    }
    if all && include_flag {
        crate::git_fatal!("options '-i/--include' and '-a/--all' cannot be used together");
    }
    if include_flag && interactive {
        crate::git_fatal!(
            "options '-i/--include' and '--interactive/-p/--patch' cannot be used together"
        );
    }
    if only_flag && interactive {
        crate::git_fatal!("options '-o/--only' and '--interactive/-p/--patch' cannot be used together");
    }
    if all && interactive {
        crate::git_fatal!("options '-a/--all' and '--interactive/-p/--patch' cannot be used together");
    }

    // ```c
    // char *p = fixup_message;
    // while (isalpha(*p))
    //         p++;
    // if (p > fixup_message && *p == ':') {
    //         …
    //         if (!strcmp("amend", fixup_message) ||
    //             !strcmp("reword", fixup_message)) {
    //                 fixup_prefix = "amend";
    //                 allow_empty = 1;
    //                 if (*fixup_message == 'r') {
    //                         check_fixup_reword_options(argc, argv);
    //                         only = 1;
    //                 }
    //         } else {
    //                 die(_("unknown option: --fixup=%s:%s"), fixup_message, fixup_commit);
    //         }
    // }
    // ```
    //
    // (builtin/commit.c:1376-1408.) `reword:` is `amend:` with two extra flags,
    // and both are in force for every check below, including the "No paths with
    // --include/--only" one in `prepare_index()`. The message itself is shaped
    // further down, where the `amend` prefix it shares is handled.
    let fixup_reword = fixup_arg.as_deref().is_some_and(|raw| raw.starts_with("reword:"));
    let fixup_amend = fixup_reword || fixup_arg.as_deref().is_some_and(|raw| raw.starts_with("amend:"));
    if fixup_amend {
        allow_empty = true;
    }
    // `check_fixup_reword_options()` (builtin/commit.c:1295-1307): a reword
    // records no content, so an operation in progress, a pathspec on the command
    // line (`argv[0]`, the first one — `--pathspec-from-file` is only read later,
    // in `prepare_index()`) and every staging mode are refused.
    if fixup_reword {
        match whence {
            Whence::Merge => crate::git_fatal!("You are in the middle of a merge -- cannot reword."),
            Whence::CherryPick => {
                crate::git_fatal!("You are in the middle of a cherry-pick -- cannot reword.")
            }
            _ => {}
        }
        if let Some(path) = pathspecs.first() {
            crate::git_fatal!("reword option of '--fixup' and path '{path}' cannot be used together");
        }
        if interactive || all || include_flag || only_flag {
            crate::git_fatal!(
                "reword option of '--fixup' and '--patch/--interactive/--all/--include/--only' cannot be used together"
            );
        }
    }
    if let Some(raw) = &fixup_arg {
        let alpha = raw.bytes().take_while(u8::is_ascii_alphabetic).count();
        if alpha > 0 && raw.as_bytes().get(alpha) == Some(&b':') {
            let (sub, commit) = (&raw[..alpha], &raw[alpha + 1..]);
            if !matches!(sub, "amend" | "reword") {
                crate::git_fatal!("unknown option: --fixup={sub}:{commit}");
            }
        }
    }
    // `handle_untracked_files_arg()` (builtin/commit.c:1413) rejects a malformed
    // `-u<mode>`; the named modes, or anything `git_parse_maybe_bool` reads
    // (`1`, `true`, `0x10`), pass.
    if let Some(u) = &untracked_arg {
        if super::status::parse_untracked_mode(u).is_none() {
            crate::git_fatal!("Invalid untracked files mode '{u}'");
        }
    }
    // `if (all && argc > 0) die(_("paths '%s ...' with -a does not make sense"), argv[0]);`
    // (builtin/commit.c:1415-1417): the command-line paths only, since
    // `--pathspec-from-file` has not been read yet.
    if all && !pathspecs.is_empty() {
        crate::git_fatal!("paths '{} ...' with -a does not make sense", pathspecs[0]);
    }
    // `if (status_format != STATUS_FORMAT_NONE) dry_run = 1;` (builtin/commit.c:1419-1420).
    if status_format != StatusFormat::None {
        dry_run = true;
    }

    // ```c
    // if (trailer_args.nr)
    //         trailer_config_init();
    // ```
    //
    // (builtin/commit.c:1824-1825), straight after `parse_and_validate_options()`:
    // a `trailer.*` value the callbacks refuse (`trailer.<x>.key` with no `=`)
    // dies before anything is read or written, and the configuration's warnings
    // print here, once.
    let trailer_config = match trailer_args.is_empty() {
        true => None,
        false => Some(super::interpret_trailers::load_config()?),
    };

    // `cleanup_mode = get_cleanup_mode(cleanup_config, use_editor);`
    // (builtin/commit.c:1830-1834), right after `parse_and_validate_options()`:
    // `--cleanup` replaces the `commit.cleanup` value, and the one that is left is
    // validated before the index is read, so a typo in either is not reported as a
    // clean tree.
    let cleanup_config = match &cleanup_arg {
        Some(c) => Some(c.clone()),
        None => repo.config_snapshot().string("commit.cleanup").map(|c| c.to_string()),
    };
    if let Some(c) = &cleanup_config {
        if !matches!(c.as_str(), "default" | "verbatim" | "whitespace" | "strip" | "scissors") {
            crate::git_fatal!("Invalid cleanup mode {c}");
        }
    }

    // --- `prepare_index()` (builtin/commit.c:351-…) ---------------------
    // `dry_run_commit()` runs it too, so every refusal below reaches `--dry-run`.
    // It opens with the two `cannot be negative` fatals.
    if let Some(code) = patch_opts.reject_negative() {
        return Ok(code);
    }
    // `parse_pathspec(&pathspec, 0, PATHSPEC_PREFER_FULL, prefix, argv)`
    // (builtin/commit.c:367-369), so every element is read before the index is
    // touched and a malformed one is `fatal:` at 128. Reaching the matcher first
    // reported gitoxide's own wording at exit 1.
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &pathspecs) {
        eprintln!("fatal: {msg}");
        return Ok(ExitCode::from(128));
    }
    // `--pathspec-from-file` supplies the pathspec list instead of the command
    // line (builtin/commit.c:371-386).
    if let Some(src) = &pathspec_from_file {
        if interactive {
            crate::git_fatal!(
                "options '--pathspec-from-file' and '--interactive/--patch' cannot be used together"
            );
        }
        if all {
            crate::git_fatal!("options '--pathspec-from-file' and '-a' cannot be used together");
        }
        if !pathspecs.is_empty() {
            crate::git_fatal!("'--pathspec-from-file' and pathspec arguments cannot be used together");
        }
        pathspecs = read_pathspec_file(src, pathspec_file_nul)?;
    } else if pathspec_file_nul {
        crate::git_fatal!("the option '--pathspec-file-nul' requires '--pathspec-from-file'");
    }
    // `prepare_index()` (builtin/commit.c:387-390), after every option check:
    //     if (!pathspec.nr && (also || (only && !allow_empty &&
    //         (!amend || (fixup_message && strcmp(fixup_prefix, "amend"))))))
    //             die(_("No paths with --include/--only does not make sense."));
    // `--only` with no paths is how a caller says "commit exactly what is staged
    // and nothing the worktree has since changed", which is meaningful the moment
    // there is something to commit without a pathspec — an amend, or an explicitly
    // allowed empty commit. `--include` has no such reading and always needs paths.
    //
    // Rejecting the amend form broke `commit --amend -F <file> --only`, which is
    // how the JetBrains client rewords a commit message.
    if pathspecs.is_empty()
        && (include_flag
            || (only_flag && !allow_empty && (!amend || (fixup_arg.is_some() && !fixup_amend))))
    {
        crate::git_fatal!("No paths with --include/--only does not make sense.");
    }
    // Outside patch mode the two diff-shaping options have nothing to feed, and
    // git refuses the whole command rather than ignore them (builtin/commit.c:435-440).
    if let Some(code) = patch_opts.require_patch_only(interactive, "--interactive/--patch") {
        return Ok(code);
    }
    // Pathspec-limited ("only") mode: build the commit tree from HEAD's tree with
    // only the listed paths taken from the worktree. `-i`/`--include` instead adds
    // the listed paths to the index and commits the whole index, so it is *not*
    // an only-mode commit even though it carries paths. Interactive staging is
    // likewise a whole-index commit: git's `prepare_index()` leaves its branch
    // with `commit_style = COMMIT_NORMAL`, so paths there only narrow the diff
    // the selector offers.
    // `--fixup=reword:` sets git's `only` with no pathspec at all, which commits
    // HEAD's tree and leaves whatever is staged staged.
    //
    // So does a plain `-o`/`--only`: `prepare_index()` takes the as-is branch only
    // for `if (!only && !pathspec.nr)` (builtin/commit.c:481), and everything past
    // it is `commit_style = COMMIT_PARTIAL` (:516). An `--only` that named no path
    // reached this port as an ordinary whole-index commit, so `git commit --amend
    // --only` recorded the staged contents git's false index (HEAD's tree plus the
    // named paths, of which there are none) leaves out -- the documented "ignores
    // staged contents" behaviour, which only `--amend` and `--allow-empty` are
    // allowed to ask for (:390-392).
    let only_mode =
        (only_flag || !pathspecs.is_empty() || fixup_reword) && !include_flag && !interactive;

    // `prepare_index()`: a pathspec-limited commit builds a tree that ignores the
    // rest of the index, which would silently drop the operation's other paths.
    if only_mode && whence != Whence::Commit {
        crate::git_fatal!("cannot do a partial commit during a {}.", whence.noun());
    }

    // Serialize tree build + commit + HEAD update through the repo coordinator so
    // concurrent zvcs writers queue instead of racing. Held across the whole op —
    // except that `-p`/`--interactive` must run the selector *outside* the lane,
    // exactly as git's `prepare_index()` runs `interactive_add()` before it takes
    // the index lock. The selector hands each accepted hunk to a `git apply`
    // CHILD process, and a lane this process already holds is not reentrant across
    // a process boundary: the child would find it busy, queue itself as a job and
    // exit, and the whole selection would be silently dropped. It is re-taken the
    // moment the selector returns.
    let mut _lock = (!interactive).then(|| crate::lock::RepoLock::acquire(repo.git_dir()));

    // --- `-p`/`--interactive`: hand staging to the hunk selector ----------
    // git's `prepare_index()` runs `interactive_add()` before anything reads the
    // index, so `--dry-run` reaches it too and then throws the selection away
    // with the rest of the prepared index (`rollback_index_files()`); the guard
    // below lives to the end of this function and does exactly that unless the
    // commit succeeds.
    let mut interactive_stage = None;
    if interactive {
        // `prepare_index()` holds the index lock and runs `refresh_cache_or_die()` ahead of
        // `interactive_add()`, so unmerged paths end the command before any selector output.
        let unmerged = crate::index_open::or_empty(&repo)?;
        if unmerged.entries().iter().any(|e| e.stage() != gix::index::entry::Stage::Unconflicted) {
            return Ok(die_resolve_conflict(&unmerged));
        }
        let mut guard = InteractiveStage::hold(&repo, patch_interactive)?;
        let status = if patch_interactive {
            // git's `interactive_add()` under a `GIT_INDEX_FILE` pointed at the
            // prepared copy: the selector's `apply --cached` children stage there
            // and the repository's index is untouched until [`InteractiveStage::adopt`].
            super::add_patch::run_in_index(
                &repo,
                super::add_patch::Mode::Add,
                guard.staging_index(),
                patch_opts.to_interactive(false),
                &pathspecs,
            )?
        } else {
            super::add_interactive::run_status(&repo, patch_opts.to_interactive(false), &pathspecs)?
        };
        if status != 0 {
            crate::git_fatal!("interactive add failed");
        }
        // `read_index_from(get_lock_file_path(&index_lock))`: the selection becomes
        // the index the tree is built from below.
        guard.adopt()?;
        // `cache_tree_update(…, WRITE_TREE_SILENT)`, then the prepared index is written once
        // more (builtin/commit.c:423-431).
        let mut selected = crate::index_open::or_empty(&repo)?;
        super::write_tree::write_cache_tree_only(&repo, &mut selected);
        crate::index_racy::write(&repo, &mut selected)?;
        interactive_stage = Some(guard);
        // The selector is done and its `apply` children have exited, so the lane
        // is safe to hold again for the tree build, the commit and the ref update.
        _lock = Some(crate::lock::RepoLock::acquire(repo.git_dir()));
    }

    // `--dry-run` returns before any message is read, any hook fires and any
    // object is written — git's `cmd_commit` branches to `dry_run_commit()` right
    // after option validation.
    if dry_run {
        if amend && repo.head()?.try_peel_to_id()?.is_none() {
            crate::git_fatal!("You have nothing to amend.");
        }
        return dry_run_commit(
            &repo,
            &DryRun {
                format: status_format,
                null_term,
                branch_header,
                ahead_behind,
                untracked: untracked_arg.clone(),
                all,
                include: include_flag,
                pathspecs: pathspecs.clone(),
                amend,
                // `if (verbose == -1) verbose = config_commit_verbose` runs in
                // `cmd_commit` *before* it branches to `dry_run_commit()`
                // (builtin/commit.c:1827-1828), so `commit.verbose` reaches the dry
                // run just as `-v` does.
                verbose: resolve_verbose(verbose, &repo.config_snapshot()),
            },
        );
    }

    // `-F <file>` (repeatable) supplies the message from a file, joined with any
    // `-m` blocks in the order given; `-` reads stdin. Read here so it feeds the
    // same `from_flags`/no-editor path as `-m`.
    //
    // The *failure* is held back rather than raised here: git reads the file
    // inside `prepare_to_commit()`, which runs after `prepare_index()` has
    // already refreshed the index and written the tree — so an unreadable `-F`
    // leaves those behind, and dying at this point would not. [`deferred_fatal`]
    // is released once the tree is built.
    let mut deferred_fatal: Option<String> = None;
    if let Some(f) = &logfile_arg {
        let content = if f == "-" {
            // `if (strbuf_read(&sb, 0, 0) < 0) die_errno(_("could not read log
            // from standard input"));` (builtin/commit.c:810-811) — a raw byte
            // read, so a non-UTF-8 log message (an ISO8859-1 one under
            // `i18n.commitEncoding`, say) is accepted rather than refused. Read
            // bytes and convert the same way the `-F <file>` arm below does;
            // `read_to_string` used to die here with `stream did not contain
            // valid UTF-8`, which git never does.
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes)?;
            crate::rawarg::from_vec(bytes)
        } else {
            // `if (strbuf_read_file(&sb, logfile, 0) < 0) die_errno(_("could not
            // read log file '%s'"), logfile);` (builtin/commit.c) — `die_errno`,
            // so the bare strerror text follows and the status is 128.
            match std::fs::read(f) {
                Ok(bytes) => crate::rawarg::from_vec(bytes),
                Err(e) => {
                    deferred_fatal.get_or_insert_with(|| {
                        format!(
                            "could not read log file '{f}': {}",
                            crate::external::strerror(&e)
                        )
                    });
                    String::new()
                }
            }
        };
        messages.push(content);
    }

    // A `-m`/`--message`/`-F` value is validated now; without one, the message is
    // captured from the editor below (or reused via `-C`), but only once we know
    // there is something to commit (git opens the editor only then).
    let mut from_flags = !messages.is_empty();
    let mut message = messages.join("\n\n");
    if from_flags {
        // An empty `-m` is *not* refused here. git has one empty-message check and it is
        // `message_is_empty(&sb, cleanup_mode)` at the end of `prepare_to_commit()`
        // (builtin/commit.c:1906-1909) — by which point `prepare_index()` has already
        // built and written the tree, which is why `git commit -m ''` leaves a tree
        // object behind that this port's early refusal never created.
        //
        // Match git's on-disk message, which is newline-terminated — but only for
        // `-m`, whose `opt_parse_m()` appends the newline itself. A `-F` message
        // is `strbuf_read_file()`'s bytes verbatim, and git adds nothing to them;
        // under `--cleanup=verbatim` that missing byte is the whole difference
        // between two commit ids. (`-m` and `-F` cannot both be given.)
        if logfile_arg.is_none() && !message.ends_with('\n') {
            message.push('\n');
        }
    }

    // `-C` (unlike `-c`), resolved by `read_commit_message()` above, supplies the
    // message directly, with no editor.
    if let Some(rc) = &reuse_commit {
        if !reedit && !from_flags {
            message = crate::rawarg::from_bytes(rc.message_raw()?).into_owned();
            if !message.ends_with('\n') {
                message.push('\n');
            }
            from_flags = true;
        }
    }

    // --- `--squash` / `--fixup`: autosquash-formatted messages -----------
    // Port of the message shaping in `prepare_to_commit()`/`cmd_commit()`
    // (builtin/commit.c). The subject is git's folded `%s` of the referenced
    // commit. `--fixup` (default) writes `fixup! <subject>` and skips the
    // editor; `--squash` writes `squash! <subject>` and opens the editor unless
    // a `-m` body is given; `--fixup=amend:` writes `amend! <subject>` followed
    // by the whole original message and allows an empty change so a later
    // rebase can reword. `squash_fixup_seed`, when set, seeds the editor path.
    let mut squash_fixup_seed: Option<String> = None;
    // `--squash`'s `squash! <subject>\n\n` alone, when no `-m`/`-F`/`-c`/`-C`/
    // `--amend` message follows it in the buffer: the rest of the buffer then
    // comes from `MERGE_MSG`, `SQUASH_MSG` or the template, as for any commit.
    let mut squash_prefix: Option<String> = None;
    if let Some(spec) = &squash_arg {
        // `prepare_to_commit()` does the lookup, after `prepare_index()` has reported
        // unmatched pathspecs, so its death is deferred like an unreadable `-F`.
        'squash: {
        // `-c`/`-C` is *not* refused alongside `--squash`: measured against git
        // 2.55.0, `commit -C HEAD --squash HEAD` records the message
        // `squash! <subject>` and takes only its authorship from the reused
        // commit — the `squash!` subject is inserted before every other message
        // option contributes, and `squash_fixup_seed` outranks `reuse_commit`
        // when the editor buffer is built.
        // ```c
        // c = lookup_commit_reference_by_name(squash_message);
        // if (!c)
        //         die(_("could not lookup commit '%s'"), squash_message);
        // ```
        // (builtin/commit.c:794-796.)
        let c = match lookup_commit_reference_by_name(&repo, spec.as_str()) {
            Some(c) => c,
            None => {
                deferred_fatal.get_or_insert_with(|| format!("could not lookup commit '{spec}'"));
                break 'squash;
            }
        };
        let subject = folded_subject(&crate::rawarg::from_bytes(c.message_raw()?));
        // `use_message` as `parse_and_validate_options()` left it: `-c`/`-C`, or
        // the `HEAD` an `--amend` without `--fixup` implies (builtin/commit.c:1351-1354).
        let use_message: Option<&str> = match (&reuse_arg, amend && fixup_arg.is_none()) {
            (Some(r), _) => Some(r.as_str()),
            (None, true) => Some("HEAD"),
            (None, false) => None,
        };
        // ```c
        // if (use_message && !strcmp(use_message, squash_message))
        //         strbuf_addstr(&sb, "squash! ");
        // else
        //         repo_format_commit_message(…, c, "squash! %s\n\n", &sb, &ctx);
        // ```
        // (builtin/commit.c:784-799.) The subject is inserted first and every
        // other message option appends to it.
        let prefix = match use_message == Some(spec.as_str()) {
            true => "squash! ".to_string(),
            false => format!("squash! {subject}\n\n"),
        };
        if from_flags {
            // A `-m`/`-F` body, or the `-C` message whole: git's `use_message` arm
            // is `buffer = strstr(use_message_buffer, "\n\n"); if (buffer)
            // strbuf_addstr(&sb, skip_blank_lines(buffer + 2));`, and
            // `use_message_buffer` is the raw commit, so that `"\n\n"` ends the
            // headers and the whole message follows.
            let body = std::mem::take(&mut message);
            message = format!("{prefix}{body}");
        } else {
            // `-c` and `--amend` reach the same `use_message` arm with the editor
            // still open.
            //
            // With no `use_message` either, the prefix is all `--squash` adds:
            // the `else if` chain below it still runs, so a `MERGE_MSG`, a
            // `SQUASH_MSG` or the template follows it (builtin/commit.c:855-887).
            match use_message {
                Some(name) => {
                    let reused = match lookup_commit_reference_by_name(&repo, name) {
                        Some(rc) => {
                            let raw = rc.message_raw()?.to_owned();
                            crate::rawarg::from_bytes(super::rebase_todo::skip_blank_lines(&raw)).into_owned()
                        }
                        None => String::new(),
                    };
                    squash_fixup_seed = Some(format!("{prefix}{reused}"));
                }
                None => squash_prefix = Some(prefix),
            }
        }
        }
    }
    if let Some(raw) = &fixup_arg {
        'fixup: {
        // `-c`/`-C`/`-F` are rejected with `--fixup` in every form.
        if reuse_arg.is_some() || logfile_arg.is_some() {
            crate::git_fatal!("options '-c/-C/-F' and '--fixup' cannot be used together");
        }
        // Parse `[(amend|reword):]<commit>`: only a leading run of alpha
        // characters immediately followed by `:` is treated as a suboption.
        let bytes = raw.as_bytes();
        let alpha = bytes.iter().take_while(|b| b.is_ascii_alphabetic()).count();
        let (fixup_spec, fixup_prefix): (&str, &str) =
            if alpha > 0 && bytes.get(alpha) == Some(&b':') {
                let sub = &raw[..alpha];
                let commit = &raw[alpha + 1..];
                match sub {
                    // `reword:` shapes its message exactly like `amend:` — git
                    // assigns it the same `fixup_prefix` — and differs only in
                    // the `allow_empty`/`only` pair set during option parsing.
                    "amend" | "reword" => (commit, "amend"),
                    _ => crate::git_fatal!("unknown option: --fixup={sub}:{commit}"),
                }
            } else {
                (raw.as_str(), "fixup")
            };
        // ```c
        // commit = lookup_commit_reference_by_name(fixup_commit);
        // if (!commit)
        //         die(_("could not lookup commit '%s'"), fixup_commit);
        // ```
        // (builtin/commit.c:829-831.)
        let c = match lookup_commit_reference_by_name(&repo, fixup_spec) {
            Some(c) => c,
            None => {
                deferred_fatal.get_or_insert_with(|| format!("could not lookup commit '{fixup_spec}'"));
                break 'fixup;
            }
        };
        let subject = folded_subject(&crate::rawarg::from_bytes(c.message_raw()?));
        if fixup_prefix == "fixup" {
            // Default `--fixup`: no editor; a `-m` body follows the subject line.
            message = if from_flags {
                format!("fixup! {subject}\n\n{message}")
            } else {
                format!("fixup! {subject}\n")
            };
            from_flags = true;
        } else {
            // `--fixup=amend:` — incompatible with `-m`, allows an empty change,
            // and carries the original message (its body only when the original
            // is itself an `amend!` commit, mirroring `prepare_amend_commit()`).
            //
            // `die(_("options '%s' and '%s:%s' cannot be used together"), "-m",
            // "--fixup", fixup_message)` (builtin/commit.c:851-853), where
            // `fixup_message` has been cut at the colon (:1392-1393), so it names
            // the suboption as typed: `--fixup:amend` or `--fixup:reword`.
            // `prepare_to_commit()` is where it dies, after `prepare_index()` has
            // reported an unmatched pathspec, so the death is deferred like the
            // lookups above.
            if from_flags {
                let sub = &raw[..alpha];
                deferred_fatal.get_or_insert_with(|| {
                    format!("options '-m' and '--fixup:{sub}' cannot be used together")
                });
                break 'fixup;
            }
            allow_empty = true;
            let orig = crate::rawarg::from_bytes(c.message_raw()?).into_owned();
            let carried = if subject_line(&orig).starts_with("amend!") {
                message_body(&orig)
            } else {
                orig
            };
            squash_fixup_seed = Some(format!("amend! {subject}\n\n{carried}"));
        }
        }
    }
    // `--date=<date>` overrides the author date. `parse_force_date()` (builtin/commit.c:614)
    // tries `parse_date()` first and only falls back to `approxidate_careful()`, failing when
    // that reports an error — so `--date=0` is the current time, not the epoch.
    //
    // `determine_author_info()` runs it from inside `prepare_to_commit()`, after
    // the index has been refreshed and the tree written, so an unparsable date is
    // deferred with the same mechanism an unreadable `-F` file is.
    // `determine_author_info()` dies over an unparsable `--date` itself
    // (builtin/commit.c:676-679), ahead of the `-F` read and the lookups the rest of
    // `prepare_to_commit()` makes, so it is kept apart from them as well.
    let mut date_fatal: Option<String> = None;
    let date_override: Option<gix::date::Time> = match &date_arg {
        Some(d) => match crate::date::parse_date_basic(d) {
            Some(time) => Some(time),
            None => match crate::date::approxidate_careful(d) {
                // `strbuf_addf(out, "%lu", t)` behind the `@`: a bare timestamp with
                // no zone, which `fmt_ident()`'s own `parse_date()` then places at
                // the local UTC offset of that moment (date.c:933-943), so
                // `--date="1 day ago"` is stamped `-0500` in New York, not `+0000`.
                (seconds, false) => crate::date::parse_date_basic(&format!("@{seconds}")),
                (_, true) => {
                    deferred_fatal.get_or_insert_with(|| format!("invalid date format: {d}"));
                    date_fatal = Some(format!("invalid date format: {d}"));
                    None
                }
            },
        },
        None => None,
    };

    let hash = repo.object_hash();

    // git's `COMMIT_NORMAL` staging is written into `index.lock` and only renamed
    // over the real index by `commit_index_files()`; every earlier exit — a
    // `pre-commit` hook that refuses, an empty message, an editor that fails —
    // reaches `rollback_index_files()` and the lock is discarded, so the real index
    // never saw the staging at all (builtin/commit.c:217-247). This port cannot
    // hand a hook `.git/index.lock` (see the `index_file` comment below), so it
    // writes the real index and parks a copy of the original to put back instead.
    let mut staged_index = match all || include_flag {
        true => Some(StagedIndex::hold(&repo)?),
        false => None,
    };
    // --- `-a`/`--all`: auto-stage tracked modifications and deletions -----
    // Runs under the same lock, and writes the index through before the tree is
    // built so the on-disk index and the commit agree even if we bail later.
    if all {
        stage_tracked_changes(&repo)?;
    }
    // --- `-i`/`--include <paths>`: stage the named paths, then commit it all ---
    // git's `prepare_index` treats `also && pathspec.nr` exactly like `-a`: the
    // paths are added to the real index up front and the commit is a normal,
    // whole-index commit afterward.
    if include_flag {
        let mut index = crate::index_open::or_empty(&repo)?;
        include_stage(&repo, &pathspecs, &index)?.apply_to(&mut index);
        // Same `cache_tree_update(WRITE_TREE_SILENT)` as `-a`: `also && pathspec.nr`
        // shares the branch (builtin/commit.c:455-461).
        super::write_tree::write_cache_tree_only(&repo, &mut index);
        // `-i` writes the real index through `write_locked_index()`
        // (builtin/commit.c:454-465), so the repository's index-write settings apply:
        // `do_write_index()` takes `skip_hash` from the settings block for every
        // index it serialises (read-cache.c:2830-2831).
        crate::index_racy::write(&repo, &mut index)?;
    }

    // --- build a tree object from the index ------------------------------
    // The as-is branch's `refresh_cache_or_die()` is the first attribute lookup when an
    // entry is racily clean: a bad `--attr-source` / `GIT_ATTR_SOURCE` dies there, after
    // `refresh_index()` has reported the unmerged paths it walked past (stdout, flushed at
    // `exit()` like `die_resolve_conflict`) — see
    // [`super::read_tree::StatCtx::refresh_dies_on_attr_source`].
    if !all && !include_flag && !only_mode {
        let index = crate::index_open::or_empty(&repo)?;
        if let Some(death) =
            super::read_tree::StatCtx::refresh_dies_on_attr_source(&repo, &index, |_| true)?
        {
            crate::cstdio::defer();
            for path in &death.unmerged {
                crate::cstdio::println!("U\t{path}");
            }
            return death.die();
        }
    }
    // A freshly-init'd repo has no index file yet, which is an empty index — git's
    // root empty commit (`commit --allow-empty` on a fresh repo) then produces the
    // empty tree instead of failing to open a file that isn't there.
    let mut index = crate::index_open::or_empty(&repo)?;

    // Refuse while conflicts are staged, exactly as git does — `refresh_cache_or_die()`
    // reports every unmerged path and then `die_resolve_conflict("commit")`.
    if index
        .entries()
        .iter()
        .any(|e| e.stage() != gix::index::entry::Stage::Unconflicted)
    {
        return Ok(die_resolve_conflict(&index));
    }

    // The as-is branch of `prepare_index()` — `if (!only && !pathspec.nr)`:
    //
    // ```c
    // repo_hold_locked_index(the_repository, &index_lock, LOCK_DIE_ON_ERROR);
    // refresh_cache_or_die(refresh_flags);
    // if (the_repository->index->cache_changed
    //     || !cache_tree_fully_valid(the_repository->index->cache_tree))
    //         cache_tree_update(the_repository->index, WRITE_TREE_SILENT);
    // if (write_locked_index(the_repository->index, &index_lock,
    //                        COMMIT_LOCK | SKIP_IF_UNCHANGED))
    //         die(_("unable to write new index file"));
    // commit_style = COMMIT_AS_IS;
    // ```
    //
    // (builtin/commit.c:482-493.) `COMMIT_LOCK` is what makes this branch different
    // from the other two: the refreshed index and its rebuilt cache-tree are
    // committed *here*, before any hook runs, and `rollback_index_files()` for
    // `COMMIT_AS_IS` is a no-op (`:220`). So `git add <path> && git commit` whose
    // `pre-commit` hook then refuses still leaves the index with a valid cache-tree
    // and the tree objects in the store — measured as `TREE:53(<root>=5/1:4d77229a…)`
    // where this port used to leave `<root>=-1/1`, because it only rebuilt the
    // cache-tree past the hook, on the way to the commit it never made.
    if !all && !include_flag && !only_mode {
        prepare_index_cache_tree(&repo, &mut index)?;
        // `SKIP_IF_UNCHANGED` skips only an index whose `cache_changed` is zero, and the
        // `UNTRACKED_CHANGED` bit `tweak_untracked_cache()` sets on the read counts: a
        // cache `core.untrackedCache` just created or dropped is written here.
        if index.untracked_changed() {
            crate::index_racy::write(&repo, &mut index)?;
        }
    }

    // --- `prepare_index()`'s return value: the index this commit is built from ---
    // git's `prepare_index()` hands `prepare_to_commit()` a *path*, and every hook
    // on the commit path is pointed at it through `GIT_INDEX_FILE`
    // (`commit.c:1994`). Which path depends on the mode, measured against git
    // 2.55.0 by a `pre-commit` hook that echoes `$GIT_INDEX_FILE`:
    //
    // ```text
    // git commit            .git/index                 COMMIT_AS_IS  (commit.c:493)
    // git commit --amend    .git/index                 COMMIT_AS_IS  (commit.c:493)
    // git commit -a         .git/index.lock            COMMIT_NORMAL (commit.c:468)
    // git commit -i <path>  .git/index.lock            COMMIT_NORMAL (commit.c:468)
    // git commit --only <p> .git/next-index-<pid>.lock COMMIT_PARTIAL(commit.c:554)
    // ```
    //
    // A partial commit gets a whole temporary index of its own — HEAD's tree with
    // only the named paths swapped in — and the commit is built from *that*, never
    // from the real index; [`PartialIndex`] is that file.
    let mut partial = if only_mode {
        Some(PartialIndex::prepare(&repo, &pathspecs)?)
    } else {
        None
    };
    // Absolute, because the hook is spawned with its cwd moved to the top of the
    // work tree while zvcs stays where it was invoked ([`crate::hooks::absolutize`]).
    //
    // `-a`/`-i` are `COMMIT_NORMAL`, whose `prepare_index()` returns
    // `get_lock_file_path(&index_lock)` — `<git-dir>/index.lock`
    // (builtin/commit.c:451) — so every hook on that path sees the *lock*, not
    // `.git/index`. [`HookIndexLock`] is that file: this port cannot hold the
    // lock across the whole command the way git does (its own index writes take
    // the same `O_EXCL` path through gitoxide), so the lock exists exactly around
    // each hook and the hook's staging is replayed into the real index on
    // release, which is what git's `commit_lock_file(&index_lock)` does with it.
    let normal_lock = (all || include_flag) && partial.is_none() && repo.index_path().exists();
    let index_file: std::path::PathBuf = match &partial {
        Some(p) => crate::hooks::absolutize(&p.path),
        None if normal_lock => {
            crate::hooks::absolutize(&repo.index_path().with_file_name("index.lock"))
        }
        // `COMMIT_AS_IS` — a plain `git commit` or `--amend` — whose
        // `prepare_index()` returns `get_index_file()` instead (builtin/commit.c:493).
        None => crate::hooks::absolutize(&repo.index_path()),
    };
    // The same file as git names it in the hooks' `GIT_INDEX_FILE`
    // (`run_commit_hook()`, commit.c:1994): a lock by the absolute name
    // `lock_file()` gave it — `absolute_path()` of `<index>.lock` or of
    // `git_path("next-index-<pid>")` + `.lock` (builtin/commit.c:541-554) — and
    // the plain index as `repo_get_index_file()` spells it, `.git/index`.
    let hook_index: std::path::PathBuf = match &partial {
        Some(p) => crate::setup::absolute_path_spelled(
            &repo,
            &crate::setup::git_path_spelled(&repo, &p.path.file_name().unwrap_or_default().to_string_lossy()),
        ),
        None if normal_lock => {
            let mut lock = crate::setup::index_file_spelled(&repo).into_os_string();
            lock.push(".lock");
            crate::setup::absolute_path_spelled(&repo, std::path::Path::new(&lock))
        }
        None => crate::setup::index_file_spelled(&repo),
    };

    // git decides *once* whether an editor is used: a `-m`/`-F`/`-C` message
    // source turns it off, then an explicit `-e`/`--no-edit` overrides that. The
    // answer picks the default cleanup mode and what every commit hook is told
    // through `GIT_EDITOR`, so it is computed before the first of them.
    let no_edit = edit_flag == Some(false);
    let use_editor = match edit_flag {
        Some(v) => v,
        None => !from_flags,
    };
    // "This checks and barfs if author is badly specified": `determine_author_info()`
    // opens `prepare_to_commit()` (builtin/commit.c:777-778), after `prepare_index()`
    // and ahead of the `pre-commit` hook; its `die()` rolls the staging back.
    // Inside it the `--date` parse comes first, then `fmt_ident(name, email,
    // WANT_AUTHOR_IDENT, date, IDENT_STRICT)` (builtin/commit.c:676-684), whose name
    // and email are the reused commit's or `--author`'s when either named one, and
    // whose date is the reused commit's, else `--date`'s, else `GIT_AUTHOR_DATE` —
    // the only one `fmt_ident()` can refuse (ident.c:531-536).
    if let Some(msg) = date_fatal {
        crate::git_fatal!("{msg}");
    }
    let author_refusal = if author_message {
        None
    } else if author_arg.is_some() {
        match date_override {
            Some(_) => None,
            None => crate::ident_date_strict("Author"),
        }
    } else {
        author_refusal.filter(|refusal| !(refusal.is_date() && date_override.is_some())).cloned()
    };
    if let Some(refusal) = author_refusal {
        return Ok(refusal.die());
    }
    // `--author="Name <email>"` overrides the author identity. The author *date*
    // is unchanged: HEAD's on an amend (git preserves it), the configured author
    // time (now / GIT_AUTHOR_DATE) on a new commit.
    //
    // Resolved here rather than at the write, because `prepare_to_commit()`'s
    // editor block names the author (builtin/commit.c:998-1004) — git has had it
    // since `determine_author_info()` ran inside `parse_and_validate_options()`,
    // long before the template.
    let author_override: Option<(String, String)> = match &author_arg {
        Some(a) => Some(parse_author_ident(a)?),
        None => None,
    };

    // The effective author identity, computed once as an owned signature so its
    // parts outlive the write. Precedence for the base: `--reset-author` → config
    // identity; `-C`/`-c` → the reused commit; `--amend` → HEAD; else config.
    // `--author` then swaps name/email, `--date` the time. `None` means no
    // override — the plain `repo.commit()` fast path (config author + canonical
    // reflog) runs unchanged, so a bare `git commit` is byte-for-byte as before.
    // Concluding a cherry-pick, revert or rebase pick keeps the *picked* commit's
    // authorship — git's `author_message = "CHERRY_PICK_HEAD"`, which outranks
    // `-C`/`-c` and is disarmed only by `--reset-author`.
    let cherry_author: Option<gix::actor::Signature> =
        match (whence.is_cherry_pick() || whence.is_rebase()) && !reset_author {
            true => match read_state_oid(&repo, "CHERRY_PICK_HEAD") {
                Some(id) => Some(repo.find_commit(id)?.author()?.to_owned()?),
                None => None,
            },
            false => None,
        };
    let needs_author = amend
        || reset_author
        || author_override.is_some()
        || date_override.is_some()
        || reuse_commit.is_some()
        || cherry_author.is_some();
    let cfg_author = || -> Result<gix::actor::Signature> {
        Ok(repo
            .author()
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("unable to determine author identity"))?
            .to_owned()?)
    };
    let author_owned: Option<gix::actor::Signature> = if needs_author {
        let mut base = if reset_author {
            cfg_author()?
        } else if let Some(a) = &cherry_author {
            a.clone()
        } else if let Some(rc) = &reuse_commit {
            rc.author()?.to_owned()?
        // `--amend` names `HEAD` as `author_message` only through the
        // `use_message = "HEAD"` it implies without `--fixup`
        // (builtin/commit.c:1353-1363); `--amend --fixup=<c>` composes a new author.
        // `current_head` is read before any hook runs (builtin/commit.c:1812-1816).
        } else if let (true, Some(hc), None) = (amend, repo.head_commit().ok(), &fixup_arg) {
            hc.author()?.to_owned()?
        } else {
            cfg_author()?
        };
        if let Some((name, email)) = &author_override {
            base.name = name.as_str().into();
            base.email = email.as_str().into();
        }
        if let Some(t) = date_override {
            base.time = t;
        }
        Some(base)
    } else {
        None
    };
    // ```c
    // export_one("GIT_AUTHOR_NAME", author.name_begin, author.name_end, 0);
    // export_one("GIT_AUTHOR_EMAIL", author.mail_begin, author.mail_end, 0);
    // export_one("GIT_AUTHOR_DATE", author.date_begin, author.tz_end, '@');
    // ```
    // (builtin/commit.c:686-688.) `determine_author_info()` `setenv()`s the
    // ident it settled on, so `pre-commit`, `prepare-commit-msg`, `commit-msg`,
    // `post-commit` and the editor all see the author the commit records, the
    // date as `@<seconds> <tz>`. The guard puts the old values back when this
    // function returns, which is when the `git commit` child stock spawns for
    // `rebase` and the sequencer would exit.
    let _author_env = match &author_owned {
        Some(a) => Some(a.clone()),
        None => cfg_author().ok(),
    }
    .map(|a| ExportedAuthor::export(&a));

    // `pre-commit` runs before the commit is built; a non-zero exit aborts it
    // (the hook prints its own diagnostics, so we exit quietly). `--no-verify`
    // skips it, as it does `commit-msg`.
    if verify {
        // `run_commit_hook(use_editor, index_file, &invoked_hook, "pre-commit",
        // NULL)` (builtin/commit.c:780-781) — `GIT_EDITOR=:` when no editor will be
        // launched, as for every commit hook (commit.c:2006-2007).
        let mut env: Vec<(&str, &std::path::Path)> = vec![("GIT_INDEX_FILE", hook_index.as_path())];
        if !use_editor {
            env.push(("GIT_EDITOR", std::path::Path::new(":")));
        }
        let hook = HookIndexLock::around(&repo, normal_lock, "pre-commit", &index_file, || {
            crate::hooks::run_with_env(&repo, "pre-commit", &[], None, &env)
        })?;
        if !hook.ok {
            return Ok(ExitCode::from(1));
        }
        // ```c
        // if (!no_verify && invoked_hook) {
        //         /*
        //          * Re-read the index as the pre-commit-commit hook was invoked
        //          * and could have updated it. We must do this before we invoke
        //          * the editor and after we invoke run_status above.
        //          */
        //         discard_index(the_repository->index);
        // }
        // read_index_from(the_repository->index, index_file, repo_get_git_dir(the_repository));
        // ```
        //
        // (builtin/commit.c:1101-1109.) The `read_index_from()` call is
        // unconditional but returns immediately while the index is still loaded
        // (`read-cache.c:2371-2372`, and `do_read_index` again at `:2225-2226`), so
        // the `discard_index()` above it is the entire mechanism: a hook that ran
        // invalidates what was read, and nothing else does. Without it the
        // auto-formatter pattern — reformat, `git add`, exit 0 — silently loses the
        // hook's staging, because the tree is built from the index as it was read
        // *before* the hook.
        //
        // The re-read is from `index_file`, not from `.git/index`, which is why
        // this is not a plain "re-open the index": under `--only` the hook staged
        // into the temporary index and that is what the commit must pick up.
        //
        // It keys on `invoked_hook`, so a repository with no `pre-commit` hook does
        // not pay for a second decode of its index.
        //
        // `pre-commit` is the only hook on the commit path that gets this: git's
        // `prepare-commit-msg` (`commit.c:1116`) and `commit-msg` (`:1133`) both run
        // *after* the `cache_tree_update()` at `:1111` has already built the tree,
        // and `discard_index()` appears nowhere between them — measured, a
        // `commit-msg` hook that runs `git add` leaves the path staged but out of
        // the commit.
        if hook.invoked {
            match &mut partial {
                Some(p) => p.reread(&repo)?,
                None => index = crate::index_open::or_empty(&repo)?,
            }
        }
    }

    // The tree a commit records *is* the index's cache-tree root:
    // `commit_tree_extended(..., &the_repository->index->cache_tree->oid, ...)`
    // (builtin/commit.c:1938), fed by the `cache_tree_update()` that
    // `prepare_to_commit()` runs over the index it just read (builtin/commit.c:1111).
    //
    // The as-is path of `prepare_index()` (builtin/commit.c:482-491) is what decides
    // whether the index file is rewritten: it updates the cache-tree when the index
    // changed *or* the cache-tree is not fully valid, and `cache_tree_update()`
    // setting `CACHE_TREE_CHANGED` is then what gets past the `SKIP_IF_UNCHANGED`
    // guard in `write_locked_index()` (read-cache.c:3333). Everything before this
    // point has already written whatever it staged (`-a` through
    // `stage_tracked_changes()`, `-i` through `include_stage()`) and re-read it, so
    // the in-memory index equals the on-disk one and git's `cache_changed` is zero:
    // the condition reduces to "the cache-tree is not fully valid", which
    // [`super::write_tree::refresh_cache_tree`] tests and acts on. A commit that
    // follows a `git add` therefore rewrites the index — the `add` invalidated the
    // root — while a second `commit --allow-empty` in a row leaves it alone.
    //
    // In pathspec-limited ("only") mode the tree comes from HEAD's tree with only
    // the listed paths swapped for their worktree content instead — see
    // [`PartialIndex`], which also stages those paths into the real index — but
    // only once the commit has actually been recorded, so it stays borrowed here.
    //
    // A tree that cannot be built is not reported here: `prepare_index()`'s
    // `cache_tree_update(..., WRITE_TREE_SILENT)` (builtin/commit.c:488) fails
    // quietly, and the loud `cache_tree_update(the_repository->index, 0)` that says
    // so comes at :1111, after the message is on disk and the `!committable` guard
    // has passed. The failure is held in `tree_build` until that point.
    let tree_build: std::result::Result<ObjectId, gix::index::extension::tree::update::Error> =
        if let Some(partial) = &partial {
            Ok(partial.tree(&repo)?)
        } else {
            super::write_tree::refresh_cache_tree(&repo, &mut index, false)?
        };

    // The point `prepare_to_commit()` starts at: the index is refreshed, and
    // everything it dies over dies from here on. An unreadable `-F` file or an
    // unparsable `--date` is one of those, and the objects and index above stay
    // behind exactly as stock leaves them.
    if let Some(msg) = deferred_fatal {
        crate::git_fatal!("{msg}");
    }

    // --- parents ---------------------------------------------------------
    // `--amend` replaces HEAD: the new commit takes HEAD's *parents*, and the
    // summary/nothing-to-commit checks compare against HEAD's first parent tree,
    // not HEAD itself.
    let mut head = repo.head()?;
    let head_tip = head.try_peel_to_id()?.map(|id| id.detach());
    let amend_head = if amend {
        // `die(_("You have nothing to amend."))` (builtin/commit.c), so this is a
        // `fatal:` at 128 rather than this port's own error voice at 1.
        let Some(hid) = head_tip else {
            crate::git_fatal!("You have nothing to amend.");
        };
        Some(repo.find_commit(hid)?)
    } else {
        None
    };
    // Concluding a merge appends every id in `MERGE_HEAD` after `HEAD`, so the
    // commit records *both* sides. Without this the second parent is silently
    // dropped and the merge never happened as far as history is concerned.
    let parents: Vec<ObjectId> = match &amend_head {
        Some(hc) => hc.parent_ids().map(|id| id.detach()).collect(),
        None if whence == Whence::Merge => {
            let mut p: Vec<ObjectId> = head_tip.into_iter().collect();
            p.extend(read_merge_heads(&repo)?);
            // `MERGE_MODE` holding `no-ff` means the user asked for a merge commit
            // even where one side already contains the other, so the redundant
            // parent is kept; otherwise `reduce_heads_replace()` prunes it.
            let no_ff = std::fs::read(repo.git_dir().join("MERGE_MODE"))
                .map(|b| b == b"no-ff")
                .unwrap_or(false);
            if no_ff { p } else { reduce_heads(&repo, p)? }
        }
        None => head_tip.into_iter().collect(),
    };
    // git's `initial_commit`, which is `!current_head` — whether `HEAD` existed
    // *before* this command, not whether the commit being written has parents.
    // The two differ for `--amend` of a root commit: the result has no parent, but
    // `HEAD` was there, so git prints neither `(root-commit)` in the summary nor
    // "Initial commit" in the status block.
    let is_root = head_tip.is_none();
    // git's `log_tree_commit()` prints no diff for a commit with several parents,
    // so `print_commit_summary()` degenerates to the headline for a merge.
    let is_merge_commit = parents.len() > 1;

    let parent_tree_id = match parents.first() {
        Some(p) => Some(repo.find_commit(*p)?.tree_id()?.detach()),
        None => None,
    };

    let snap = repo.config_snapshot();
    // git's `committable`: whether the index records something the parent does
    // not. `prepare_to_commit()` learns it while writing the message — from
    // `run_status()` into `COMMIT_EDITMSG` when an editor gets the status block
    // (builtin/commit.c:1025), from `index_differs_from()` otherwise (:1062) — and
    // tests it only once the message is on disk (:1081), so the guard sits below.
    // A tree that could not be built names an index entry whose object is gone,
    // which no intact parent tree holds: that index differs, and the commit goes
    // on to the :1111 failure as stock's does.
    let unchanged = match &tree_build {
        Ok(tree_id) => match parent_tree_id {
            Some(pt) => pt == *tree_id,
            None => *tree_id == ObjectId::empty_tree(hash),
        },
        Err(_) => false,
    };

    // --- message: `prepare_to_commit()` -----------------------------------
    // `use_editor` and `no_edit` are settled above, before `pre-commit` runs.
    let cleanup = resolve_cleanup(cleanup_arg.as_deref(), &snap, use_editor)?;
    // `auto` is resolved to `#` at config time and only becomes something else
    // once `prepare_to_commit()` can see the message body, below.
    let (mut comment, comment_char_is_auto) = comment_prefix_full(&snap);
    // `-v`/`--verbose` (`commit.verbose`) appends the staged diff under a cut line.
    let verbose = resolve_verbose(verbose, &snap);
    // `--status`/`--no-status`, defaulting to `commit.status` (git's `include_status`).
    let include_status = status_flag.unwrap_or_else(|| snap.boolean("commit.status") != Some(false));
    // `-t`/`--template <file>` beats `commit.template`; both seed the buffer and
    // both arm git's `template_untouched()` abort.
    let template_file: Option<std::path::PathBuf> = match &template_arg {
        Some(t) => Some(expand_tilde(t)),
        None if template_assigned => None,
        None => snap.string("commit.template").map(|v| expand_tilde(&v.to_string())),
    };

    // `prepare_to_commit()`'s message sources that sit below `-m`/`-F`/`-C`/
    // `--fixup` and above `commit.template`: `MERGE_MSG` — git's own
    // "Merge branch ..." headline plus the commented conflict list — with
    // `SQUASH_MSG` prepended when a `merge --squash` produced one, or `SQUASH_MSG`
    // on its own. Without this a concluded merge would be committed under an
    // empty (or template) message rather than the one the merge prepared.
    let merge_msg = std::fs::read_to_string(repo.git_dir().join("MERGE_MSG")).ok();
    let squash_msg = std::fs::read_to_string(repo.git_dir().join("SQUASH_MSG")).ok();
    let merge_msg_seed: Option<String> = match (&merge_msg, &squash_msg) {
        (Some(m), Some(s)) => Some(format!("{s}{m}")),
        (Some(m), None) => Some(m.clone()),
        (None, Some(s)) => Some(s.clone()),
        (None, None) => None,
    };

    // The buffer git hands the editor (and, without one, the message itself).
    let mut buf = if from_flags {
        message.clone()
    // `--squash` and `--fixup=amend:` shape `sb` ahead of the `use_message`
    // arm an `--amend` reaches (builtin/commit.c:784-799, :825-856), so their
    // buffer wins over the amended commit's message even under `--no-edit`.
    } else if let Some(s) = &squash_fixup_seed {
        s.clone()
    } else if amend && no_edit {
        let mut m = crate::rawarg::from_bytes(amend_head
            .as_ref()
            .expect("amend implies HEAD")
            .message_raw()?).into_owned();
        if !m.ends_with('\n') {
            m.push('\n');
        }
        m
    } else if let Some(rc) = &reuse_commit {
        crate::rawarg::from_bytes(rc.message_raw()?).into_owned()
    } else if amend {
        crate::rawarg::from_bytes(amend_head
            .as_ref()
            .expect("amend implies HEAD")
            .message_raw()?).into_owned()
    } else if let Some(m) = &merge_msg_seed {
        m.clone()
    } else if let Some(path) = &template_file {
        // `if (strbuf_read_file(&sb, template_file, 0) < 0) die_errno(_("could not read
        // '%s'"), template_file);` (builtin/commit.c:883-885) — `die_errno`, so the
        // strerror text follows with no ` (os error N)` tail.
        match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) => crate::git_fatal!(
                "could not read '{}': {}",
                path.display(),
                crate::external::strerror(&e)
            ),
        }
    } else {
        String::new()
    };
    if let Some(prefix) = &squash_prefix {
        buf.insert_str(0, prefix);
    }
    // The template text as git compares it in `template_untouched()`: the file's
    // contents cleaned with the same mode, and only when it actually seeded `buf`.
    let template_seed: Option<String> = match (&template_file, from_flags) {
        (Some(path), false)
            if squash_fixup_seed.is_none()
                && reuse_commit.is_none()
                && !amend
                && merge_msg_seed.is_none() =>
        {
            Some(cleanup_message(
                &std::fs::read_to_string(path).unwrap_or_default(),
                &comment,
                cleanup,
                false,
            ))
        }
        _ => None,
    };

    // ```c
    // if (clean_message_contents)
    //         strbuf_stripspace(&sb, NULL);
    // ```
    //
    // (builtin/commit.c:924-925), with `clean_message_contents = (cleanup_mode !=
    // COMMIT_MSG_CLEANUP_NONE)` (:773) — turned back off by the one seed that
    // must reach the editor byte for byte, a `-t <file>` template (:887). The
    // `NULL` comment string means whitespace only: trailing blanks trimmed, runs
    // of blank lines collapsed, leading and trailing blank lines dropped.
    //
    // It runs before the sign-off and before the buffer is written, so this is
    // the text the editor, the hooks, `--trailer` and `template_untouched()` all
    // see. Without it `git commit -e -F <file>` opened the editor on the file's
    // own leading blank line, and every line of the block below it was one line
    // further down than git puts it.
    if cleanup != Cleanup::Verbatim && template_seed.is_none() {
        buf = cleanup_message(&buf, &comment, Cleanup::Whitespace, false);
    }

    // `-s`/`--signoff` appends `Signed-off-by:` *before* the buffer is written, so
    // the editor and the `--trailer` pass both see it — `append_signoff()`
    // (sequencer.c) called from `prepare_to_commit()`.
    if signoff {
        // `append_signoff()` names the committer through `fmt_name(WANT_COMMITTER_IDENT)`,
        // an `fmt_ident(…, IDENT_STRICT)` (sequencer.c:5814, ident.c:560-561): it
        // dies over the committer `:941` would refuse, with `COMMIT_EDITMSG` opened
        // (`fopen_for_writing()`, builtin/commit.c:911) and nothing written to it yet.
        if let Some(refusal) = committer_refusal {
            std::fs::write(repo.git_dir().join("COMMIT_EDITMSG"), b"")?;
            return Ok(refusal.die());
        }
        let committer = repo
            .committer()
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("unable to determine committer identity"))?;
        let ident = format!("{} <{}>", committer.name, committer.email);
        let ignore_footer = ignore_non_trailer(buf.as_bytes());
        append_signoff(&mut buf, &ident, ignore_footer, false);
    }

    // ```c
    // if (fwrite(sb.buf, 1, sb.len, s->fp) < sb.len)
    //         die_errno(_("could not write commit template"));
    // if (auto_comment_line_char)
    //         adjust_comment_line_char(&sb);
    // ```
    //
    // (builtin/commit.c:931-937.) Exactly here: after `-s` has appended its
    // trailer and before anything commented is added, so the character is chosen
    // against the user's text alone. It runs whether or not an editor will, since
    // the cleanup that follows uses the same character.
    if comment_char_is_auto {
        comment = adjust_comment_line_char(&buf)?;
    }
    // "This checks if committer ident is explicitly given" —
    // `git_committer_info(IDENT_STRICT)` (builtin/commit.c:940-941), right after the
    // template is written and before any hook sees the message. The template went
    // into `COMMIT_EDITMSG` at :931, and `die()`'s `exit()` flushes it there.
    if let Some(refusal) = committer_refusal {
        std::fs::write(repo.git_dir().join("COMMIT_EDITMSG"), crate::rawarg::to_bytes(&buf))?;
        return Ok(refusal.die());
    }

    // The commented help + status block, and the `-v` diff below the cut line, go
    // into the editor buffer only — git gates both on `use_editor && include_status`.
    // `git_path_commit_editmsg()`. zvcs never `chdir`s, so the file it writes is
    // reached through the absolute git directory; what the hooks are handed is
    // `msg_arg` below, git's own spelling.
    let msg_path: std::path::PathBuf = {
        let dir = repo.git_dir();
        let absolute = match dir.is_absolute() {
            true => dir.to_owned(),
            false => std::env::current_dir()?.join(dir),
        };
        // gix reports a discovered git directory as `./.git`; `normalize_path()`
        // drops the `.` on git's side, and `Components` does the same here.
        absolute.components().collect::<std::path::PathBuf>().join("COMMIT_EDITMSG")
    };
    // The `COMMIT_EDITMSG` argument `run_commit_hook()` hands `prepare-commit-msg`
    // and `commit-msg` (builtin/commit.c:1116-1117, :1133-1134) is
    // `git_path_commit_editmsg()` built on `repo->gitdir` as setup left it:
    // `.git/COMMIT_EDITMSG` from any subdirectory, `../.git/COMMIT_EDITMSG` for
    // `GIT_DIR=../.git` typed there.
    let msg_arg = crate::setup::git_path_spelled(&repo, "COMMIT_EDITMSG")
        .to_string_lossy()
        .into_owned();
    if use_editor && include_status {
        if !buf.is_empty() && !buf.ends_with('\n') {
            buf.push('\n');
        }
        // `author_date_is_interesting()` (builtin/commit.c:694) is
        // `author_message || force_date`, and `author_message` is set exactly
        // when the authorship is inherited rather than composed: `-C`/`-c`
        // (builtin/commit.c:1358-1363), the `use_message = "HEAD"` an `--amend`
        // without one implies (:1353-1354), or a cherry-pick / rebase pick
        // (:1365-1368) — each of them disarmed by `--reset-author`.
        let author_message = !reset_author
            && (reuse_commit.is_some()
                || (amend && fixup_arg.is_none())
                || whence.is_cherry_pick()
                || whence.is_rebase());
        let author = match &author_owned {
            Some(a) => a.clone(),
            None => cfg_author()?,
        };
        buf.push_str(&editor_status_block(
            &repo,
            &comment,
            cleanup,
            whence,
            &author,
            author_message || date_override.is_some(),
            allow_empty_message,
        )?);
        // `run_status(s->fp, index_file, prefix, 1, s)` (builtin/commit.c:1025): the
        // whole `wt_status_print()` body, commented, uncolored and hintless. Its own
        // closing section trailer is the block's last line. It prints into the
        // stream opened on `COMMIT_EDITMSG` at :911, so a `die()` while it collects
        // (an unreadable `diff.orderFile`) leaves everything written before it on
        // disk when `exit()` flushes that stream.
        let reference = match amend {
            true => super::status::Reference::AmendParent,
            false => super::status::Reference::Commit,
        };
        //
        // The status is `index_file`'s, so under `--only` it is taken over the
        // false index, as the refusal's `run_status()` below is.
        let block = {
            let _swap = match &partial {
                Some(p) => Some(IndexSwap::install(&repo, &p.index)?),
                None => None,
            };
            super::status::commit_template_block(
                reference,
                untracked_arg.as_deref(),
                &comment,
                verbose,
                // `s->added_cut_line`: the scissors line above this block, which
                // `--cleanup=scissors` already wrote (builtin/commit.c:963, :986).
                cleanup == Cleanup::Scissors,
                &mut buf,
            )
        };
        if let Err(e) = block {
            std::fs::write(&msg_path, crate::rawarg::to_bytes(&buf))?;
            return Err(e);
        }
    }
    std::fs::write(&msg_path, crate::rawarg::to_bytes(&buf))?;
    if !(use_editor && include_status) {
        // The other arm of that `if`: `index_differs_from(the_repository, parent,
        // &flags, 1)` (builtin/commit.c:1062), reached only when `parent` resolves
        // (:1037). Its `run_diff_index()` ends in `diffcore_std()`, whose order step
        // reads `diff.orderFile` as soon as the queue holds a pair
        // (diffcore-order.c:119-126) — which it does exactly when the index records
        // something the parent's tree does not.
        let differs = parent_tree_id.is_some() && !unchanged;
        let orderfile = super::status::configured_orderfile(&repo)?;
        super::status::diffcore_order_read(&repo, orderfile.as_deref(), differs)?;
    }

    // `--trailer <token>[(=|:)<value>]`, against the configuration read right
    // after option parsing.
    if let Some(cfg) = &trailer_config {
        apply_trailers(&msg_path, &trailer_args, cfg)?;
    }

    // --- nothing-to-commit guard -----------------------------------------
    // git's guard is `!committable && whence != FROM_MERGE && !allow_empty &&
    // !(amend && is_a_merge(current_head))` (builtin/commit.c:1081-1082), reached
    // after `pre-commit` (:780), the template write (:931), the committer check
    // (:941), the status block or `index_differs_from()` and `--trailer` (:1069),
    // and before `prepare-commit-msg` (:1116). So `commit -m x` with nothing
    // staged leaves `x` in `COMMIT_EDITMSG` and runs `pre-commit` but not
    // `prepare-commit-msg` or `commit-msg`.
    // Concluding a merge is exempt because resolving every conflict back to
    // `HEAD`'s content still has to record the merge, and *amending* a merge is
    // exempt for the same reason — the commit being rewritten is a merge, so it
    // stays one whatever its tree says.
    let amending_a_merge = amend && parents.len() > 1;
    if unchanged && !allow_empty && whence != Whence::Merge && !amending_a_merge {
        // `run_status(stdout, index_file, prefix, 0, s)` (builtin/commit.c:1085).
        // The refusal *is* a status report: git runs the engine `git status` runs,
        // over the index this commit would have used, on stdout — and only then
        // adds whatever advice the situation calls for on stderr. Nothing else is
        // printed for a plain empty commit, so this report is the whole message.
        //
        // An `--amend` refusal takes the same route: `s->amend`/`s->reference` were
        // set by `run_status()` long before the guard ran, so the report is the
        // `HEAD^1` one and only the advice underneath it differs. What git does
        // *not* do here is `die()` — the advice goes to stderr with no `fatal:` in
        // front of it and the exit code is 1, not 128.
        //
        // The long format is the only one reachable: a `--short`/`--porcelain`/
        // `-z` request has already turned the command into a dry run
        // (builtin/commit.c:1422-1423) and returned far above.
        //
        // `index_file` here is `prepare_index()`'s return value, so under `--only`
        // the report is taken over the *false* index — HEAD's tree with just the
        // named paths swapped in — and not over the repository's. That is what
        // makes `git commit -m x -- untouched.txt` in a repository with other
        // staged work say "Changes not staged for commit" about that work: the
        // false index holds HEAD's version of it, so it reads as a worktree-only
        // difference. The real index is never even written on this path, since git
        // reaches `rollback_index_files()` (builtin/commit.c:1845) instead of
        // `commit_index_files()`.
        let code = {
            let _swap = match &partial {
                Some(p) => Some(IndexSwap::install(&repo, &p.index)?),
                None => None,
            };
            refuse_nothing_to_commit(untracked_arg.as_deref(), amend, whence)?
        };
        return Ok(code);
    }

    // `if (cache_tree_update(the_repository->index, 0)) { error(_("Error building
    // trees")); return 0; }` (builtin/commit.c:1111-1114), and a
    // `prepare_to_commit()` that returns 0 makes `cmd_commit` exit 1.
    let tree_id: ObjectId = match tree_build {
        Ok(id) => id,
        Err(err) => {
            super::write_tree::report_tree_build_failure(&err);
            eprintln!("error: Error building trees");
            return Ok(ExitCode::from(1));
        }
    };

    // ```c
    // if (run_commit_hook(use_editor, index_file, NULL, "prepare-commit-msg",
    //                     git_path_commit_editmsg(), hook_arg1, hook_arg2, NULL))
    //         return 0;
    // ```
    //
    // (builtin/commit.c.) `prepare-commit-msg` is *not* one of the two hooks
    // `--no-verify` bypasses — that is `pre-commit` and `commit-msg` — so it runs
    // here on every path that reaches a message, right after the template is on
    // disk and before any editor opens. Its edits to `COMMIT_EDITMSG` are picked
    // up by the read below, and a non-zero exit abandons the commit (1).
    //
    // The two trailing arguments say where the message came from, in git's own
    // branch order; `run_commit_hook()` stops at the first `NULL`, so a source it
    // has no name for passes the file alone. It also tells the hook that no
    // editor will run, with `GIT_EDITOR=:`.
    {
        // `if (amend && !use_message && !fixup_message) use_message = "HEAD";`
        // (parse_and_validate_options), which is what makes a bare `--amend`
        // report itself as `commit HEAD` rather than as no source at all.
        let use_message: Option<String> = reuse_arg.clone().or(match amend && fixup_arg.is_none() {
            true => Some("HEAD".to_string()),
            false => None,
        });
        let (mut arg1, mut arg2): (Option<&str>, Option<String>) = if !messages.is_empty()
            && fixup_arg.is_none()
        {
            (Some("message"), None)
        } else if logfile_arg.is_some() {
            (Some("message"), None)
        } else if let Some(m) = &use_message {
            (Some("commit"), Some(m.clone()))
        } else if fixup_arg.is_some() {
            (Some("message"), None)
        } else if merge_msg.is_some() {
            // "prepend SQUASH_MSG here if it exists and a "merge --squash" was
            // originally performed" (builtin/commit.c:858-867).
            (Some(if squash_msg.is_some() { "squash" } else { "merge" }), None)
        } else if squash_msg.is_some() {
            (Some("squash"), None)
        } else if template_file.is_some() {
            (Some("template"), None)
        } else if whence == Whence::Merge {
            (Some("merge"), None)
        } else if whence.is_cherry_pick() {
            (Some("commit"), Some("CHERRY_PICK_HEAD".to_string()))
        } else {
            (None, None)
        };
        // `--squash` hijacks the message options, so git resets the args to say
        // so rather than to name whichever branch above happened to fire.
        if squash_arg.is_some() {
            arg1 = Some("message");
            arg2 = Some(String::new());
        }

        let mut hook_args: Vec<String> = vec![msg_arg.clone()];
        if let Some(a) = arg1 {
            hook_args.push(a.to_string());
            if let Some(b) = arg2 {
                hook_args.push(b);
            }
        }
        let borrowed: Vec<&str> = hook_args.iter().map(String::as_str).collect();
        let mut env: Vec<(&str, &std::path::Path)> =
            vec![("GIT_INDEX_FILE", hook_index.as_path())];
        let colon = std::path::Path::new(":");
        if !use_editor {
            env.push(("GIT_EDITOR", colon));
        }
        let outcome = HookIndexLock::around(
            &repo,
            normal_lock,
            "prepare-commit-msg",
            &index_file,
            || crate::hooks::run_with_env(&repo, "prepare-commit-msg", &borrowed, None, &env),
        )?;
        if !outcome.ok {
            return Ok(ExitCode::from(1));
        }
    }

    // ```c
    // if (launch_editor(git_path_commit_editmsg(), NULL, env.v)) {
    //         fprintf(stderr,
    //         _("Please supply the message using either -m or -F option.\n"));
    //         exit(1);
    // }
    // ```
    //
    // (builtin/commit.c:1119-1127.) The editor's own `error:` line is already on
    // stderr; this is the hint that follows it, and the status is 1 — not 128.
    // The editor is handed `GIT_INDEX_FILE=<index_file>` exactly as the hooks
    // are, with the lock that names in place while it runs.
    if use_editor {
        let env = [("GIT_INDEX_FILE", Some(hook_index.as_os_str()))];
        let edited = HookIndexLock::hold(&repo, normal_lock, &index_file, || {
            Ok(crate::editor::launch_editor(Some(&repo), &msg_path, &env))
        })?;
        if edited.is_err() {
            eprintln!("Please supply the message using either -m or -F option.");
            return Ok(ExitCode::from(1));
        }
    }

    // ```c
    // if (!no_verify &&
    //     run_commit_hook(use_editor, index_file, NULL, "commit-msg",
    //                     git_path_commit_editmsg(), NULL))
    //         return 0;
    // ```
    //
    // (builtin/commit.c:1130-1134.) It is the last thing `prepare_to_commit()`
    // does, so the hook reads `COMMIT_EDITMSG` exactly as the editor left it —
    // comments, status block and verbose patch included — and whatever it writes
    // back is what `cmd_commit` then reads and cleans (:1902-1905). Handing it a
    // pre-cleaned buffer instead hid the template from every hook and left the
    // cleaned message on disk in place of the edited one, which is what
    // `COMMIT_EDITMSG` is supposed to keep. The cleanup below is git's, in
    // memory, and never written back.
    //
    // Same `run_commit_hook()` as `prepare-commit-msg` above, so it gets the same
    // `GIT_INDEX_FILE` (commit.c:1744) and the same `GIT_EDITOR=:` when no editor
    // is in play (commit.c:1747-1748).
    if verify {
        let arg = msg_arg.clone();
        let mut env: Vec<(&str, &std::path::Path)> =
            vec![("GIT_INDEX_FILE", hook_index.as_path())];
        let colon = std::path::Path::new(":");
        if !use_editor {
            env.push(("GIT_EDITOR", colon));
        }
        let outcome = HookIndexLock::around(&repo, normal_lock, "commit-msg", &index_file, || {
            crate::hooks::run_with_env(&repo, "commit-msg", &[&arg], None, &env)
        })?;
        if !outcome.ok {
            return Ok(ExitCode::from(1));
        }
    }

    // `strbuf_read_file(&sb, git_path_commit_editmsg(), 0)` then
    // `cleanup_message(&sb, cleanup_mode, verbose)` (builtin/commit.c:1902-1906):
    // the buffer the hook left, cleaned for the object being written and for the
    // two refusals below it.
    message =
        cleanup_message(&crate::rawarg::from_vec(std::fs::read(&msg_path)?), &comment, cleanup, verbose > 0);

    // An untouched template aborts the commit — `template_untouched()`, which
    // compares the cleaned-up template against the cleaned-up result.
    if !allow_empty_message {
        if let Some(tmpl) = &template_seed {
            if template_untouched(&message, tmpl, cleanup, &comment) {
                eprintln!("Aborting commit; you did not edit the message.");
                return Ok(ExitCode::from(1));
            }
        }
    }
    // ```c
    // static int message_is_empty(const struct strbuf *sb,
    //                             enum commit_msg_cleanup_mode cleanup_mode)
    // {
    //         if (cleanup_mode == COMMIT_MSG_CLEANUP_NONE && sb->len)
    //                 return 0;
    //         return rest_is_empty(sb, 0);
    // }
    // ```
    //
    // Under `--cleanup=verbatim` any non-empty buffer counts as a message, so a
    // file of nothing but newlines commits with an empty subject rather than
    // aborting.
    // `if (cleanup_mode == COMMIT_MSG_CLEANUP_NONE && sb->len) return 0;` then
    // `rest_is_empty(sb, 0)` (sequencer.c:1229-1233) — so whitespace *and*
    // sign-off lines are nothing, and only `verbatim` lets a buffer of either
    // stand as a message.
    let empty_message = match cleanup {
        Cleanup::Verbatim if !message.is_empty() => false,
        _ => rest_is_empty(&message),
    };
    if empty_message && !allow_empty_message {
        // Not a `die()`: `commit.c:1906-1909` writes this with `fprintf(stderr,
        // …)` and calls `exit(1)`, so it carries no `fatal:` prefix and exits 1,
        // exactly like the untouched-template abort a few lines above. Reachable
        // whenever the message clears — `--no-message` after a `-m`, an emptied
        // editor buffer, an all-comment `-F` file.
        eprintln!("Aborting commit due to empty commit message.");
        return Ok(ExitCode::from(1));
    }
    // `verbatim` is `COMMIT_MSG_CLEANUP_NONE`: nothing is added to the buffer, so
    // a message with no trailing newline records without one. Every other mode
    // has been through `strbuf_stripspace()`, which terminates the line itself.
    if cleanup != Cleanup::Verbatim && !message.is_empty() && !message.ends_with('\n') {
        message.push('\n');
    }

    // ```c
    // if (memchr(msg, '\0', msg_len))
    //         return error(_("a NUL byte in commit log message not allowed."));
    // ```
    //
    // (`commit_tree_extended()`, commit.c.) `cmd_commit` turns that refusal into
    // `die(_("failed to write commit object"))`, so both lines are git's and the
    // status is 128. A `-F` file or `-F -` is the only way a NUL gets this far.
    if message.contains('\0') {
        eprintln!("error: a NUL byte in commit log message not allowed.");
        crate::git_fatal!("failed to write commit object");
    }

    let committer_owned = || -> Result<gix::actor::Signature> {
        Ok(repo
            .committer()
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("unable to determine committer identity"))?
            .to_owned()?)
    };

    // `-S`/`--gpg-sign[=<keyid>]` (or `commit.gpgSign`) makes the object carry a
    // `gpgsig` header; the key is the flag's, else `user.signingKey`, and the
    // program and signature format come from the `gpg.format` backend.
    // `None` leaves the untouched `Repository::commit` fast paths in charge, so
    // an unsigned commit is byte-for-byte as before.
    let signer: Option<crate::gitsig::Signer> = match gpg_sign {
        GpgSign::Off => None,
        GpgSign::Unset if snap.boolean("commit.gpgSign") != Some(true) => None,
        GpgSign::Unset => Some(resolve_signer(&repo, None)),
        GpgSign::On(key) => Some(resolve_signer(&repo, key)),
    };

    // git's `reflog_msg` (builtin/commit.c:1850-1894): `GIT_REFLOG_ACTION` when
    // the environment names one — it is read *before* every fallback, so it wins
    // over all of them — else "commit", "commit (initial)", "commit (amend)",
    // "commit (merge)", "commit (cherry-pick)" or "commit (rebase)". gix derives
    // the first four from the parent count on its own, so only the sequencer's two
    // need to be supplied — and supplying one forces the explicit write path below.
    //
    // The sequencer sets `GIT_REFLOG_ACTION=revert`/`cherry-pick` on the `git
    // commit` it spawns (sequencer.c:1141), which is what makes an edited revert's
    // reflog read `revert: Revert "…"` rather than `commit: …`.
    let reflog_action = std::env::var("GIT_REFLOG_ACTION").ok().filter(|a| !a.is_empty());
    let reflog_override: Option<String> = match &reflog_action {
        Some(action) => Some(reflog_line(action, &message)),
        // `if (!current_head)` comes first (builtin/commit.c:1851-1853): concluding
        // a pick onto an unborn branch is `commit (initial)`, which gix writes itself.
        None if is_root => None,
        None if whence.is_cherry_pick() => Some(reflog_line("commit (cherry-pick)", &message)),
        None if whence.is_rebase() => Some(reflog_line("commit (rebase)", &message)),
        None => None,
    };

    // --- write the commit and advance HEAD -------------------------------
    let commit_id = if amend {
        // `--amend`: `Repository::commit`'s ref update requires the ref to equal
        // the new commit's first parent, which is false for an amend (HEAD points
        // at the commit being replaced, not its parent), so write the object with
        // `new_commit_as` and move HEAD ourselves, gating on HEAD's current tip
        // and writing git's `commit (amend):` reflog line.
        let author = author_owned.as_ref().expect("amend computes an author");
        let committer = committer_owned()?;
        let new: ObjectId = write_commit_object(
            &repo,
            &committer,
            author,
            crate::rawarg::to_bytes(&message).as_bstr(),
            tree_id,
            parents,
            signer.as_ref(),
        )?;
        let prev = head_tip.expect("amend implies HEAD");
        repo.edit_reference(gix::refs::transaction::RefEdit {
            change: gix::refs::transaction::Change::Update {
                log: gix::refs::transaction::LogChange {
                    mode: gix::refs::transaction::RefLog::AndReference,
                    force_create_reflog: false,
                    // `if (!reflog_msg) reflog_msg = "commit (amend)"`
                    // (builtin/commit.c:1854-1856): an amend takes the whence-derived
                    // wording from nowhere, so only `GIT_REFLOG_ACTION` displaces it.
                    message: match &reflog_action {
                        Some(action) => crate::rawarg::to_bytes(&reflog_line(action, &message)).into_owned().into(),
                        None => crate::rawarg::to_bytes(&reflog_line("commit (amend)", &message)).into_owned().into(),
                    },
                },
                expected: gix::refs::transaction::PreviousValue::MustExistAndMatch(
                    gix::refs::Target::Object(prev),
                ),
                new: gix::refs::Target::Object(new),
            },
            name: "HEAD"
                .try_into()
                .map_err(|e| anyhow::anyhow!("invalid ref name HEAD: {e}"))?,
            deref: true,
        })?;
        new.attach(&repo)
    } else if signer.is_some()
        || reflog_override.is_some()
        || commit_encoding(&repo).is_some()
        || matches!(crate::rawarg::to_bytes(&message), std::borrow::Cow::Owned(_))
    {
        // A signed commit needs the `gpgsig` header, which `Repository::commit`
        // cannot carry — and neither can it carry the `encoding` header
        // `i18n.commitEncoding` asks for. A sequencer commit needs its own reflog
        // wording, and a message holding bytes that are not UTF-8 (a `-F` file in
        // ISO-8859-1, a `-m` argument carried through [`crate::rawarg`]) cannot go
        // through its `&str` either. All four write the object here and advance `HEAD` themselves, otherwise with
        // gix's `commit`/`commit (initial)`/`commit (merge)` line — the same
        // wording and the same first-parent safety check the fast path uses.
        let committer = committer_owned()?;
        let author = match &author_owned {
            Some(a) => a.clone(),
            None => repo
                .author()
                .transpose()?
                .ok_or_else(|| anyhow::anyhow!("unable to determine author identity"))?
                .to_owned()?,
        };
        let parent_count = parents.len();
        let first_parent = parents.first().copied();
        let new = write_commit_object(
            &repo,
            &committer,
            &author,
            crate::rawarg::to_bytes(&message).as_bstr(),
            tree_id,
            parents,
            signer.as_ref(),
        )?;
        repo.edit_reference(gix::refs::transaction::RefEdit {
            change: gix::refs::transaction::Change::Update {
                log: gix::refs::transaction::LogChange {
                    mode: gix::refs::transaction::RefLog::AndReference,
                    force_create_reflog: false,
                    message: match &reflog_override {
                        Some(m) => crate::rawarg::to_bytes(m).into_owned().into(),
                        None => gix::reference::log::message(
                            "commit",
                            crate::rawarg::to_bytes(&message).as_bstr(),
                            parent_count,
                        ),
                    },
                },
                expected: match first_parent {
                    Some(p) => gix::refs::transaction::PreviousValue::MustExistAndMatch(
                        gix::refs::Target::Object(p),
                    ),
                    None => gix::refs::transaction::PreviousValue::MustNotExist,
                },
                new: gix::refs::Target::Object(new),
            },
            name: "HEAD"
                .try_into()
                .map_err(|e| anyhow::anyhow!("invalid ref name HEAD: {e}"))?,
            deref: true,
        })?;
        new.attach(&repo)
    } else if let Some(author) = &author_owned {
        // A normal commit with an author override (`-C`/`-c`/`--author`/`--date`/
        // `--reset-author`): the config committer, the computed author. Drop to
        // `commit_as` to inject the override.
        let committer = committer_owned()?;
        repo.commit_as(
            committer.to_ref(&mut gix::date::parse::TimeBuf::default()),
            author.to_ref(&mut gix::date::parse::TimeBuf::default()),
            "HEAD",
            &message,
            tree_id,
            parents,
        )?
    } else {
        // `Repository::commit` writes the commit object, then updates `HEAD`
        // (write-through to its branch, or the detached ref) with the canonical
        // `commit`/`commit (initial)` reflog message, requiring the first parent
        // to be the current tip — the same ref-safety check git performs.
        repo.commit("HEAD", &message, tree_id, parents)?
    };

    // The operation this commit concluded is over: drop the sequencer pseudo-refs
    // (and its todo directory once the last pick is in), then the merge state
    // files. Leaving `MERGE_HEAD` behind is what makes the next `git merge` die
    // with "You have not concluded your merge".
    //
    // `sequencer_post_commit_cleanup()` (builtin/commit.c:1951) is shared with
    // reset and the pick commands, so its `AUTO_MERGE` deletion makes the same
    // `core.packedRefsTimeout` read. It runs *before* `commit_index_files()`
    // (:1957): a `die()` there leaves `HEAD` on the new commit and the index
    // locks rolled back, which is what the guards below do when dropped unkept.
    crate::sequencer::post_commit_cleanup(&repo, false)?;
    for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "SQUASH_MSG"] {
        let path = repo.git_dir().join(name);
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
    }

    // `commit_index_files()` (builtin/commit.c:1957): the prepared index becomes
    // the real one and an interactive selection is no longer rolled back.
    if let Some(stage) = &mut interactive_stage {
        stage.keep();
    }
    // `err = commit_lock_file(&index_lock)` for `COMMIT_PARTIAL`
    // (builtin/commit.c:242): the real index git staged the named paths into under
    // the lock becomes the repository's. Everything that returned before this point
    // went through `rollback_index_files()` and left it untouched.
    if let Some(p) = &mut partial {
        p.stage_into_real_index()?;
    }
    // The same line for `COMMIT_NORMAL` — `-a` and `-i`, whose staging this port
    // has to write to the real index up front so the hooks can see it, and whose
    // guard therefore stops rolling it back here.
    if let Some(stage) = &mut staged_index {
        stage.keep();
    }

    // `repo_rerere()` — the resolutions the user just staged become postimages, so
    // the same conflict replays automatically next time. Run here, after the index
    // is committed, exactly where `cmd_commit` calls it; `MERGE_RR` (which names
    // the conflict ids) deliberately survives the teardown above so this can pair
    // each resolved path with the preimage recorded when the conflict appeared.
    //
    // Guarded on the index file existing: git's `rerere()` reaches the index
    // through `repo_read_index()`, which yields an *empty* index when the file is
    // absent, while `rerere::repo_rerere` opens it and errors out. A repo with no
    // index file has no unmerged entries and so nothing for rerere to do, which
    // makes the guard the same no-op — but it belongs in `rerere.rs`, whose
    // `open_index()` calls should tolerate a missing file the way git's do.
    if repo.index_path().exists() {
        super::rerere::repo_rerere(&repo, None)?;
    }
    // `run_auto_maintenance(the_repository, quiet)` (builtin/commit.c:1965), right
    // behind the rerere and ahead of the `post-commit` hook.
    super::maintenance::run_auto_maintenance(&repo, quiet)?;

    // ```c
    // run_commit_hook(use_editor, repo_get_index_file(the_repository),
    //                 NULL, "post-commit", NULL);
    // if (amend && !no_post_rewrite) {
    //         commit_post_rewrite(the_repository, current_head, &oid);
    // }
    // ```
    //
    // (builtin/commit.c:1966-1970.) The order is load-bearing and was inverted
    // here: a `post-commit` hook that reads `HEAD` and a `post-rewrite` hook that
    // consumes the old→new mapping can each observe what the other did, so
    // running them the other way round changes what both see.
    //
    // `post-commit` is a notification hook: it runs after the commit regardless of
    // `--no-verify`, and its exit status is ignored. It is still a
    // `run_commit_hook()`, so it gets `GIT_INDEX_FILE` — the real index by its
    // `repo_get_index_file()` name — and `GIT_EDITOR=:` when no editor was used
    // (commit.c:2001-2007).
    let post_index = crate::setup::index_file_spelled(&repo);
    let mut post_env: Vec<(&str, &std::path::Path)> = vec![("GIT_INDEX_FILE", post_index.as_path())];
    if !use_editor {
        post_env.push(("GIT_EDITOR", std::path::Path::new(":")));
    }
    let _ = crate::hooks::run_with_env(&repo, "post-commit", &[], None, &post_env);

    // `commit_post_rewrite()` (builtin/commit.c), which `--no-post-rewrite`
    // suppresses whole: first the notes an `amend` carries onto the replacement
    // commit — `init_copy_notes_for_rewrite("amend")`, which is a no-op unless
    // `notes.rewriteRef`/`GIT_NOTES_REWRITE_REF` names a ref — and then the
    // `post-rewrite` hook with the `amend` mode and one `<old> SP <new>` line on
    // stdin. Both are notifications: the hook's exit status is ignored.
    if amend && post_rewrite {
        if let Some(prev) = head_tip {
            // `determine_author_info()` exported the commit's author
            // (builtin/commit.c:686-688), and the notes commit below takes it.
            if let Some(author) = commit_id
                .object()
                .ok()
                .and_then(|o| o.try_into_commit().ok())
                .and_then(|c| c.author().ok().and_then(|a| a.to_owned().ok()))
            {
                super::notes::export_author(author);
            }
            if let Some(cfg) = super::notes::RewriteCfg::init(&repo, "amend")? {
                cfg.copy(
                    &repo,
                    &[(prev, commit_id.detach())],
                    "Notes added by 'git commit --amend'",
                )?;
            }
            let payload = format!("{} {}\n", prev, commit_id.detach());
            let _ = crate::hooks::run(&repo, "post-rewrite", &["amend"], Some(payload.as_bytes()));
        }
    }

    // `print_commit_summary()`, skipped by `-q`. It is the last thing before
    // `apply_autostash_ref()`, so the block is exited rather than returned from.
    'summary: {
    if quiet {
        break 'summary;
    }

    // --- summary line ----------------------------------------------------
    let short = commit_id.shorten_or_id();
    let branch_label = match repo.head_name()? {
        Some(name) => name.shorten().to_string(),
        None => "detached HEAD".to_string(),
    };
    let root_marker = if is_root { " (root-commit)" } else { "" };
    // `print_commit_summary()` renders `%s`, which is `format_subject(sb, msg,
    // " ")` — the *whole* first paragraph folded onto one line, not just its
    // first line. A subject written across two lines prints as one. It formats
    // the commit it just wrote, read back (`lookup_commit(r, oid)`, sequencer.c:1427),
    // through a `rev_info` whose `log_output_encoding` defaults to
    // `get_log_output_encoding()`. The format is a user format,
    // `format:%h] %s` plus the identity lines below, so `format_commit_message()`
    // expands it against the commit re-coded to UTF-8 and converts the finished
    // record into the output encoding (pretty.c:2026-2046); `[<branch> ` before it
    // and the newline after it are printed as they are (sequencer.c:1486-1492).
    let mut stored = repo.find_object(commit_id)?.data.clone();
    super::log::logmsg_reencode(&mut stored, "UTF-8");
    let body = stored.find(b"\n\n").map_or(&stored[..0], |p| &stored[p + 2..]);
    let subject = folded_subject(&crate::rawarg::from_bytes(body));
    print!("[{branch_label}{root_marker} ");
    let mut record = format!("{short}] ").into_bytes();
    record.extend_from_slice(&crate::rawarg::to_bytes(&subject));
    record.push(b'\n');

    // git prints ` Author:` when the author identity differs from the
    // committer's (as `--author` and `--amend`-preserved authors do), and
    // ` Date:` when the author date differs from the committer date.
    // `%an <%ae>` and `%cn <%ce>` are expanded first, by their own
    // `repo_format_commit_message()` calls whose zeroed `pctx` converts them back
    // into the commit's own encoding (pretty.c:2031-2038), and only then spliced
    // into the format as literal text: the stored bytes, which the record's own
    // conversion then reads as UTF-8.
    let written = repo.find_commit(commit_id.detach())?;
    let author = written.author()?;
    let committer = written.committer()?;
    if author.name != committer.name || author.email != committer.email {
        record.extend_from_slice(b" Author: ");
        record.extend_from_slice(author.name);
        record.extend_from_slice(b" <");
        record.extend_from_slice(author.email);
        record.extend_from_slice(b">\n");
    }
    // git's `author_date_is_interesting()` — `author_message || force_date`. The
    // author date is shown whenever it came from somewhere other than the clock:
    // a reused message (`-C`/`-c`), an amend, the commit a pick is replaying, or
    // `--date`. It is *not* inferred from the two dates differing, so a pick whose
    // author second happens to equal the committer's still prints the line.
    //
    // `use_message` is what sets `author_message`, and `--amend` only defaults it to
    // `"HEAD"` when there is no `--fixup`: `if (amend && !use_message && !fixup_message)
    // use_message = "HEAD";` (builtin/commit.c:1353-1354). So `git commit --amend
    // --fixup=<c>` prints no ` Date:` line where a plain `--amend` does.
    let author_date_is_interesting = date_override.is_some()
        || (!reset_author
            && (reuse_commit.is_some()
                || (amend && fixup_arg.is_none())
                || cherry_author.is_some()));
    if author_date_is_interesting {
        let a_time = author.time()?;
        let dt = a_time
            .format(gix::date::time::format::DEFAULT)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        record.extend_from_slice(format!(" Date: {dt}\n").as_bytes());
    }
    // ` Committer:` and the implicit-identity advice (sequencer.c:1453-1460).
    record.extend_from_slice(
        crate::summary_committer_block(&repo, &format!("{} <{}>", committer.name, committer.email)).as_bytes(),
    );
    // The record ends where the format does; `log_tree_commit()` adds the newline.
    record.pop();
    super::log::user_format_to_output_encoding(&mut record, &crate::revfilter::log_output_encoding(&repo, None));
    record.push(b'\n');
    std::io::Write::write_all(&mut std::io::stdout(), &record)?;

    // --- short-stat + summary --------------------------------------------
    // `log_tree_diff()` bails out on a commit with more than one parent unless a
    // combined-diff mode is asked for, which `print_commit_summary()` never does,
    // so a merge prints its headline and nothing else.
    if is_merge_commit {
        break 'summary;
    }
    // `print_commit_summary()` does not count tree entries: it hands the commit to
    // the ordinary revision/diff machinery (sequencer.c:1462-1474) with
    // `DIFF_FORMAT_SHORTSTAT | DIFF_FORMAT_SUMMARY`, `show_root_diff = 1`, and
    // `rev.diffopt.detect_rename = DIFF_DETECT_RENAME` (sequencer.c:1473), then
    // lets `log_tree_commit()` diff the commit against its **first parent** — or
    // against the empty tree when it has none, which is what `show_root_diff`
    // buys. So the block below is produced by this port's own `diff-tree`, the
    // engine `git diff --shortstat --summary -M` already agrees with stock on,
    // rather than by a walk written a second time here. Two things that walk got
    // wrong, both of them silent:
    //
    //   * With rename detection off it reported `git mv old new` as
    //     ` 2 files changed, 20 insertions(+), 20 deletions(-)` plus a
    //     create/delete pair, where stock prints ` 1 file changed, 0 insertions(+),
    //     0 deletions(-)` and ` rename old.txt => new.txt (100%)`.
    //   * Its line counts came from `gix`'s tree-diff statistics, which run both
    //     blobs through the `Mode::ToGit` conversion pipeline before diffing them.
    //     A commit that rewrites `a\nb\n` as `a\r\nb\r\nc\r\n` scored
    //     ` 1 insertion(+)` there — the CRLF was normalized away on both sides —
    //     against stock's ` 3 insertions(+), 2 deletions(-)`.
    //
    // `-r` is `log_tree_diff()`'s recursion, without which a change under `src/`
    // would be charged to the `src` tree object; the operands are the two trees
    // rather than the two commits so that `diff-tree` prints no commit-id header.
    //
    // The rename limit is `diff_rename_limit_default` untouched: `git_status_config()`
    // keeps `diff.renameLimit` for `s->rename_limit` and returns before
    // `git_diff_ui_config()` (builtin/commit.c:1516-1520), so `git commit` never hands
    // it to `git_diff_basic_config()` (diff.c:483-484), and `diff_setup_done()` fills
    // the summary's `-l` with the built-in 1000 (diff.c:58, :5317-5318).
    let left = parent_tree_id.unwrap_or_else(|| gix::ObjectId::empty_tree(hash));
    super::diff_tree::commit_summary(&[
        "-r".to_string(),
        "-M".to_string(),
        format!("-l{}", super::diffcore_rename::DEFAULT_RENAME_LIMIT),
        "--shortstat".to_string(),
        "--summary".to_string(),
        left.to_string(),
        tree_id.to_string(),
    ])?;
    } // 'summary

    // The merge is concluded, so the worktree `merge --autostash` put aside comes
    // back — git's very last act in `cmd_commit`.
    apply_merge_autostash(&repo)?;

    Ok(ExitCode::SUCCESS)
}

/// `--pathspec-from-file=<file>` — the pathspec list read from a file, or from
/// stdin for `-`. A port of `parse_pathspec_file()` (pathspec.c), shared by every
/// verb that offers the option: `add`, `checkout`, `commit`, `rm` and `stash` all
/// call git's one function, so they call one here too.
///
/// Entries are separated by `NUL` with `--pathspec-file-nul` (`strbuf_getline_nul`)
/// and by newlines otherwise (`strbuf_getline`, which also drops a trailing `\r`).
/// In the line form only, a line that opens with `"` is C-unquoted.
///
/// A blank line is a real, empty entry, not a skipped one: git hands the list
/// straight to `parse_pathspec()`, which dies on the first empty element. That check
/// belongs here rather than in each caller because every caller reaches it through
/// this one function. It runs after the whole file is read, so a badly-quoted line
/// anywhere reports first — `unquote_c_style()` fails inside the read loop while
/// `parse_pathspec()` only sees the finished list.
pub(super) fn read_pathspec_file(src: &str, nul: bool) -> Result<Vec<String>> {
    let raw = if src == "-" {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)?;
        buf
    } else {
        // `parse_pathspec_file()` opens the list with `xfopen()`, whose read-mode
        // failure is `die_errno(_("could not open '%s' for reading"), path)`
        // (wrapper.c) — git's `fatal:` at 128, not this port's own `zvcs: <cmd>:`
        // line at 1, which is what a caller testing `$?` for 128 would miss.
        // `strerror()` has no Rust `(os error <n>)` tail, so the tail is trimmed.
        //
        // The name is the one `fix_filename()` stored (parse-options.c:64-70):
        // behind the startup prefix, as C opens it from the top of the work tree,
        // so `git -C sub add --pathspec-from-file=nope` names `sub/nope`.
        std::fs::read(src).map_err(|e| {
            let text = e.to_string();
            let reason = text.split(" (os error ").next().unwrap_or(&text);
            let shown = crate::setup::prefix_filename(crate::parseopt::discovered_prefix().as_deref(), src);
            crate::fatal::die(format!("could not open '{shown}' for reading: {reason}"))
        })?
    };
    let sep = if nul { b'\0' } else { b'\n' };
    let mut out = Vec::new();
    // `getline` yields a line per separator and one more for a final unterminated
    // tail, so a trailing separator closes the last line instead of opening an empty
    // one — and an empty file has no lines at all.
    let body = raw.strip_suffix(&[sep]).unwrap_or(&raw);
    if !raw.is_empty() {
        for chunk in body.split(|&b| b == sep) {
            let line = if nul { chunk } else { chunk.strip_suffix(b"\r").unwrap_or(chunk) };
            // `strvec_push(&parsed_file, buf.buf)` takes the record as a C string,
            // so in the newline form an embedded NUL ends it. That is what makes
            // `ls-files -z | git … --pathspec-from-file=-` (without
            // `--pathspec-file-nul`) act on the *first* path alone rather than on
            // one impossible pathspec spelled with NULs in it.
            let line = match line.iter().position(|&b| b == 0) {
                Some(end) if !nul => &line[..end],
                _ => line,
            };
            if !nul && line.first() == Some(&b'"') {
                match crate::quote::unquote_c_style(line) {
                    Some(v) => out.push(String::from_utf8_lossy(&v).into_owned()),
                    None => {
                        return Err(crate::fatal::die(format!(
                            "line is badly quoted: {}",
                            String::from_utf8_lossy(line)
                        )))
                    }
                }
            } else {
                out.push(String::from_utf8_lossy(line).into_owned());
            }
        }
    }
    if let Some(msg) = crate::pathspec::empty_element_fatal(&out) {
        return Err(crate::fatal::die(msg));
    }
    Ok(out)
}

/// The diff queue `add_files_to_cache()` drives, as far as `diff.orderFile` is concerned.
///
/// `run_diff_files()` fills the queue and `diffcore_std()` then runs `diffcore_order()`,
/// which reads the order file as soon as the queue holds a pair and dies on one it cannot
/// open (diffcore-order.c:119-126, :24-26). That is ahead of `update_callback()` hashing a
/// single file and ahead of the `pre-commit` hook, so a changed path has to be announced
/// with [`QueuedOrder::queued`] before anything is written for it.
#[derive(Default)]
struct QueuedOrder {
    read: bool,
}

impl QueuedOrder {
    /// The queue holds a pair: read `diff.orderFile` once, failing as git does.
    fn queued(&mut self, repo: &gix::Repository) -> Result<()> {
        if !std::mem::replace(&mut self.read, true) {
            let orderfile = super::status::configured_orderfile(repo)?;
            super::status::diffcore_order_read(repo, orderfile.as_deref(), true)?;
        }
        Ok(())
    }
}

/// The (path → id, mode) view of an index, used to decide which pathspec-matched
/// paths are modifications and which have vanished from the worktree.
fn tracked_map(index: &gix::index::File) -> HashMap<BString, (ObjectId, Mode)> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode)))
        .collect()
}

/// `git commit --dry-run` (and the `--short`/`--long`/`--porcelain`/`-z` formats
/// that imply it) — a faithful port of `dry_run_commit()` (builtin/commit.c).
///
/// git prepares the index the commit *would* use, points `wt_status` at it, and
/// rolls the preparation back, exiting `0` when something was committable and `1`
/// when nothing was. The report itself comes from the same engine `git status`
/// runs, so the output is identical to `git status` with the matching flags — the
/// prepared index is installed for the duration and the real one put back, which
/// leaves the repository byte-for-byte unchanged just like git's rollback.
fn dry_run_commit(repo: &gix::Repository, o: &DryRun) -> Result<ExitCode> {
    // `-u<mode>` is validated before the report is produced so an invalid mode is
    // a fatal error rather than a status-engine usage message mid-dry-run.
    if let Some(u) = &o.untracked {
        if super::status::parse_untracked_mode(u).is_none() {
            crate::git_fatal!("Invalid untracked files mode '{u}'");
        }
    }

    // The index git would commit from: `-a` stages tracked changes, `-i` adds the
    // named paths to the real index, and a pathspec-limited commit builds the
    // "false index" from HEAD's tree plus those paths.
    // ```c
    // update_main_cache_tree(WRITE_TREE_SILENT);
    // ```
    //
    // (`prepare_index()`, builtin/commit.c.) Every branch that prepares an index ends by
    // updating its cache tree, and `cache_tree_update()` *writes* the tree objects it
    // computes — so a dry run leaves the trees the commit would have used in the object
    // store, exactly as the real commit's preparation does. Only the commit object and the
    // ref update are skipped.
    //
    // `-a`, `-i` and a partial commit write the real index into `index_lock` without committing
    // it (`write_locked_index(..., &index_lock, 0)`, builtin/commit.c:464, :538), and the
    // `rollback_index_files()` after the report drops it again (:1436); `_held` is that lock.
    let mut _held: Option<gix::lock::File> = None;
    let prepared: Option<gix::index::File> = if o.all {
        let mut index = crate::index_open::or_empty(repo)?;
        collect_tracked_changes(repo, &index)?.apply_to(&mut index);
        super::write_tree::write_cache_tree_only(repo, &mut index);
        _held = Some(crate::index_racy::write_uncommitted(repo, &mut index)?);
        Some(index)
    } else if o.include {
        let mut index = crate::index_open::or_empty(repo)?;
        include_stage(repo, &o.pathspecs, &index)?.apply_to(&mut index);
        super::write_tree::write_cache_tree_only(repo, &mut index);
        _held = Some(crate::index_racy::write_uncommitted(repo, &mut index)?);
        Some(index)
    } else if !o.pathspecs.is_empty() {
        // A partial commit prepares *two* indexes, and only one of them gets a
        // cache-tree. Steps (2)/(3) stage the named paths into the real index and
        // then `cache_tree_update(WRITE_TREE_SILENT)` it (builtin/commit.c:534-539),
        // which is what mints the tree objects a dry run leaves behind; steps
        // (5)/(7) build the false index and write it with no `cache_tree_update()`
        // at all (`:546-551`). The false index's tree is only computed later, by
        // the `cache_tree_update(the_repository->index, 0)` at `:1111` — past the
        // point `dry_run_commit()` returns from — so a dry run writes the real
        // index's tree and never the false one's.
        let (mut temp, staged) = only_mode_stage(repo, &o.pathspecs)?;
        let mut real = crate::index_open::or_empty(repo)?;
        staged.apply_to(&mut real);
        super::write_tree::write_cache_tree_only(repo, &mut real);
        _held = Some(crate::index_racy::write_uncommitted(repo, &mut real)?);
        // `write_locked_index(the_repository->index, &false_lock, 0)` (builtin/commit.c:549):
        // the false index goes to `next-index-<pid>.lock`, which the rollback removes.
        let false_index = repo.git_dir().join(format!("next-index-{}.lock", std::process::id()));
        temp.set_path(&false_index);
        if repo.head_id().is_ok() {
            crate::index_racy::mark_updated_workdir();
        }
        let written = crate::index_racy::write(repo, &mut temp);
        let _ = std::fs::remove_file(&false_index);
        written?;
        Some(temp)
    } else {
        // An as-is dry run is not read-only, and that is not an accident of this
        // port: `dry_run_commit()` calls `prepare_index(..., is_status=1)` and
        // `is_status` only widens the refresh flags (builtin/commit.c:365-366), so
        // the as-is branch still refreshes the index, updates its cache-tree and
        // writes it with `COMMIT_LOCK` (builtin/commit.c:482-491). The
        // `rollback_index_files()` that follows the report only rolls back locks
        // that were never committed, which is why `-a` and `-i` — whose prepared
        // index lives in a lock file — leave the real one alone while this does not.
        let mut real = crate::index_open::or_empty(repo)?;
        if let Some(death) = super::read_tree::StatCtx::refresh_dies_on_attr_source(repo, &real, |_| true)? {
            return death.die();
        }
        prepare_index_cache_tree(repo, &mut real)?;
        None
    };

    // `run_status()`'s reference: `--amend` measures against `HEAD^1`, since the
    // commit it would write replaces `HEAD` rather than following it.
    let reference = match o.amend {
        true => super::status::Reference::AmendParent,
        false => super::status::Reference::Commit,
    };
    let committable = index_differs_from_reference(repo, prepared.as_ref(), reference)?;

    // Translate commit's report flags into the status engine's own spelling.
    let mut sargs: Vec<String> = Vec::new();
    sargs.push(
        match o.format {
            StatusFormat::Short => "--short",
            StatusFormat::Porcelain => "--porcelain",
            StatusFormat::Long | StatusFormat::None => "--long",
        }
        .to_string(),
    );
    if o.null_term {
        sargs.push("-z".to_string());
    }
    if let Some(b) = o.branch_header {
        sargs.push(if b { "--branch" } else { "--no-branch" }.to_string());
    }
    if let Some(ab) = o.ahead_behind {
        sargs.push(if ab { "--ahead-behind" } else { "--no-ahead-behind" }.to_string());
    }
    if let Some(u) = &o.untracked {
        sargs.push(format!("--untracked-files={u}"));
    }
    // `s->verbose = verbose` (builtin/commit.c:575): the dry run ends with the
    // staged patch, which the status engine already knows how to append.
    for _ in 0..o.verbose {
        sargs.push("--verbose".to_string());
    }

    match &prepared {
        Some(index) => {
            let _swap = IndexSwap::install(repo, index)?;
            super::status::status_with(&sargs, reference)?;
        }
        None => {
            super::status::status_with(&sargs, reference)?;
        }
    }

    Ok(if committable {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// `prepare_index()`'s as-is `cache_tree_update(the_repository->index,
/// WRITE_TREE_SILENT)` (builtin/commit.c:487-488): rebuild a stale cache-tree and
/// record it, before any hook runs.
///
/// `WRITE_TREE_SILENT` quiets only `verify_cache()`'s unmerged report
/// (cache-tree.c:222-223); its directory/file report (:247-252) and
/// `update_one()`'s `invalid object` line (:459-460) print all the same. So an
/// index naming a missing blob says `invalid object` here and again at the loud
/// update past the `!committable` guard (builtin/commit.c:1111).
fn prepare_index_cache_tree(repo: &gix::Repository, index: &mut gix::index::File) -> Result<()> {
    match super::write_tree::refresh_cache_tree(repo, index, false)? {
        Err(gix::index::extension::tree::update::Error::Unmerged(_)) | Ok(_) => {}
        Err(err) => super::write_tree::report_tree_build_failure(&err),
    }
    Ok(())
}

/// The report the empty-commit refusal is made of: `run_status(stdout,
/// index_file, prefix, 0, s)` (builtin/commit.c:1085).
///
/// Same engine as [`dry_run_commit`], and for the same reason — git points one
/// `wt_status` at the index the commit would have used and prints it. No index is
/// installed here because by this point the port has already applied `-a`, `-i`,
/// `--only` and the interactive selection to the real one, which is what git's
/// prepared index holds.
///
/// `-u<mode>` reaches `wt_status` through `handle_untracked_files_arg()` before
/// the refusal, so it is forwarded. `-v` is not: git's `wt_longstatus_print()`
/// would append the staged diff, and there is by definition nothing staged.
/// The whole of git's refusal when there is nothing to commit: the status report
/// on stdout, then whichever advice the situation calls for on stderr, then exit
/// 1 — never a `die()`, so there is no `fatal:` in front of any of it.
///
/// `continue_single_pick()` (sequencer.c:5240-5256) runs `git commit
/// --no-edit --cleanup=strip`, so a `cherry-pick --continue` over a pick that
/// went empty lands here too and says exactly what the bare command would.
pub(super) fn refuse_nothing_to_commit(
    untracked: Option<&str>,
    amend: bool,
    whence: Whence,
) -> Result<ExitCode> {
    // `run_status(stdout, ...)` writes into stdio's buffer and the advice goes
    // to unbuffered stderr, so off a terminal stock prints the advice first and
    // the report at `exit()`. Arm the same buffering before the report.
    crate::cstdio::defer();
    report_nothing_to_commit(
        untracked,
        match amend {
            true => super::status::Reference::AmendParent,
            false => super::status::Reference::Commit,
        },
    )?;
    if amend {
        // `fputs(_(empty_amend_advice), stderr)` (builtin/commit.c:1086-1087),
        // whose text is a single trailing-newline-terminated block.
        eprint!(
            "You asked to amend the most recent commit, but doing so would make\n\
             it empty. You can repeat your command with --allow-empty, or you can\n\
             remove the commit entirely with \"git reset HEAD^\".\n"
        );
        return Ok(ExitCode::from(1));
    }
    // A cherry-pick or rebase pick whose conflict resolution left nothing to
    // record is a distinct situation from "you staged nothing": the pick has
    // to be either recorded empty or skipped, and git says which.
    if whence.is_cherry_pick() || whence.is_rebase() {
        eprint!(
            "The previous cherry-pick is now empty, possibly due to conflict resolution.\n\
             If you wish to commit it anyway, use:\n\
             \n    \
             git commit --allow-empty\n\
             \n"
        );
        if whence.is_rebase() {
            eprintln!("Otherwise, please use 'git rebase --skip'");
        } else {
            eprintln!("Otherwise, please use 'git cherry-pick --skip'");
        }
        return Ok(ExitCode::from(1));
    }
    // `prepare_to_commit()` returns 0, which `cmd_commit()` turns into
    // `ret = 1` — an exit code and not a word of its own on stderr.
    Ok(ExitCode::from(1))
}

fn report_nothing_to_commit(
    untracked: Option<&str>,
    reference: super::status::Reference,
) -> Result<()> {
    let mut sargs = vec!["--long".to_string()];
    if let Some(u) = untracked {
        sargs.push(format!("--untracked-files={u}"));
    }
    super::status::status_with(&sargs, reference)?;
    Ok(())
}

/// Whether the given index (or the on-disk one when `None`) records anything
/// different from the reference's tree — git's `wt_status.committable`, which
/// decides a dry run's exit status. An unmerged entry always counts as
/// committable.
///
/// The reference is `HEAD` for an ordinary commit and `HEAD^1` under `--amend`
/// (builtin/commit.c:1035-1036), which is the same split `run_status()` makes.
fn index_differs_from_reference(
    repo: &gix::Repository,
    index: Option<&gix::index::File>,
    reference: super::status::Reference,
) -> Result<bool> {
    let owned;
    let index = match index {
        Some(i) => i,
        None => {
            owned = crate::index_open::or_empty(repo)?;
            &owned
        }
    };
    let flatten = |idx: &gix::index::File| -> Vec<(BString, Option<EntryMode>, ObjectId)> {
        let backing = idx.path_backing();
        // An intent-to-add entry is invisible to the index side of the
        // comparison: `wt_status_collect_changes_index()` runs its diff-index
        // with `ita_invisible_in_index = 1` (wt-status.c:677).
        idx.entries()
            .iter()
            .filter(|e| e.stage() == Stage::Unconflicted)
            .filter(|e| !e.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD))
            .map(|e| (e.path_in(backing).to_owned(), e.mode.to_tree_entry_mode(), e.id))
            .collect()
    };
    // An unmerged path is not a *committable* change: `wt_status_collect_changes_index()`
    // sets `s->committable` for the staged changes it walks, and the unmerged ones go
    // through their own collector, which does not (wt-status.c). `dry_run_commit()` returns
    // `committable ? 0 : 1`, so a repository whose only difference from HEAD is a conflict
    // exits 1 — the conflict has to be resolved before there is anything to commit. The
    // comparison below therefore looks at the stage-0 entries alone.
    // `if (repo_get_oid(parent, &oid))` — an unresolvable parent (an amend of a
    // root commit, or a commit with no `HEAD` yet) makes git fall back to "is
    // there anything in the index at all", which the empty tree stands in for.
    let reference_tree = match repo.rev_parse_single(reference.spec()).ok() {
        Some(id) => Some(repo.find_commit(id.detach())?.tree_id()?.detach()),
        None => None,
    };
    // A path that is unmerged in the index is compared on neither side: the diff against
    // HEAD would otherwise read as a deletion and count as something to commit, where git
    // classifies it as a conflict and leaves `s->committable` alone.
    let unmerged: std::collections::HashSet<BString> = {
        let backing = index.path_backing();
        index
            .entries()
            .iter()
            .filter(|e| e.stage() != Stage::Unconflicted)
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };
    let old = match reference_tree {
        Some(t) => flatten(&repo.index_from_tree(&t)?),
        None => Vec::new(),
    };
    let keep = |list: Vec<(BString, Option<EntryMode>, ObjectId)>| {
        list.into_iter()
            .filter(|(path, _, _)| !unmerged.contains(path))
            .collect::<Vec<_>>()
    };
    Ok(keep(flatten(index)) != keep(old))
}

/// git's `index.lock` around `commit --interactive` (`prepare_index()`,
/// builtin/commit.c:395).
///
/// git writes the current index into `index.lock`, points
/// `the_repository->index_file` and `GIT_INDEX_FILE` at that copy, lets the
/// selector stage into it, and reads the result back into its in-memory index.
/// `commit_index_files()` — reached once the commit object exists and `HEAD` has
/// moved — renames the copy over the real index; an aborted commit (empty
/// message, a failing `pre-commit`, an editor that exits non-zero) instead rolls
/// it back and the selection is discarded.
///
/// `commit -p` reproduces the scratch index. [`Self::staging_index`] is the path
/// [`super::add_patch::run_in_index`] exports as `GIT_INDEX_FILE` to the
/// selector's `apply --cached` children, so the repository's own index never
/// holds a half-finished selection — not even while the selector sits waiting on
/// the next keystroke, which under an interactive command can be a long time.
///
/// What is *not* reproduced is git's in-memory index, and that is what the swap
/// below is for. git can point `index_file` back at the real index and still
/// build the tree out of the scratch copy, because that content lives in
/// `the_repository->index`. Every read here goes to disk through
/// `repo.open_index()` — the tree build in [`commit`] among them — so the
/// prepared index has to *be* at `repo.index_path()` before the commit proceeds.
/// [`Self::adopt`] moves the original aside and renames the scratch index into
/// place as soon as the selector returns; [`Drop`] renames the original back
/// unless [`Self::keep`] has been called. Both end states — kept on success,
/// discarded on abort — are git's.
///
/// An earlier comment here justified the swap by claiming this build ignores
/// `GIT_INDEX_FILE`. It does not: `gix::Repository::index_path()` reads the
/// variable, which is exactly how the scratch index above works and how
/// `git history split` and `git stash -p` drive the same selector.
///
/// `commit --interactive` — the numbered menu rather than `-p` — has no scratch
/// index, because [`super::add_interactive`] reads and writes `repo.index_path()`
/// itself instead of shelling out with `GIT_INDEX_FILE` set, so there is nothing
/// to point elsewhere. It stages into the repository's index directly and only
/// the rollback half applies, which is why [`Self::hold`] copies the original
/// aside for that mode instead of seeding a scratch index.
struct InteractiveStage {
    /// The repository index the prepared selection has to end up at.
    index: std::path::PathBuf,
    /// The scratch index the `-p` selector stages into, until [`Self::adopt`]
    /// renames it over [`Self::index`]. `None` for the numbered menu, which
    /// stages into the repository's index directly.
    scratch: Option<std::path::PathBuf>,
    /// Where the index as it was before the selector ran is parked, or `None`
    /// when the repository had no index file at all.
    original: Option<std::path::PathBuf>,
    /// Set once the commit has succeeded, which disarms the rollback.
    keep: bool,
}

/// The scratch index `commit -p` stages into, and where the original is parked
/// for the duration. Both sit beside the index so that moving one into place is a
/// rename on the same filesystem rather than a copy.
const SCRATCH_INDEX: &str = "index.zvcs-interactive";
const ORIGINAL_INDEX: &str = "index.zvcs-interactive-orig";

impl InteractiveStage {
    /// `patch` picks git's scratch-index arrangement; the numbered menu gets the
    /// copy-aside fallback described on the type.
    fn hold(repo: &gix::Repository, patch: bool) -> Result<Self> {
        let index = repo.index_path();
        let exists = index.exists();
        let mut guard = Self { index, scratch: None, original: None, keep: false };
        if patch {
            let scratch = guard.index.with_file_name(SCRATCH_INDEX);
            // A scratch index left behind by a killed run must not be inherited.
            let _ = std::fs::remove_file(&scratch);
            if exists {
                std::fs::copy(&guard.index, &scratch)?;
            }
            // `refresh_cache_or_die(refresh_flags); write_locked_index(…, &index_lock, 0)`
            // (builtin/commit.c:400-403).
            super::add_patch::refresh_and_write_gently(repo, Some(&scratch))?;
            guard.scratch = Some(scratch);
        } else if exists {
            let original = guard.index.with_file_name(ORIGINAL_INDEX);
            let _ = std::fs::remove_file(&original);
            std::fs::copy(&guard.index, &original)?;
            guard.original = Some(original);
            super::add_patch::refresh_and_write_gently(repo, None)?;
        }
        Ok(guard)
    }

    /// The index the selector stages into: the scratch copy under `-p`, the
    /// repository's own under the numbered menu.
    fn staging_index(&self) -> &std::path::Path {
        self.scratch.as_deref().unwrap_or(&self.index)
    }

    /// git's `read_index_from(get_lock_file_path(&index_lock))`: the selection
    /// becomes the index the rest of the commit reads. The original is *moved*
    /// aside rather than copied, so a rollback brings it back with its inode,
    /// mode and mtime intact.
    ///
    /// A no-op for the numbered menu, which has already staged into `index`.
    fn adopt(&mut self) -> Result<()> {
        let Some(scratch) = self.scratch.take() else { return Ok(()) };
        if self.index.exists() {
            let original = self.index.with_file_name(ORIGINAL_INDEX);
            let _ = std::fs::remove_file(&original);
            std::fs::rename(&self.index, &original)?;
            self.original = Some(original);
        }
        if scratch.exists() {
            std::fs::rename(&scratch, &self.index)?;
        }
        Ok(())
    }

    /// git's `commit_index_files()`: the staged selection stands.
    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for InteractiveStage {
    fn drop(&mut self) {
        // Reached only when the selector itself failed, since `adopt` takes it.
        if let Some(scratch) = &self.scratch {
            let _ = std::fs::remove_file(scratch);
        }
        match &self.original {
            Some(original) if self.keep => {
                let _ = std::fs::remove_file(original);
            }
            Some(original) => {
                let _ = std::fs::rename(original, &self.index);
            }
            // There was no index before the selector ran, so git's rollback leaves
            // the repository without one.
            None if !self.keep => {
                let _ = std::fs::remove_file(&self.index);
            }
            None => {}
        }
    }
}

/// git's `index_lock` around a `COMMIT_NORMAL` commit — `-a` and `-i`.
///
/// `prepare_index()` takes the lock, stages into the in-core index and writes the
/// result to `index.lock` rather than to `.git/index` (builtin/commit.c:455-467).
/// The real index is only replaced by the `commit_lock_file(&index_lock)` inside
/// `commit_index_files()`, reached once the commit object exists and `HEAD` has
/// moved; every other exit calls `rollback_index_files()`, which unlinks the lock
/// and leaves `.git/index` byte for byte as it was (`:217-247`). So a `pre-commit`
/// hook that exits non-zero over `git commit -am ...` does not leave the
/// auto-staging behind — measured against git 2.55.0, `git status --porcelain`
/// afterwards still reports ` M path`, not `M  path`.
///
/// This port cannot write the staging to `.git/index.lock`: it serialises index
/// writers through the daemon lane and treats an existing `.git/index.lock` as a
/// foreign holder to wait out (`lock.rs:604-623`), so a `git add` inside a hook
/// pointed at that path would sit waiting on the lock its own parent holds. The
/// staging therefore goes to the real index and the *original* is parked beside it
/// for the duration; [`Self::keep`] at the `commit_index_files()` moment discards
/// the parked copy, and [`Drop`] otherwise renames it back — with its inode, mode
/// and mtime intact, since it is moved rather than copied.
///
/// A hook's own `git add` is covered by the same guard, which is git's answer too:
/// the hook stages into `GIT_INDEX_FILE`, that file is the lock, and the lock is
/// what gets rolled back.
struct StagedIndex {
    /// The repository index the staging was written to.
    index: std::path::PathBuf,
    /// Where the index as it was before staging is parked, or `None` when the
    /// repository had no index file at all.
    original: Option<std::path::PathBuf>,
    /// Set once the commit has succeeded, which disarms the rollback.
    keep: bool,
}

/// Where the pre-staging index is parked for the duration of a `-a`/`-i` commit.
/// Beside the index, so putting it back is a rename on the same filesystem.
const PRESTAGE_INDEX: &str = "index.zvcs-commit-orig";

/// `determine_author_info()`'s three `export_one()` calls (builtin/commit.c:603-611,
/// :686-688), held for the life of one `commit()` and undone on drop.
///
/// Stock's export dies with the `git commit` process; this port also runs `commit()`
/// inside `rebase`, `merge --continue` and the sequencer, whose later picks must not
/// inherit one pick's author, so the previous values come back when it returns.
struct ExportedAuthor {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl ExportedAuthor {
    fn export(author: &gix::actor::Signature) -> Self {
        use std::os::unix::ffi::OsStrExt;
        let date = format!("@{}", author.time);
        let values: [(&'static str, &[u8]); 3] = [
            ("GIT_AUTHOR_NAME", author.name.as_slice()),
            ("GIT_AUTHOR_EMAIL", author.email.as_slice()),
            ("GIT_AUTHOR_DATE", date.as_bytes()),
        ];
        let saved = values.iter().map(|(k, _)| (*k, std::env::var_os(k))).collect();
        for (k, v) in values {
            std::env::set_var(k, std::ffi::OsStr::from_bytes(v));
        }
        ExportedAuthor { saved }
    }
}

impl Drop for ExportedAuthor {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..) {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

/// `<git-dir>/index.lock` as a `COMMIT_NORMAL` commit's hooks see it.
///
/// `prepare_index()` returns `get_lock_file_path(&index_lock)` for `-a` and `-i`
/// (builtin/commit.c:451), and `run_commit_hook()` exports that path to every
/// hook on the commit path as `GIT_INDEX_FILE` (`commit.c:1744`). So a hook under
/// `git commit -am ...` is pointed at `.git/index.lock`, not at `.git/index` —
/// measured against git 2.55.0 with a `pre-commit` hook that echoes
/// `${GIT_INDEX_FILE##*/}`, which prints `index.lock` there and `index` for a
/// plain `git commit`.
///
/// git can hold that lock for the whole command because every index write it
/// makes goes through the lockfile it already owns. This port cannot: its index
/// writes go through gitoxide, which takes `<index>.lock` itself with
/// `Fail::Immediately`, so a lock held across the tree build would collide with
/// the port's own `write_locked_index()` equivalent. The lock therefore exists
/// exactly around each hook — created before the child is spawned, released as
/// soon as it returns — which is the window in which anything can observe it.
///
/// Release replays what the hook staged into the real index, which is git's
/// `commit_lock_file(&index_lock)` (builtin/commit.c:242) applied to that one
/// file: a `pre-commit` auto-formatter that runs `git add` has its staging land
/// in the commit, exactly as it did when the hook was handed `.git/index`
/// directly.
struct HookIndexLock {
    /// `<git-dir>/index.lock`, handed to the hook as `GIT_INDEX_FILE`.
    lock: std::path::PathBuf,
    /// `<git-dir>/index`, where the hook's staging is replayed on release.
    index: std::path::PathBuf,
}

impl HookIndexLock {
    /// Run `hook` with `<git-dir>/index.lock` in place when `armed`, and with
    /// nothing changed when it is not — `COMMIT_AS_IS` and `COMMIT_PARTIAL` name
    /// a file that is already there.
    ///
    /// `index_file` is the path the caller exports, so the guard and the child
    /// cannot disagree about which file is meant.
    fn around<T>(
        repo: &gix::Repository,
        armed: bool,
        event: &str,
        index_file: &std::path::Path,
        hook: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        // Nothing can observe the lock when there is no hook to spawn, and a
        // repository without hooks is the common case: creating and removing the
        // file anyway would be three writes per `commit -a` that no one reads.
        if !armed || !crate::hooks::exists(repo, event)? {
            return hook();
        }
        Self::hold(repo, true, index_file, hook)
    }

    /// Run `child` with the lock in place when `armed`, whatever the child is —
    /// also the editor, which git runs while it holds `index.lock`
    /// (builtin/commit.c:1119-1127).
    fn hold<T>(
        repo: &gix::Repository,
        armed: bool,
        index_file: &std::path::Path,
        child: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if !armed {
            return child();
        }
        let guard = Self::take(repo, index_file)?;
        let out = child();
        // The replay runs even when the hook refused: git rolls the lock back at
        // that point, and this port's rollback is [`StagedIndex`], which puts the
        // whole index back regardless of what was replayed into it.
        guard.release()?;
        out
    }

    /// `repo_hold_locked_index(&index_lock, LOCK_DIE_ON_ERROR)` plus the
    /// `write_locked_index()` that fills it (builtin/commit.c:443-449): the lock
    /// carries the staged index, since that is what git wrote into it.
    fn take(repo: &gix::Repository, lock: &std::path::Path) -> Result<Self> {
        let index = repo.index_path();
        // A lock left behind by a killed run must not be inherited, and a foreign
        // holder must not be stolen — `create_new` is git's `O_EXCL`.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock)
        {
            Ok(_) => {}
            Err(e) => anyhow::bail!(
                "Unable to create '{}': {e}\n\n\
                 Another git process seems to be running in this repository.",
                lock.display()
            ),
        }
        let guard = Self {
            lock: lock.to_path_buf(),
            index,
        };
        std::fs::copy(&guard.index, &guard.lock)?;
        Ok(guard)
    }

    /// `commit_lock_file(&index_lock)` for whatever the hook staged, then the
    /// lock is gone.
    fn release(self) -> Result<()> {
        if std::fs::read(&self.lock).ok() != std::fs::read(&self.index).ok() {
            std::fs::copy(&self.lock, &self.index)?;
        }
        Ok(())
    }
}

impl Drop for HookIndexLock {
    /// `rollback_lock_file()` on every exit the release did not take — a `?` in
    /// the replay, or a panic. Leaving the file behind would make the next
    /// command in the repository think a foreign writer is holding the index.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock);
    }
}

impl StagedIndex {
    /// `repo_hold_locked_index(&index_lock)` — park the current index so it can be
    /// put back. Moving it aside is not an option: the staging that follows reads
    /// the index it is extending.
    fn hold(repo: &gix::Repository) -> Result<Self> {
        let index = repo.index_path();
        let mut guard = Self {
            index,
            original: None,
            keep: false,
        };
        if guard.index.exists() {
            let original = guard.index.with_file_name(PRESTAGE_INDEX);
            // A copy left behind by a killed run must not be inherited.
            let _ = std::fs::remove_file(&original);
            std::fs::copy(&guard.index, &original)?;
            guard.original = Some(original);
        }
        Ok(guard)
    }

    /// git's `commit_index_files()`: the staging stands.
    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for StagedIndex {
    fn drop(&mut self) {
        match &self.original {
            Some(original) if self.keep => {
                let _ = std::fs::remove_file(original);
            }
            Some(original) => {
                let _ = std::fs::rename(original, &self.index);
            }
            // There was no index before the staging ran, so git's rollback leaves
            // the repository without one.
            None if !self.keep => {
                let _ = std::fs::remove_file(&self.index);
            }
            None => {}
        }
    }
}

/// Installs a prepared index as the repository's index for the lifetime of the
/// guard, restoring the original on drop — the equivalent of git pointing
/// `the_repository->index_file` at its `next-index-<pid>` file and rolling back.
///
/// The original file is *moved* aside rather than copied, so it comes back with
/// its inode, mode and mtime intact, and the restore runs on every exit path
/// including a panic. The caller holds `index.lock` for the whole window — the
/// `index_lock` git's own `prepare_index()` writes with `LOCK_DIE_ON_ERROR` and
/// keeps uncommitted (builtin/commit.c:456-465, :533-539) — so a concurrent writer
/// (stock git included) cannot walk into the swap.
struct IndexSwap {
    /// The repository index path the prepared index was written to.
    index: std::path::PathBuf,
    /// Where the original was moved, or `None` when there was no index file.
    backup: Option<std::path::PathBuf>,
}

impl IndexSwap {
    /// Move the real index aside and write `prepared` in its place, under the
    /// `index.lock` the caller holds.
    fn install(repo: &gix::Repository, prepared: &gix::index::File) -> Result<Self> {
        let index = repo.index_path();
        let mut guard = IndexSwap { index, backup: None };
        if guard.index.exists() {
            let backup = guard.index.with_file_name("index.zvcs-dry-run");
            std::fs::rename(&guard.index, &backup)?;
            guard.backup = Some(backup);
        }
        let mut bytes = Vec::new();
        // The dry-run swap stands in for git's partial-commit `false_lock`
        // (`next-index-<pid>`, builtin/commit.c:541-550), which is written by the
        // same `write_locked_index()` -> `do_write_index()` pair as the real
        // index — `skip_hash` and all (read-cache.c:2830-2831). A hook that reads
        // this index through `GIT_INDEX_FILE` therefore sees the trailer the
        // repository asked for, not the one this code path felt like writing.
        prepared.write_to(&mut bytes, crate::config::index_write_options(repo))?;
        std::fs::write(&guard.index, &bytes)?;
        Ok(guard)
    }
}

impl Drop for IndexSwap {
    fn drop(&mut self) {
        match &self.backup {
            Some(b) => {
                let _ = std::fs::rename(b, &self.index);
            }
            None => {
                let _ = std::fs::remove_file(&self.index);
            }
        }
    }
}

/// The commented block git puts below the message in the editor buffer: the
/// cleanup-mode-specific hint (or, for `scissors`, the cut line) followed by a
/// minimal status header.
///
/// The hint wording is git's, chosen by cleanup mode in `prepare_to_commit()`.
/// The status body is the whole of `wt_status_print()` — see
/// [`super::status::commit_template_block`] for the settings it runs under.
fn editor_status_block(
    repo: &gix::Repository,
    comment: &str,
    cleanup: Cleanup,
    whence: Whence,
    // The identity the commit will record, which the block names whenever it
    // differs from the committer's.
    author: &gix::actor::Signature,
    // `author_date_is_interesting()` (builtin/commit.c:694): the author date is
    // shown when it was inherited or forced rather than taken from the clock.
    date_is_interesting: bool,
    // `allow_empty_message` picks the hint pair without the "empty message
    // aborts" clause (builtin/commit.c:946-959): with it, an empty message does
    // not abort.
    allow_empty_message: bool,
) -> Result<String> {
    let mut buf = String::new();
    // `prepare_to_commit()` warns above everything else when an operation is being
    // concluded, and moves the scissors line above the warning with it so the
    // warning survives a `--cleanup=scissors` message.
    if whence != Whence::Commit {
        if cleanup == Cleanup::Scissors {
            buf.push_str(&scissors_line(comment));
        }
        let (what, refname) = match whence {
            Whence::Merge => ("merge", "MERGE_HEAD"),
            _ => ("cherry-pick", "CHERRY_PICK_HEAD"),
        };
        // `status_printf_ln()` comments each line, indents nothing after a leading
        // tab, and its `trail` adds the blank line before git's own `fprintf("\n")`.
        buf.push_str(&format!(
            "{comment}\n\
             {comment} It looks like you may be committing a {what}.\n\
             {comment} If this is not correct, please run\n\
             {comment}\tgit update-ref -d {refname}\n\
             {comment} and try again.\n\
             \n"
        ));
    }
    buf.push('\n');
    match cleanup {
        Cleanup::Strip => {
            buf.push_str(&format!(
                "{comment} Please enter the commit message for your changes. Lines starting\n"
            ));
            buf.push_str(&if allow_empty_message {
                format!("{comment} with '{comment}' will be ignored.\n")
            } else {
                format!("{comment} with '{comment}' will be ignored, and an empty message aborts the commit.\n")
            });
        }
        // Already emitted above when an operation is being concluded.
        Cleanup::Scissors if whence == Whence::Commit => buf.push_str(&scissors_line(comment)),
        Cleanup::Scissors => {}
        Cleanup::Whitespace | Cleanup::Verbatim => {
            buf.push_str(&format!(
                "{comment} Please enter the commit message for your changes. Lines starting\n"
            ));
            buf.push_str(&format!(
                "{comment} with '{comment}' will be kept; you may remove them yourself if you want to.\n"
            ));
            if !allow_empty_message {
                buf.push_str(&format!("{comment} An empty message aborts the commit.\n"));
            }
        }
    }
    // The three conditional identity lines (builtin/commit.c:998-1019). Each is a
    // `status_printf_ln` whose leading `%s` is `"\n"` for the *first* one shown
    // and `""` afterwards, so the group opens with a bare comment line and the
    // whole group vanishes when none of the three applies.
    let committer = repo
        .committer()
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("unable to determine committer identity"))?
        .to_owned()?;
    let mut shown = false;
    let mut ident_line = |buf: &mut String, body: String| {
        if !shown {
            buf.push_str(&format!("{comment}\n"));
            shown = true;
        }
        buf.push_str(&format!("{comment} {body}\n"));
    };
    // `ident_cmp()` (ident.c:724-736) compares the address first and the name
    // second; the date is no part of it.
    if (&author.email, &author.name) != (&committer.email, &committer.name) {
        ident_line(
            &mut buf,
            format!("Author:    {} <{}>", author.name, author.email),
        );
    }
    // `show_ident_date(&ai, DATE_MODE(NORMAL))`.
    if date_is_interesting {
        ident_line(
            &mut buf,
            format!(
                "Date:      {}",
                author.time.format_or_unix(gix::date::time::format::DEFAULT)
            ),
        );
    }
    if !crate::committer_ident_sufficiently_given(&repo) {
        ident_line(
            &mut buf,
            format!("Committer: {} <{}>", committer.name, committer.email),
        );
    }
    // `status_printf_ln(s, GIT_COLOR_NORMAL, "%s", "")` — "Add new line for
    // clarity" (builtin/commit.c:1021).
    buf.push_str(&format!("{comment}\n"));
    Ok(buf)
}

/// git's `wt_status_add_cut_line()`: the `>8` scissors line plus the two-line
/// explanation, each commented with the configured prefix.
fn scissors_line(comment: &str) -> String {
    super::status::CUT_LINE
        .lines()
        .map(|line| format!("{comment} {line}\n"))
        .collect()
}

/// `--trailer <token>[(=|:)<value>]`:
///
/// ```c
/// if (amend_file_with_trailers(git_path_commit_editmsg(), &trailer_args))
///         die(_("unable to pass trailers to --trailers"));
/// ```
///
/// (builtin/commit.c:1070-1072.) `amend_file_with_trailers()` weighs the
/// arguments before the message file is even read, so a rejected `--trailer`
/// records no commit at all. It runs in-process, not as the
/// `interpret-trailers` builtin: the file is read without
/// `strbuf_complete_line()`, so `-F` text with no final newline gets its trailer
/// on the very next line.
fn apply_trailers(
    msg_path: &std::path::Path,
    trailers: &[String],
    cfg: &super::interpret_trailers::TrailerConfig,
) -> Result<()> {
    if !super::interpret_trailers::amend_file_with_trailers(msg_path, trailers, cfg)? {
        crate::git_fatal!("unable to pass trailers to --trailers");
    }
    Ok(())
}

/// ```c
/// static int rest_is_empty(const struct strbuf *sb, int start)
/// {
///         /* Check if the rest is just whitespace and Signed-off-by's. */
///         for (i = start; i < sb->len; i++) {
///                 ...
///                 if (strlen(sign_off_header) <= eol - i &&
///                     starts_with(sb->buf + i, sign_off_header)) {
///                         i = eol;
///                         continue;
///                 }
///                 while (i < eol)
///                         if (!isspace(sb->buf[i++]))
///                                 return 0;
///         }
///         return 1;
/// }
/// ```
///
/// (sequencer.c:1186-1210.) A `Signed-off-by: ` line counts as nothing: a
/// message that is only sign-offs is an empty message, which is what makes `git
/// commit -s` on an otherwise blank buffer refuse rather than record a commit
/// whose subject is the sign-off. Comment lines are *not* exempt here — they are
/// already gone by the time this runs, stripped by `cleanup_message()`.
fn rest_is_empty(rest: &str) -> bool {
    /// `sign_off_header` (commit.h).
    const SIGN_OFF_HEADER: &str = "Signed-off-by: ";
    rest.split('\n')
        .all(|line| line.starts_with(SIGN_OFF_HEADER) || line.chars().all(|c| c.is_ascii_whitespace()))
}

/// Port of `template_untouched()` (sequencer.c:1240-1256): true when the
/// cleaned-up message is the cleaned-up template with nothing after it that
/// `rest_is_empty()` counts, which aborts the commit. `verbatim` cleanup exempts
/// a non-empty message.
fn template_untouched(message: &str, template: &str, cleanup: Cleanup, _comment: &str) -> bool {
    if cleanup == Cleanup::Verbatim && !message.is_empty() {
        return false;
    }
    // `if (!skip_prefix(sb->buf, tmpl.buf, &start)) start = sb->buf;`
    let rest = message.strip_prefix(template).unwrap_or(message);
    rest_is_empty(rest)
}

/// Settle `s->verbose` the way `cmd_commit()` does:
///
/// ```c
/// verbose = -1; /* unspecified */
/// ...
/// if (verbose == -1)
///         verbose = (config_commit_verbose < 0) ? 0 : config_commit_verbose;
/// ```
///
/// (builtin/commit.c:1820, :1827-1828.) The command line wins outright, and
/// `commit.verbose` only speaks for an unspecified one. That config is read with
/// `git_config_bool_or_int()` (builtin/commit.c:1688-1691), so it takes both a
/// boolean spelling and a number — and a *negative* number is floored to zero
/// rather than being the truthy value `if (s->verbose)` would otherwise see.
fn resolve_verbose(cli: Option<u32>, snap: &gix::config::Snapshot<'_>) -> u32 {
    if let Some(n) = cli {
        return n;
    }
    // `git_parse_maybe_bool_text()` first (config.c): the boolean spellings
    // answer 1/0, anything else falls through to `git_config_int()`.
    let Some(raw) = snap.string("commit.verbose") else {
        return 0;
    };
    let raw = raw.to_string();
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => 1,
        "false" | "no" | "off" | "" => 0,
        other => other.parse::<i64>().unwrap_or(0).max(0) as u32,
    }
}

/// Resolve `--cleanup=<mode>` (else `commit.cleanup`) into git's
/// `commit_msg_cleanup_mode` — a port of `get_cleanup_mode()`, whose `default`
/// and `scissors` answers both depend on whether an editor is used.
fn resolve_cleanup(
    arg: Option<&str>,
    snap: &gix::config::Snapshot<'_>,
    use_editor: bool,
) -> Result<Cleanup> {
    let configured = snap.string("commit.cleanup").map(|v| v.to_string());
    let mode = arg.or(configured.as_deref());
    Ok(match mode {
        None | Some("default") => {
            if use_editor {
                Cleanup::Strip
            } else {
                Cleanup::Whitespace
            }
        }
        Some("verbatim") => Cleanup::Verbatim,
        Some("whitespace") => Cleanup::Whitespace,
        Some("strip") => Cleanup::Strip,
        Some("scissors") => {
            if use_editor {
                Cleanup::Scissors
            } else {
                Cleanup::Whitespace
            }
        }
        Some(other) => crate::git_fatal!("Invalid cleanup mode {other}"),
    })
}

/// Write the commit object, optionally carrying a `gpgsig` header.
///
/// git signs the *unsigned* serialization and then inserts the detached signature
/// as an extra header, which is exactly what happens here: the object is encoded
/// once without the header, handed to `sign_buffer()`, and re-encoded with
/// `gpgsig` first among the extra headers — the slot git writes it in. What the
/// signature looks like is the backend's business: armored PGP for
/// `openpgp`/`x509`, an `SSH SIGNATURE` block for `ssh`.
/// The `encoding` header `commit_tree_extended()` writes: present only when
/// `i18n.commitEncoding` names something other than UTF-8.
///
/// ```c
/// /* Not having i18n.commitencoding is the same as having utf-8 */
/// encoding_is_utf8 = is_encoding_utf8(git_commit_encoding);
/// ```
///
/// (commit.c:1702-1703.) `is_encoding_utf8()` compares through
/// `same_utf_encoding()`, which strips the `utf` prefix and an optional `-` from
/// both sides before a case-insensitive compare — so `utf8`, `UTF-8` and `Utf-8`
/// all mean the default and write no header.
pub(super) fn commit_encoding(repo: &gix::Repository) -> Option<gix::bstr::BString> {
    repo.config_snapshot()
        .string("i18n.commitEncoding")
        .and_then(|v| {
            let name = v.to_str_lossy();
            let utf8 = name.eq_ignore_ascii_case("utf-8") || name.eq_ignore_ascii_case("utf8");
            (!utf8).then_some(v)
        })
}

pub(crate) fn write_commit_object(
    repo: &gix::Repository,
    committer: &gix::actor::Signature,
    author: &gix::actor::Signature,
    // A commit message is bytes, not text: `--file`, a picked commit's own
    // message and a `-m` argument can all be non-UTF-8, and re-encoding one on
    // the way in would change the object.
    message: &gix::bstr::BStr,
    tree: ObjectId,
    parents: Vec<ObjectId>,
    signer: Option<&crate::gitsig::Signer>,
) -> Result<ObjectId> {
    let commit = gix::objs::Commit {
        tree,
        parents: parents.into(),
        author: author.clone(),
        committer: committer.clone(),
        // `if (!encoding_is_utf8) strbuf_addf(buffer, "encoding %s\n", git_commit_encoding);`
        // (commit.c:1723-1724, in `commit_tree_extended`'s buffer builder) — every commit
        // git writes carries the header, not just `commit-tree`'s.
        encoding: commit_encoding(repo),
        message: message.into(),
        extra_headers: Vec::new(),
    };
    let mut buffer = Vec::new();
    gix::objs::WriteTo::write_to(&commit, &mut buffer)?;
    // `if (encoding_is_utf8 && !ensure_utf8(&buffer)) fprintf(stderr, _(commit_utf8_warn));`
    // (commit.c:1770-1772). The whole buffer, headers included, is checked: a byte
    // that is not UTF-8 is taken for Latin-1 and transcribed, so `commit -m` with a
    // raw \xe9 records `\xc3\xa9` unless `i18n.commitEncoding` names the encoding.
    if commit.encoding.is_none() && !super::commit_tree::verify_utf8(&mut buffer) {
        eprint!(
            "Warning: commit message did not conform to UTF-8.\n\
             You may want to amend it after fixing the message, or set the config\n\
             variable i18n.commitEncoding to the encoding your project uses.\n"
        );
    }
    if let Some(s) = signer {
        // Both backends already carry the whole text of git's own diagnostic —
        // `sign_buffer_gpg`'s `gpg failed to sign the data:` wrapper around gpg's
        // status stream (gpg-interface.c:1045) and `sign_buffer_ssh`'s verbatim
        // relay of ssh-keygen's stderr (gpg-interface.c:1125) — so all that is
        // left here is the `error: ` prefix and the `die()` on top, which is
        // `commit_tree_extended`'s failure: `fatal:` at 128, not this port's own
        // voice at 1. A `Fatal` came from `get_signing_key()` instead, which dies
        // on the spot with nothing after it.
        let sig = s.sign(&buffer).map_err(|e| match e {
            // Reported in full already (an invalid `gpg.format`); only the exit
            // code is left, and `commit_tree_extended`'s `die()` never runs
            // because git stopped inside the config reader instead.
            crate::gitsig::SignFailure::Silent => {
                anyhow::Error::new(crate::fatal::Silent(crate::fatal::EXIT_FATAL))
            }
            crate::gitsig::SignFailure::Fatal(m) => crate::fatal::die(m),
            crate::gitsig::SignFailure::Error(m) => {
                eprintln!("{}", crate::gitsig::report("error: ", &m));
                crate::fatal::die("failed to write commit object")
            }
        })?;
        // `add_header_signature()` (commit.c:1843) on the checked buffer.
        crate::gitsig::add_header_signature(&mut buffer, &sig, repo.object_hash());
    }
    Ok(gix::objs::Write::write_buf(&repo.objects, gix::objs::Kind::Commit, &buffer).map_err(|e| anyhow::anyhow!("{e}"))?)
}

/// git's "false index" for a partial commit — `git commit <pathspec>...`, its
/// default `--only`/`-o` mode.
///
/// It is a real file on disk holding HEAD's tree with only the matched pathspec
/// paths replaced by their WORKING-TREE content: a present file is
/// added/modified, a tracked path whose worktree file is gone is deleted, and
/// every other path keeps its HEAD version — so any staged (index) changes to
/// *other* paths are disregarded. The commit is built from this file rather than
/// from the repository's index, and the same matched paths are separately staged
/// into the real on-disk index (leaving unrelated index entries untouched) so
/// later commits see them.
///
/// A pathspec matches a path when the path equals it or lives under `<spec>/`;
/// literal files and directory prefixes are supported, as are the worktree globs
/// the dirwalk resolves. Blob hashing and mode detection mirror `git add`.
///
/// It is a file rather than an in-memory index because the hooks have to be able
/// to see it and write to it. git
/// creates it in `prepare_index()` (builtin/commit.c:541-555) — steps (4) to (8)
/// of the partial-commit plan spelled out at `:497-515` — hands its path to
/// `prepare_to_commit()`, and exports that path to every commit hook as
/// `GIT_INDEX_FILE`. So a `pre-commit` hook that runs `git add` under `--only`
/// stages into *this* index, its staging lands in the commit, and the real index
/// is left alone; measured against git 2.55.0, a hook staging an unrelated path
/// under `git commit --only <p>` puts that path in the commit but not in the
/// repository's index.
///
/// Two consequences the port has to keep, both measured:
///
/// * the file is built *before* the hook runs, so a hook that rewrites a listed
///   file without staging it does not change what is committed — `--only` records
///   the worktree as it was when the command started;
/// * paths the user staged but did not name stay out of the commit, hook or no
///   hook, because the base is HEAD's tree rather than the index.
struct PartialIndex {
    /// Where the false index lives, and the value the hooks see in
    /// `GIT_INDEX_FILE`. git's is `<git-dir>/next-index-<pid>` held open as a
    /// lockfile, so what it actually exports is the `.lock` name
    /// (builtin/commit.c:541-544 with `get_lock_file_path()` at `:554`); this is
    /// the same name so a hook that reports its index reports git's.
    path: std::path::PathBuf,
    /// The false index itself, re-read from [`Self::path`] after a hook ran.
    index: gix::index::File,
    /// The real index with the named paths staged into it — git's steps (2)/(3),
    /// written into `index.lock` at preparation time and renamed over `.git/index`
    /// only if the commit is actually recorded. Dropping it unrenamed is
    /// `rollback_index_files()`'s `rollback_lock_file(&index_lock)`.
    real: Option<gix::lock::File>,
}

impl PartialIndex {
    /// Steps (0) through (8) of builtin/commit.c:497-515, up to the point where
    /// git returns the false index's path to its caller.
    fn prepare(repo: &gix::Repository, pathspecs: &[String]) -> Result<Self> {
        let (mut index, staged) = only_mode_stage(repo, pathspecs)?;
        // Steps (2)/(3), `:534-539`: the named paths go into the real index and
        // `cache_tree_update(WRITE_TREE_SILENT)` runs over it. That call *writes*
        // the tree objects it computes, and it happens here, before the hooks and
        // before the empty-commit refusal — so a partial commit that is turned away
        // still leaves those trees in the object store even though `.git/index` is
        // rolled back untouched. Only the rename of the written lock is deferred, to
        // [`Self::stage_into_real_index`] at the `commit_index_files()` moment.
        let mut real = crate::index_open::or_empty(repo)?;
        staged.apply_to(&mut real);
        super::write_tree::update_cache_tree_quietly(repo, &mut real);
        // `write_locked_index(the_repository->index, &index_lock, 0)` (builtin/commit.c:538-539):
        // the real index is written into its lock now, ahead of the false index, and left
        // there uncommitted; its `post-index-change` hook runs `0 0` before the false index's.
        let real = Some(crate::index_racy::write_uncommitted(repo, &mut real)?);
        // `hold_lock_file_for_update(&false_lock, git_path("next-index-%"PRIuMAX,
        // getpid()), LOCK_DIE_ON_ERROR)` (builtin/commit.c:541-544). The pid keeps
        // two concurrent partial commits in one repository off each other's file.
        let path = repo
            .git_dir()
            .join(format!("next-index-{}.lock", std::process::id()));
        index.set_path(&path);
        // A valid cache-tree in the false index is what makes the tree build below
        // cheap and what a hook's own `git add` extends rather than rebuilds.
        super::write_tree::update_cache_tree_quietly(repo, &mut index);
        // `create_base_index()` builds it with an `unpack_trees()` of HEAD, which marks it
        // `updated_workdir` (unpack-trees.c:2096) for the `post-index-change` hook; with no
        // HEAD it only discards the index (builtin/commit.c:316-319, :336).
        if repo.head_id().is_ok() {
            crate::index_racy::mark_updated_workdir();
        }
        crate::index_racy::write(repo, &mut index)?;
        Ok(Self { path, index, real })
    }

    /// `discard_index()` + `read_index_from(index_file)` (builtin/commit.c:1107-1109)
    /// for the partial case: whatever the hook staged into the false index becomes
    /// what this commit records.
    fn reread(&mut self, repo: &gix::Repository) -> Result<()> {
        self.index = gix::index::File::at_or_default_with_git_dir(
            &self.path,
            Some(repo.git_dir()),
            repo.object_hash(),
            // The same `index.skipHash` the write above honoured, so an index
            // written with a zeroed trailer reads back instead of failing
            // verification.
            crate::config::index_write_options(repo).skip_hash,
            gix::index::decode::Options::default(),
        )?;
        Ok(())
    }

    /// The tree the commit records: `cache_tree_update(the_repository->index, 0)`
    /// over the false index (builtin/commit.c:1111), which runs *after* the
    /// empty-commit refusal at `:1081` and so never fires for a commit that is
    /// turned away.
    fn tree(&self, repo: &gix::Repository) -> Result<ObjectId> {
        let hash = repo.object_hash();
        let mut editor = gix::objs::tree::Editor::new(gix::objs::Tree::empty(), &repo.objects, hash);
        {
            let backing = self.index.path_backing();
            for entry in self.index.entries() {
                let path = entry.path_in(backing);
                let mode = entry.mode.to_tree_entry_mode().ok_or_else(|| {
                    anyhow::anyhow!("index entry `{path}` has an unrepresentable mode")
                })?;
                editor.upsert(
                    path.split(|&b| b == b'/').map(|c| c.as_bstr()),
                    mode.kind(),
                    entry.id,
                )?;
            }
        }
        let tree_id = editor.write(|tree| repo.write_object(tree).map(|id| id.detach()))?;
        Ok(tree_id)
    }

    /// Steps (2)/(3) (builtin/commit.c:534-539): the named paths are staged into
    /// the *real* on-disk index, leaving every other entry alone, so the next
    /// command sees a ready index. It carries the repository's index-write options
    /// like every other write does (read-cache.c:2830-2831), and the
    /// `cache_tree_update()` git runs between the staging and the write
    /// (builtin/commit.c:537) is what leaves the real index with a *valid*
    /// cache-tree rather than the invalidated one `apply_to` produced — the
    /// partial commit's whole point is that the next command sees a ready index.
    ///
    /// git does this under `index_lock` at preparation time and only *renames* the
    /// result into place from `commit_index_files()`, once the commit object exists
    /// and `HEAD` has moved; every earlier exit reaches `rollback_index_files()`
    /// instead and the real index is left exactly as it was (builtin/commit.c:217-247,
    /// and the callers at `:1845`/`:1957`). [`Self::prepare`] wrote it into that lock,
    /// and this is the `commit_lock_file(&index_lock)` that renames it; dropping the
    /// lock instead is the rollback.
    ///
    /// Note that this replays the pre-hook staged set, not the false index: what
    /// a hook staged goes into the commit and stops there, which is git's
    /// behaviour and follows from the false index being the lock git rolls back
    /// (`rollback_lock_file(&false_lock)`, builtin/commit.c:244) while the real
    /// one is committed.
    fn stage_into_real_index(&mut self) -> Result<()> {
        if let Some(real) = self.real.take() {
            real.commit().map_err(|err| anyhow::anyhow!("{}", err.error))?;
        }
        Ok(())
    }
}

impl Drop for PartialIndex {
    /// `rollback_lock_file(&false_lock)` — the false index is torn down on every
    /// exit, the successful one included (`commit_index_files()` rolls it back
    /// after committing the real index, builtin/commit.c:243-244).
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `-i`/`--include <paths>`: refresh the *index-known* paths from the worktree,
/// which is what `add_files_to_cache()` does for git's `also` mode. Untracked
/// paths are not added — a pathspec that matches none of the index is fatal.
fn include_stage(
    repo: &gix::Repository,
    pathspecs: &[String],
    index: &gix::index::File,
) -> Result<StagedSet> {
    let tracked = tracked_map(index);
    let known: HashSet<BString> = tracked.keys().cloned().collect();
    // Unlike `--only`'s `list_paths()`, which `exit(1)`s on an unmatched pathspec, the
    // `also` arm's refusal after `add_files_to_cache()` ends the command with 128 (measured
    // against 2.56.0: `commit -i <untracked>` prints the `error:` line alone, exit 128).
    let set = stage_pathspecs(repo, pathspecs, &tracked, &known, &skip_worktree_paths(index), false)
        .map_err(|e| match e.downcast_ref::<crate::fatal::Silent>() {
            Some(crate::fatal::Silent(1)) => anyhow::Error::new(crate::fatal::Silent(128)),
            _ => e,
        })?;
    // `add_files_to_cache()`'s diff queue holds only the paths that differ from the index;
    // `diffcore_order()` reads `diff.orderFile` once there is one.
    let differs = !set.deletions.is_empty()
        || set
            .staged
            .iter()
            .any(|s| tracked.get(&s.path).is_none_or(|(id, mode)| *id != s.id || *mode != s.mode));
    if differs {
        QueuedOrder::default().queued(repo)?;
    }
    Ok(set)
}

/// The paths a sparse checkout marks `CE_SKIP_WORKTREE`, which is what
/// `list_paths()` tags and `add_remove_files()` then skips.
fn skip_worktree_paths(index: &gix::index::File) -> HashSet<BString> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|e| e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE))
        .map(|e| e.path_in(backing).to_owned())
        .collect()
}

/// HEAD's tree id, or `None` on an unborn branch — a pathspec-limited commit is
/// still allowed there, it just has no base to build upon:
///
/// ```c
/// static void create_base_index(const struct commit *current_head)
/// {
///         if (!current_head) {
///                 discard_index(the_repository->index);
///                 return;
///         }
/// ```
/// (builtin/commit.c:311-318, v2.55.0), and the matching
/// `list_paths(&partial, !current_head ? NULL : "HEAD", &pathspec)`
/// (builtin/commit.c:527) which skips the `overlay_tree_on_index()` so the
/// pathspecs are matched against the real index alone. So `git commit -m msg
/// <path>` makes the *initial* commit out of exactly the matched paths.
fn head_tree(repo: &gix::Repository) -> Result<Option<ObjectId>> {
    let Some(head_commit) = repo.head()?.try_peel_to_id()? else {
        return Ok(None);
    };
    Ok(Some(repo.find_commit(head_commit.detach())?.tree_id()?.detach()))
}

/// git's "false index" for a partial commit: HEAD's tree with only the matched
/// pathspec paths replaced by their worktree content. Everything else keeps its
/// HEAD version, so staged changes to other paths are disregarded.
///
/// The pathspecs are matched against git's `overlay_tree_on_index` view — the
/// real index unioned with HEAD's tree — so a path that is staged but not yet in
/// HEAD counts, while a wholly untracked one does not. The staged set is returned
/// alongside so the caller can replay it onto the real index without re-hashing.
fn only_mode_stage(
    repo: &gix::Repository,
    pathspecs: &[String],
) -> Result<(gix::index::File, StagedSet)> {
    let real = crate::index_open::or_empty(repo)?;
    let mut temp = match head_tree(repo)? {
        Some(head_tree_id) => {
            let mut temp = repo.index_from_tree(&head_tree_id)?;
            carry_unchanged_entries(&mut temp, &real);
            temp
        }
        // `create_base_index(NULL)`'s `discard_index()` (builtin/commit.c:317-320):
        // an unborn HEAD leaves the false index empty, so the initial commit
        // carries only the paths `add_remove_files()` puts back.
        None => gix::index::File::from_state(
            gix::index::State::new(repo.object_hash()),
            repo.index_path(),
        ),
    };
    // `if (!pattern->nr) return 0;` — `list_paths()` leaves the false index as
    // HEAD's tree when there is no pathspec at all, which is the whole of what
    // `--fixup=reword:` (git's `only` with no paths) commits. An empty pathspec
    // list must not read as "every path".
    if pathspecs.is_empty() {
        return Ok((temp, StagedSet { staged: Vec::new(), deletions: Vec::new() }));
    }
    let tracked = tracked_map(&temp);
    let mut known: HashSet<BString> = tracked.keys().cloned().collect();
    let backing = real.path_backing();
    known.extend(real.entries().iter().map(|e| e.path_in(backing).to_owned()));
    // `list_paths()` reads `ce_skip_worktree(ce)` off the *real* index, not the
    // HEAD-derived one this false index is built from.
    let skip_worktree = skip_worktree_paths(&real);
    let staged = stage_pathspecs(repo, pathspecs, &tracked, &known, &skip_worktree, true)?;
    staged.apply_to(&mut temp);
    Ok((temp, staged))
}

/// The half of `oneway_merge()` (unpack-trees.c) that `create_base_index()` is
/// built out of: an entry the tree and the index agree on keeps the *index's*
/// entry, not the tree's.
///
/// ```c
/// if (old && same(old, a)) {
///         …
///         add_entry(o, old, update, 0);
///         return 0;
/// }
/// return merged_entry(a, old, o);
/// ```
///
/// `create_base_index()` runs `unpack_trees()` with `index_only`, `merge` and
/// `oneway_merge` over `the_repository->index` as both source and destination
/// (builtin/commit.c:311-339), so the false index is not HEAD's tree read fresh:
/// every path whose HEAD version already matches the index carries the index
/// entry's *flags and stat data* across. `CE_SKIP_WORKTREE` is the one that shows:
/// without this, a partial commit in a sparse checkout reported every
/// sparse-excluded path as `deleted:` and the header as 100% present, because the
/// tree-derived index has no sparse bits and the files are genuinely not there.
///
/// `same()` is `(a->ce_mode == b->ce_mode) && oideq(&a->oid, &b->oid)` with the
/// intent-to-add bit masked out; a path the tree does not carry is simply absent
/// from `tree`, and one only the index has has already been dropped by the tree
/// read, which is `merged_entry()`/`deleted_entry()` respectively.
fn carry_unchanged_entries(tree: &mut gix::index::File, real: &gix::index::File) {
    if real.entries().is_empty() {
        return;
    }
    let backing = real.path_backing();
    let prior: HashMap<BString, &gix::index::Entry> = real
        .entries()
        .iter()
        .filter(|e| e.stage() == Stage::Unconflicted)
        .map(|e| (e.path_in(backing).to_owned(), e))
        .collect();
    let (entries, tree_backing) = tree.entries_mut_and_pathbacking();
    for entry in entries {
        let path = entry.path_in(tree_backing).to_owned();
        let Some(old) = prior.get(&path) else {
            continue;
        };
        if old.mode == entry.mode && old.id == entry.id {
            entry.stat = old.stat;
            entry.flags = old.flags;
        }
    }
}

/// A worktree file to write into an index: the blob that was hashed for it, its
/// mode and the stat data that lets a later `git status` skip re-reading it.
struct StagedFile {
    /// Repo-relative path.
    path: BString,
    /// The blob id written for the worktree content.
    id: ObjectId,
    /// The index mode derived from the file (regular, executable, symlink).
    mode: Mode,
    /// The worktree stat data recorded alongside the entry.
    stat: Stat,
}

/// The outcome of matching pathspecs (or, for `-a`, every tracked path) against
/// the worktree: entries to (re)write and paths that vanished and must go.
struct StagedSet {
    /// Paths whose worktree content was hashed into the object database.
    staged: Vec<StagedFile>,
    /// Tracked paths whose worktree file is gone.
    deletions: Vec<BString>,
}

impl StagedSet {
    /// Nothing matched — used to skip an index write entirely.
    fn is_empty(&self) -> bool {
        self.staged.is_empty() && self.deletions.is_empty()
    }

    /// Replace every touched path in `index` wholesale, then restore sort order.
    ///
    /// Each touched path is invalidated in the tree-cache, which is what git does
    /// from inside `add_index_entry_with_check()` (read-cache.c:1273-1274) and
    /// `remove_file_from_index()` (read-cache.c:632) for every single entry it
    /// adds or drops. Directories no path here touches keep their cached tree ids,
    /// so the `cache_tree_update()` that follows only re-serialises what moved.
    fn apply_to(&self, index: &mut gix::index::File) {
        let remove: HashSet<BString> = self
            .staged
            .iter()
            .map(|s| s.path.clone())
            .chain(self.deletions.iter().cloned())
            .collect();
        index.remove_entries(|_, path, _| remove.contains(&path.to_owned()));
        for s in &self.staged {
            index.dangerously_push_entry(s.stat, s.id, Flags::empty(), s.mode, s.path.as_ref());
        }
        index.sort_entries();
        for path in &remove {
            index.invalidate_path_in_tree(path.as_ref());
        }
    }
}

/// `report_path_error()` (dir.c:642-680) over `ps_matched` as `list_paths()` fills it: every
/// entry git considers is offered to `ce_path_match()` with the whole pathspec
/// (builtin/commit.c:268-280), so each element counts as matched once it names some path in
/// `known`, magic and wildcards included, and the exclusions as soon as anything matched
/// positively. Each unmatched element is reported before the command gives up.
///
/// `--only` runs it from `list_paths()`, ahead of everything that touches the worktree; the
/// `--include` arm reports after `add_files_to_cache()` has hashed the matched files.
fn report_unmatched_pathspecs(
    repo: &gix::Repository,
    pathspecs: &[String],
    known: &HashSet<BString>,
) -> Result<()> {
    // A known path that is present but unchanged still counts (its entry is simply left
    // alone), which is why the whole `known` set is searched, not just the paths that were
    // restaged. Each element is matched on its own, as `do_match_pathspec()` records a
    // positive item's `seen[i]` before any exclusion is applied (dir.c:548-575); the
    // matcher resolves the element against the current directory's prefix, as
    // `parse_pathspec(&pathspec, 0, PATHSPEC_PREFER_FULL, prefix, argv)` does
    // (builtin/commit.c:365-367).
    let mut seen = Vec::with_capacity(pathspecs.len());
    for p in pathspecs {
        seen.push(if crate::pathspec::is_exclude_element(p) {
            false
        } else {
            let single = super::log::PathspecMatcher::new(repo, std::slice::from_ref(p))?;
            known.iter().any(|x| single.matches(x))
        });
    }
    let unmatched = crate::pathspec::report_path_error_items(pathspecs, |i| seen[i], !known.is_empty());
    // `report_path_error()` writes `error:` and the caller exits 1 — this is not a `die()`,
    // so it is neither `fatal:` nor 128.
    for item in &unmatched {
        let p = item.map_or(".", |i| pathspecs[i].as_str());
        eprintln!("error: pathspec '{p}' did not match any file(s) known to git");
    }
    if !unmatched.is_empty() {
        return Err(anyhow::Error::new(crate::fatal::Silent(1)));
    }
    Ok(())
}

/// Hash the worktree content of every path matching `pathspecs`, and collect the
/// tracked paths the pathspecs match whose worktree file has vanished.
///
/// `tracked` is the base the deletion decision is taken against — HEAD's tree for
/// a partial (`--only`) commit, the real index for `-i`/`--include`. `known` is
/// the set of paths git will consider at all: only-mode uses the index overlaid
/// with HEAD, `--include` the index alone, and a pathspec matching nothing in it
/// is the fatal `did not match any file(s) known to git`. So neither mode ever
/// picks up a wholly untracked file, exactly as git's `list_paths()` and
/// `add_files_to_cache()` refuse to.
///
/// A pathspec matches a path when the path equals it or lives under `<spec>/`;
/// literal files and directory prefixes are supported, as are the worktree globs
/// the dirwalk resolves. Blob hashing and mode detection mirror `git add`.
///
/// A matched path whose worktree entry is a *directory* is a submodule gitlink and
/// is staged as mode 160000 from that submodule's checked-out HEAD, which is what
/// git's `add_to_index()` does for `S_ISDIR` via `index_path()`'s
/// `resolve_gitlink_ref()`.
fn stage_pathspecs(
    repo: &gix::Repository,
    pathspecs: &[String],
    tracked: &HashMap<BString, (ObjectId, Mode)>,
    known: &HashSet<BString>,
    skip_worktree: &HashSet<BString>,
    check_first: bool,
) -> Result<StagedSet> {
    if repo.workdir().is_none() {
        crate::git_fatal!("this operation must be run in a work tree");
    }

    if check_first {
        report_unmatched_pathspecs(repo, pathspecs, known)?;
    }

    // Walk the worktree for files matching the pathspecs (mirrors `git add`).
    let patterns: Vec<BString> = pathspecs
        .iter()
        .map(|s| BString::from(s.clone().into_bytes()))
        .collect();
    let options = repo
        .dirwalk_options()?
        .emit_tracked(true)
        .emit_ignored(Some(gix::dir::walk::EmissionMode::Matching));
    let dirwalk_index = repo.index_or_load_from_head_or_empty()?;
    let mut iter = repo.dirwalk_iter(dirwalk_index, patterns, Default::default(), options)?;

    // `add_remove_files()` hashes every listed path with `add_file_to_index()`, which asks for
    // `core.bigFileThreshold` before it reads a regular file.
    let big_file_refusal = crate::config::big_file_threshold_refusal(repo);

    let mut staged: Vec<StagedFile> = Vec::new();
    let mut staged_set: HashSet<BString> = HashSet::new();

    for item in iter.by_ref() {
        let entry = item?.entry;
        // Only regular files and symlinks carry stageable content.
        match entry.disk_kind {
            Some(gix::dir::entry::Kind::File) | Some(gix::dir::entry::Kind::Symlink) => {}
            _ => continue,
        }
        let path = entry.rela_path;
        // git only ever updates paths it already knows: `git commit <untracked>`
        // and `git commit -i <untracked>` both fail rather than adding the file.
        if !known.contains(&path) || skip_worktree.contains(&path) {
            continue;
        }
        let Some(abs) = repo.workdir_path(&path) else {
            continue;
        };
        let md = gix::index::fs::Metadata::from_path_no_follow(&abs)?;
        // A tracked path replaced by a directory is not stageable content.
        if md.is_dir() {
            continue;
        }
        let (bytes, mode) = if md.is_symlink() {
            let target = std::fs::read_link(&abs)?;
            #[cfg(unix)]
            let bytes = {
                use std::os::unix::ffi::OsStrExt;
                target.as_os_str().as_bytes().to_vec()
            };
            #[cfg(not(unix))]
            let bytes = target.to_string_lossy().into_owned().into_bytes();
            (bytes, Mode::SYMLINK)
        } else {
            if let Some(message) = &big_file_refusal {
                return Err(crate::fatal::die(message.clone()));
            }
            let bytes = std::fs::read(&abs)?;
            let mode = if md.is_executable() {
                Mode::FILE_EXECUTABLE
            } else {
                Mode::FILE
            };
            (bytes, mode)
        };
        let id = repo.write_blob(&bytes)?.detach();
        staged_set.insert(path.clone());
        staged.push(StagedFile { path, id, mode, stat: Stat::from_fs(&md)? });
    }

    // Recover the pathspec matcher (used to decide deletions) from the walk.
    let mut pathspec = match iter.into_outcome() {
        Some(outcome) => outcome.pathspec,
        None => anyhow::bail!("directory walk did not complete"),
    };

    // --- submodule gitlinks: record the submodule's checked-out HEAD (mode 160000)
    // The walk above yields only blobs and symlinks — a submodule worktree comes out
    // as `Kind::Repository` and is dropped there — so a gitlink would never reach the
    // partial commit's tree, and `git commit -- <submodule>` silently committed
    // nothing. git's `add_remove_files()` lstats every path `list_paths()` matched and
    // hands a directory to `add_to_index()`, which stores the submodule's HEAD
    // (`index_path()` → `resolve_gitlink_ref()`), *not* the value already staged in the
    // index. Driving this off `known` — the index overlaid with HEAD for `--only`, the
    // index alone for `-i` — is exactly the set `list_paths()` yields.
    //
    // A directory git cannot resolve a HEAD for (an uninitialized submodule, a plain
    // directory) is not an error: `ce_compare_gitlink()` reports an unresolvable
    // gitlink as unchanged, so the entry is left alone — neither restaged here nor
    // treated as a deletion below, since the directory does exist.
    for path in known {
        if staged_set.contains(path) || !pathspec.is_included(path.as_bstr(), Some(false)) {
            continue;
        }
        let Some(abs) = repo.workdir_path(path.as_bstr()) else {
            continue;
        };
        let Ok(md) = gix::index::fs::Metadata::from_path_no_follow(&abs) else {
            continue; // vanished — the deletion pass below owns this path
        };
        if !md.is_dir() {
            continue;
        }
        let Some(id) = gix::open(&abs)
            .ok()
            .and_then(|sub| sub.head_id().ok().map(|h| h.detach()))
        else {
            continue;
        };
        staged_set.insert(path.clone());
        staged.push(StagedFile {
            path: path.clone(),
            id,
            mode: Mode::COMMIT,
            stat: Stat::from_fs(&md).unwrap_or_default(),
        });
    }

    // Deletions: tracked paths matched by the pathspec whose worktree file is gone.
    //
    // ```c
    // /* p->util is skip-worktree */
    // if (p->util)
    //         continue;
    //
    // if (!lstat(p->string, &st)) { … add_to_index(…) }
    // else remove_file_from_index(the_repository->index, p->string);
    // ```
    //
    // (`add_remove_files()`, builtin/commit.c, over the list `list_paths()` built and
    // tagged with `ce_skip_worktree(ce)`.) An entry the sparse checkout deliberately left
    // out of the work tree is neither restaged nor removed — its absence means nothing.
    let mut deletions: Vec<BString> = Vec::new();
    for path in tracked.keys() {
        if staged_set.contains(path)
            || skip_worktree.contains(path)
            || !pathspec.is_included(path.as_bstr(), Some(false))
        {
            continue;
        }
        let gone = match repo.workdir_path(path.as_bstr()) {
            Some(p) => std::fs::symlink_metadata(p).is_err(),
            None => true,
        };
        if gone {
            deletions.push(path.clone());
        }
    }

    if !check_first {
        report_unmatched_pathspecs(repo, pathspecs, known)?;
    }

    Ok(StagedSet { staged, deletions })
}

/// Stage every *tracked* path whose worktree state diverges from the index —
/// `git commit -a`, which is `git add -u` over the whole worktree.
///
/// An unmerged path participates too, and that is the point of `git commit -a` after a
/// conflict: `add_files_to_cache()` stages the worktree content, which collapses the three
/// stages into one and resolves the path — `refresh_cache_or_die()` runs *after* it
/// (`prepare_index()`, builtin/commit.c), so there is nothing left to refuse by then.
/// Submodule gitlinks move to the submodule's
/// checked-out HEAD, which is what git's `-a` does (`add_files_to_cache()` diffs
/// with `ignore_submodule_ignore_config`, so a moved pointer shows up as modified
/// and `add_file_to_index()` re-resolves it). Untracked files are deliberately not
/// added, which is the whole distinction between `-a` and `git add -A`.
///
/// Content filters (`autocrlf`, `clean`/`smudge`) are not applied, matching the
/// same deviation `git add` carries in this port.
fn stage_tracked_changes(repo: &gix::Repository) -> Result<()> {
    if !repo.index_path().exists() {
        return Ok(());
    }
    let mut index = repo.open_index()?;
    let staged = collect_tracked_changes(repo, &index)?;
    staged.apply_to(&mut index);
    // `cache_tree_update(the_repository->index, WRITE_TREE_SILENT)`
    // (builtin/commit.c:461), which runs on this branch unconditionally and
    // *writes* the tree objects it computes. It is why a `git commit -a` whose
    // `pre-commit` hook then refuses still leaves the tree of the auto-staged
    // index in the object store — the staging is rolled back, the objects are not.
    // A cache-tree that is already valid mints nothing, which is `update_one()`'s
    // `it->entry_count != -1` early return.
    super::write_tree::write_cache_tree_only(repo, &mut index);
    // `add_files_to_cache()` + `write_locked_index()` (builtin/commit.c:454-465):
    // an ordinary index write, with the repository's options
    // (read-cache.c:2830-2831). Unconditional there too — the branch has no
    // "nothing changed" early exit, and `SKIP_IF_UNCHANGED` is not passed.
    crate::index_racy::write(repo, &mut index)?;
    Ok(())
}

/// The `-a`/`--all` scan itself: every stage-0 index entry whose worktree content,
/// mode or (for a gitlink) submodule HEAD moved, plus the tracked paths that
/// vanished. Split out from [`stage_tracked_changes`] so `--dry-run -a` can build
/// the prepared index without writing it.
fn collect_tracked_changes(
    repo: &gix::Repository,
    index: &gix::index::File,
) -> Result<StagedSet> {
    if repo.workdir().is_none() {
        crate::git_fatal!("this operation must be run in a work tree");
    }
    // `add_files_to_cache()`'s `run_diff_files()` (read-cache.c:4053-4064) asks
    // `is_submodule_modified()` about every unchanged gitlink and dies, before
    // anything is staged, on one whose `<path>/.git` is no git directory.
    if let Some((_, message)) = super::worktree_filespec::unusable_gitlinks(repo, index, |_| true).into_iter().next() {
        crate::git_fatal!("{message}");
    }
    let mut staged: Vec<StagedFile> = Vec::new();
    let mut deletions: Vec<BString> = Vec::new();
    let mut order = QueuedOrder::default();
    // `add_file_to_index()` hashes every entry `run_diff_files()` reports changed, and `index_fd()` asks
    // for `core.bigFileThreshold` first: an unparsable value dies at the first regular file it reaches.
    let big_file_refusal = crate::config::big_file_threshold_refusal(repo);
    let stat_ctx = match big_file_refusal {
        Some(_) => Some(super::read_tree::StatCtx::new(repo, index)?),
        None => None,
    };

    {
        let backing = index.path_backing();
        // An unmerged path has two or three entries; it is staged once, from the worktree,
        // with no baseline to compare against.
        let mut seen_unmerged: HashSet<BString> = HashSet::new();
        for e in index.entries() {
            // ```c
            // if (ce_skip_worktree(ce))
            //         continue;
            // ```
            //
            // (`run_diff_files()`, diff-lib.c, which is what `add_files_to_cache()`
            // drives.) A sparse checkout leaves the entries outside the cone absent from
            // the work tree on purpose; reading that absence as a deletion is what turns
            // `git commit -a` into a commit that empties the parts of the tree the user
            // never asked to see.
            if e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE) {
                continue;
            }
            let unmerged = e.stage() != Stage::Unconflicted;
            let path = e.path_in(backing).to_owned();
            if unmerged && !seen_unmerged.insert(path.clone()) {
                continue;
            }
            let Some(abs) = repo.workdir_path(&path) else {
                continue;
            };
            // A vanished (or unreadable) tracked path stages as a deletion — a
            // submodule whose whole worktree is gone included.
            let Ok(md) = gix::index::fs::Metadata::from_path_no_follow(&abs) else {
                order.queued(repo)?;
                deletions.push(path);
                continue;
            };
            // A directory is a submodule: stage its checked-out HEAD as the gitlink.
            // One that has no resolvable HEAD (uninitialized submodule, or a tracked
            // file replaced by a plain directory) is left untouched, matching
            // `ce_compare_gitlink()`'s "unresolvable reads as unchanged".
            if md.is_dir() {
                let Some(id) = gix::open(&abs)
                    .ok()
                    .and_then(|sub| sub.head_id().ok().map(|h| h.detach()))
                else {
                    continue;
                };
                if !unmerged && id == e.id && e.mode == Mode::COMMIT {
                    continue;
                }
                order.queued(repo)?;
                staged.push(StagedFile {
                    path,
                    id,
                    mode: Mode::COMMIT,
                    stat: Stat::from_fs(&md).unwrap_or_default(),
                });
                continue;
            }

            let (bytes, mode) = if md.is_symlink() {
                let target = std::fs::read_link(&abs)?;
                #[cfg(unix)]
                let bytes = {
                    use std::os::unix::ffi::OsStrExt;
                    target.as_os_str().as_bytes().to_vec()
                };
                #[cfg(not(unix))]
                let bytes = target.to_string_lossy().into_owned().into_bytes();
                (bytes, Mode::SYMLINK)
            } else {
                if let (Some(message), Some(ctx)) = (&big_file_refusal, &stat_ctx) {
                    let path = path.as_bstr();
                    if unmerged || ctx.probe(repo, e, path) != super::read_tree::Probe::Uptodate || ctx.match_stat_compares_data(e, path) {
                        return Err(crate::fatal::die(message.clone()));
                    }
                }
                let bytes = std::fs::read(&abs)?;
                let mode = if md.is_executable() {
                    Mode::FILE_EXECUTABLE
                } else {
                    Mode::FILE
                };
                (bytes, mode)
            };

            // Hash first, write only on a real change: an unmodified worktree
            // must not churn the index or touch the object database.
            let id = gix::objs::compute_hash(repo.object_hash(), gix::object::Kind::Blob, &bytes)?;
            if !unmerged && id == e.id && mode == e.mode {
                continue;
            }
            order.queued(repo)?;
            let id = repo.write_blob(&bytes)?.detach();
            staged.push(StagedFile {
                path,
                id,
                mode,
                stat: Stat::from_fs(&md)?,
            });
        }
    }

    Ok(StagedSet { staged, deletions })
}

/// git's editor path for `git commit` without `-m`: build a template from
/// `commit.template` and a commented status header, open it in the configured
/// editor, and return the cleaned-up message per `commit.cleanup`.
/// `determine_author_info()`'s `--author` half: `split_ident_line()` on the
/// value, then `fmt_ident(..., IDENT_STRICT)`.
///
/// The split is on the **first** `<` (mail starts after it) and the first `>`
/// after that; the name ends at the last non-space before the `<`, so leading
/// space survives the split and is removed later by `strbuf_addstr_without_crud`
/// — which is what makes `--author='  Padded   <  pad@x.invalid  >'` record
/// `Padded <pad@x.invalid>`. `IDENT_STRICT` refuses a value whose name is empty
/// before that cleanup runs.
///
/// A value with no `<`…`>` at all never reaches here: `cmd_commit` sends it to
/// [`find_author_by_nickname`] first.
fn parse_author_ident(s: &str) -> Result<(String, String)> {
    let bytes = s.as_bytes();
    let Some(open) = s.find('<') else {
        crate::git_fatal!("malformed --author parameter");
    };
    let Some(close) = s[open + 1..].find('>').map(|i| open + 1 + i) else {
        crate::git_fatal!("malformed --author parameter");
    };
    // `name_end`: the last non-space at or before `open - 1`, else the name is
    // empty. Everything before it — leading blanks included — is the raw name.
    let mut name_end = 0;
    for i in (0..open).rev() {
        if !bytes[i].is_ascii_whitespace() {
            name_end = i + 1;
            break;
        }
    }
    let raw_name = &s[..name_end];
    let raw_email = &s[open + 1..close];
    if raw_name.is_empty() {
        crate::git_fatal!("empty ident name (for <{raw_email}>) not allowed");
    }
    Ok((super::var::without_crud(raw_name), super::var::without_crud(raw_email)))
}

/// Port of `builtin/commit.c:find_author_by_nickname()`.
///
/// ```c
/// av[++ac] = "--all";
/// av[++ac] = "-i";
/// av[++ac] = buf.buf;            /* "--author=<nickname>" */
/// ...
/// revs.mailmap = &mailmap;
/// read_mailmap(revs.mailmap);
/// ...
/// commit = get_revision(&revs);
/// if (commit) { format_commit_message(commit, "%aN <%aE>", &buf, &ctx); return ...; }
/// die(_("--author '%s' is not 'Name <email>' and matches no existing author"), name);
/// ```
///
/// So the pattern is matched case-insensitively against the **mailmapped**
/// author line of every commit reachable from any ref, and the first commit the
/// walk yields supplies the identity — mailmapped as well, which is why an
/// address the mailmap rewrites away matches nothing.
fn find_author_by_nickname(repo: &gix::Repository, nickname: &str) -> Result<String> {
    let mailmap = std::sync::Arc::new(crate::mailmap::Mailmap::read(Some(repo)));
    let filter = crate::revfilter::CommitFilter {
        mailmap: Some(mailmap.clone()),
        author_res: crate::revfilter::compile_patterns(
            std::slice::from_ref(&nickname.to_string()),
            crate::revfilter::Dialect::Basic,
            true,
            crate::revfilter::Origin::Header,
        )?,
        output_encoding: crate::revfilter::log_output_encoding(repo, None),
        ..crate::revfilter::CommitFilter::default()
    };

    // `--all`: every ref, plus `HEAD`, peeled to the commits they name.
    let mut tips: Vec<ObjectId> = Vec::new();
    let mut push = |id: ObjectId, tips: &mut Vec<ObjectId>| {
        if !tips.contains(&id) {
            tips.push(id);
        }
    };
    for r in repo.references()?.all()?.filter_map(std::result::Result::ok) {
        if let Ok(id) = r.into_fully_peeled_id() {
            if repo.find_commit(id.detach()).is_ok() {
                push(id.detach(), &mut tips);
            }
        }
    }
    if let Ok(Some(id)) = repo.head()?.try_peel_to_id() {
        push(id.detach(), &mut tips);
    }

    if !tips.is_empty() {
        let walk = repo
            .rev_walk(tips)
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
            ))
            .all()?;
        for info in walk.flatten() {
            let commit = repo.find_commit(info.id)?;
            if filter.matches(&commit)? {
                let author = commit.author()?;
                let (name, email) = mailmap.mapped(author.name, author.email);
                return Ok(format!(
                    "{} <{}>",
                    String::from_utf8_lossy(&name),
                    String::from_utf8_lossy(&email)
                ));
            }
        }
    }
    crate::git_fatal!("--author '{nickname}' is not 'Name <email>' and matches no existing author");
}

/// The comment prefix: `core.commentChar` / `core.commentString`, which are one
/// knob in git 2.55, so the *last* of the two set anywhere in the merged
/// configuration wins. `auto` and an empty value give `#`.
///
/// This is the same value the trailer scan runs on, read through the same
/// function, so a message can never be cleaned with one prefix and scanned for
/// trailers with another.
pub(super) fn comment_prefix(snap: &gix::config::Snapshot<'_>) -> String {
    comment_prefix_full(snap).0
}

/// [`comment_prefix`] plus git's `auto_comment_line_char` flag, for the one
/// caller that has to know: `prepare_to_commit()` re-picks the character against
/// the message body when `auto` is configured.
fn comment_prefix_full(snap: &gix::config::Snapshot<'_>) -> (String, bool) {
    let (bytes, auto) = super::interpret_trailers::comment_string_full(snap.plumbing());
    (String::from_utf8_lossy(&bytes).into_owned(), auto)
}

/// The candidate list `adjust_comment_line_char()` picks from, in git's order.
const COMMENT_CHAR_CANDIDATES: &[u8] = b"#;@!$%^&|:";

/// ```c
/// static void adjust_comment_line_char(const struct strbuf *sb)
/// {
///         char candidates[] = "#;@!$%^&|:";
///         ...
///         cutoff = sb->len - ignored_log_message_bytes(sb->buf, sb->len);
///         if (!memchr(sb->buf, candidates[0], sb->len)) { comment_line_str = "#"; return; }
///         p = sb->buf;
///         candidate = strchr(candidates, *p);
///         if (candidate) *candidate = ' ';
///         for (p = sb->buf; p + 1 < sb->buf + cutoff; p++)
///                 if ((p[0] == '\n' || p[0] == '\r') && p[1]) {
///                         candidate = strchr(candidates, p[1]);
///                         if (candidate) *candidate = ' ';
///                 }
///         for (p = candidates; *p == ' '; p++) ;
///         if (!*p) die(_("unable to select a comment character that is not used\n"
///                        "in the current commit message"));
///         comment_line_str = xstrfmt("%c", *p);
/// }
/// ```
///
/// (builtin/commit.c:700-736.) Under `core.commentChar = auto` this runs against
/// the message body — after `-s` has appended its trailer, before the status
/// block is built — and moves the comment character off any candidate the body
/// already starts a line with. Without it a body line beginning with `#` is
/// treated as a comment and **deleted** by the `strip` cleanup an editor implies:
/// content lost at exit 0 with no diagnostic.
///
/// Three details that are easy to get wrong. The early return tests for `#`
/// anywhere in the whole buffer, not only at a line start and not bounded by
/// `cutoff` — a `#` in the middle of a line is enough to trigger the search. The
/// very first byte of the buffer counts as a line start even though the loop
/// below only looks after `\n`/`\r`. And `cutoff` excludes the trailing comment
/// run `ignored_log_message_bytes()` finds, so a `# Conflicts:` block left by a
/// stopped merge does not rule its own character out.
fn adjust_comment_line_char(body: &str) -> Result<String> {
    let buf = body.as_bytes();
    if !buf.contains(&COMMENT_CHAR_CANDIDATES[0]) {
        return Ok((COMMENT_CHAR_CANDIDATES[0] as char).to_string());
    }
    let cutoff = buf.len() - ignore_non_trailer(buf);
    let mut candidates = COMMENT_CHAR_CANDIDATES.to_vec();
    let mut strike = |c: u8| {
        if let Some(i) = candidates.iter().position(|&x| x == c) {
            candidates[i] = b' ';
        }
    };
    if let Some(&first) = buf.first() {
        strike(first);
    }
    for i in 0..cutoff.saturating_sub(1) {
        if (buf[i] == b'\n' || buf[i] == b'\r') && buf[i + 1] != 0 {
            strike(buf[i + 1]);
        }
    }
    match candidates.iter().find(|&&c| c != b' ') {
        Some(&c) => Ok((c as char).to_string()),
        None => Err(crate::fatal::die(
            "unable to select a comment character that is not used\n\
             in the current commit message",
        )),
    }
}

/// git's `commit_msg_cleanup_mode` (builtin/commit.c), resolved by
/// [`resolve_cleanup`] from `--cleanup`/`commit.cleanup` and whether an editor
/// is used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cleanup {
    /// `strip` (`COMMIT_MSG_CLEANUP_ALL`) — whitespace cleanup plus comment lines.
    Strip,
    /// `whitespace` (`COMMIT_MSG_CLEANUP_SPACE`).
    Whitespace,
    /// `verbatim` (`COMMIT_MSG_CLEANUP_NONE`) — the message is recorded as typed.
    Verbatim,
    /// `scissors` — whitespace cleanup after truncating at the `>8` cut line.
    Scissors,
}

/// Apply git's `cleanup_message()`: `scissors` (and any `-v`/`--verbose` run)
/// first truncates the buffer at the `>8` cut line, then `verbatim` leaves the
/// text untouched while the others trim trailing whitespace, collapse runs of
/// blank lines and drop leading/trailing blank lines. `strip` additionally
/// removes lines beginning with the comment prefix.
pub(super) fn cleanup_message(raw: &str, comment: &str, mode: Cleanup, verbose: bool) -> String {
    // `strbuf_setlen(msg, wt_status_locate_end(...))` — the cut line and
    // everything below it never reach the commit.
    let raw = if verbose || mode == Cleanup::Scissors {
        let bytes = raw.as_bytes();
        let cend = super::interpret_trailers::c_len(bytes);
        &raw[..super::interpret_trailers::locate_end(bytes, bytes.len(), cend, comment.as_bytes())]
    } else {
        raw
    };
    if let Cleanup::Verbatim = mode {
        return raw.to_string();
    }
    let strip_comments = matches!(mode, Cleanup::Strip);

    let mut out: Vec<&str> = Vec::new();
    let mut prev_blank = true; // drop leading blank lines
    for line in raw.lines() {
        if strip_comments && line.starts_with(comment) {
            continue;
        }
        let line = line.trim_end();
        let blank = line.is_empty();
        if blank && prev_blank {
            continue;
        }
        out.push(line);
        prev_blank = blank;
    }
    while out.last() == Some(&"") {
        out.pop();
    }
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// Expand a leading `~`/`~/` to `$HOME`, as git does for path-valued config.
fn expand_tilde(tok: &str) -> std::path::PathBuf {
    if tok == "~" {
        if let Some(h) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(h);
        }
    } else if let Some(rest) = tok.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(h).join(rest);
        }
    }
    std::path::PathBuf::from(tok)
}

/// Port of `lookup_commit_reference_by_name()` (commit.c:109-126), which is how
/// `git commit` resolves the argument of `-C`/`-c`, `--squash` and `--fixup`:
///
/// ```c
/// if (repo_get_oid_committish(the_repository, name, &oid))
///         return NULL;
/// commit = lookup_commit_reference_gently(the_repository, &oid, quiet);
/// ```
///
/// `quiet` is 0 here, so the chain peels tags and an object that does not end at
/// a commit is reported by `object_as_type()`'s `error: object %s is a %s, not a
/// %s` before the caller's own `die(_("could not lookup commit '%s'"), …)`. A name
/// that does not resolve at all yields `NULL` silently, leaving only the `die()`.
fn lookup_commit_reference_by_name<'r>(
    repo: &'r gix::Repository,
    spec: &str,
) -> Option<gix::Commit<'r>> {
    let object = repo
        .rev_parse_single(spec)
        .ok()
        .and_then(|id| repo.find_object(id).ok())?;
    let object = match object.kind {
        gix::object::Kind::Tag => object.clone().peel_tags_to_end().unwrap_or(object),
        _ => object,
    };
    match object.kind {
        gix::object::Kind::Commit => Some(object.into_commit()),
        kind => {
            eprintln!("error: object {} is a {}, not a commit", object.id, kind);
            None
        }
    }
}

/// git's folded `%s` subject: skip leading blank lines, then join the lines of
/// the first paragraph (each right-trimmed) with a single space, stopping at the
/// first blank line — `format_subject()` in pretty.c with a `" "` separator.
fn folded_subject(msg: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut started = false;
    for line in msg.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            if started {
                break;
            }
            continue;
        }
        started = true;
        out.push(line);
    }
    out.join(" ")
}

/// The reflog line a commit writes: `<action>: <first line of the message>`.
///
/// `update_head_with_reflog()` (sequencer.c:1259-1295) appends `msg` only as far
/// as its first newline — `nl = strchr(msg->buf, '\n')` — and
/// `ref_transaction_add_update()` (refs.c:1342) then normalizes the result with
/// `copy_reflog_msg()`. That is deliberately *not* [`folded_subject`], which is
/// `%s`: a subject written across two lines with no blank line between them is
/// one line in the summary and one line — the first — in the reflog.
///
/// `1` is the parent count, which only suppresses the `(initial)`/`(merge)`
/// wording [`gix::reference::log::message`] would otherwise derive: every caller
/// here already has git's complete `reflog_msg`.
fn reflog_line(action: &str, message: &str) -> String {
    gix::reference::log::message(action, message.as_bytes().as_bstr(), 1).to_string()
}

/// The first non-blank line of a commit message — git's raw subject start, used
/// to detect an existing `amend!` subject in `prepare_amend_commit()`.
fn subject_line(msg: &str) -> &str {
    msg.lines().find(|l| !l.trim_end().is_empty()).unwrap_or("")
}

/// git's `%b`: the message with its subject paragraph and the blank line(s)
/// terminating it removed, leaving the body verbatim.
fn message_body(msg: &str) -> String {
    let b = msg.as_bytes();
    let n = b.len();
    let line_end = |i: usize| {
        b[i..]
            .iter()
            .position(|&c| c == b'\n')
            .map(|p| i + p + 1)
            .unwrap_or(n)
    };
    let blank = |i: usize, e: usize| b[i..e].iter().all(|&c| matches!(c, b'\n' | b'\r' | b' ' | b'\t'));
    let mut i = 0usize;
    // leading blank lines, the subject paragraph, then its trailing blank lines.
    while i < n {
        let e = line_end(i);
        if blank(i, e) {
            i = e;
        } else {
            break;
        }
    }
    while i < n {
        let e = line_end(i);
        if blank(i, e) {
            break;
        }
        i = e;
    }
    while i < n {
        let e = line_end(i);
        if blank(i, e) {
            i = e;
        } else {
            break;
        }
    }
    msg[i..].to_string()
}

/// `-s`/`--signoff`: append a `Signed-off-by: <ident>` trailer, a faithful port
/// of `append_signoff()` (sequencer.c). The trailer is merged into an existing
/// trailer block, or set off by a blank line after a message body, and is
/// skipped when it is already the last trailer.
///
/// `ignore_footer` is the trailing run `commit` keeps below the trailer block
/// (`ignore_non_trailer()`); `format-patch` passes `0`, because the buffer it
/// hands over is the message alone.
///
/// `dedup` is git's `APPEND_SIGNOFF_DEDUP`: `commit` passes `flag == 0` and so
/// re-appends a trailer that appears earlier in the block, while `format-patch`
/// passes the flag and leaves the block alone.
pub(crate) fn append_signoff(msg: &mut String, ident: &str, ignore_footer: usize, dedup: bool) {
    let mut bytes = std::mem::take(msg).into_bytes();
    append_signoff_bytes(&mut bytes, ident.as_bytes(), ignore_footer, dedup);
    // Only ASCII separators and the UTF-8 `ident` were spliced in, at line
    // boundaries of an already valid string.
    *msg = String::from_utf8(bytes).expect("a UTF-8 sign-off into a UTF-8 message stays UTF-8");
}

/// [`append_signoff`] over a byte buffer, which is what `format-patch` hands it:
/// its message is in `get_log_output_encoding()`, not necessarily UTF-8, and
/// git's `strbuf` never cares.
pub(crate) fn append_signoff_bytes(msg: &mut Vec<u8>, ident: &[u8], ignore_footer: usize, dedup: bool) {
    // `ensure_configured()`: the trailer scan below reads the comment prefix,
    // `trailer.separators` and every configured `trailer.<token>.key`.
    let cfg = trailer_config();
    let mut sob = b"Signed-off-by: ".to_vec();
    sob.extend_from_slice(ident);
    sob.push(b'\n');
    // strbuf_complete_line: only when there is no trailing footer to preserve.
    if ignore_footer == 0 && !msg.is_empty() && msg.last() != Some(&b'\n') {
        msg.push(b'\n');
    }
    let cut = msg.len() - ignore_footer;
    let sob_bytes = sob.as_slice();
    // If the whole (footer-stripped) buffer equals the sob, treat it as present.
    let has_footer: u8 = if cut == sob_bytes.len() && &msg[..cut] == sob_bytes {
        3
    } else {
        has_conforming_footer(&msg[..cut], sob_bytes, cfg)
    };
    if has_footer == 0 {
        // Leave a blank line between a message body and the sob.
        // Distinct cases mirror git C source; the `cut == 1` arm also guards the
        // `cut - 2` index below from underflowing, so keep them separate.
        #[allow(clippy::if_same_then_else)]
        let append = if cut == 0 {
            Some("\n\n")
        } else if cut == 1 {
            Some("\n")
        } else if msg[cut - 2] != b'\n' {
            Some("\n")
        } else {
            None
        };
        if let Some(a) = append {
            let pos = msg.len() - ignore_footer;
            msg.splice(pos..pos, a.bytes());
        }
    }
    if has_footer != 3 && (!dedup || has_footer != 2) {
        let pos = msg.len() - ignore_footer;
        msg.splice(pos..pos, sob.iter().copied());
    }
}

/// Port of `has_conforming_footer()` (sequencer.c) for the default `flag == 0`
/// path: returns `0` when the tail has no trailer block, `3` when `sob` is the
/// last trailer, `2` when `sob` appears earlier, `1` otherwise. `sub` is the
/// message truncated to `len - ignore_footer`, which is how git NUL-terminates
/// it before handing it to `trailer_info_get()`.
///
/// The block itself comes from `interpret-trailers`' [`block_get`], the same
/// `trailer_info_get()` port git shares between the two commands — so the
/// comment prefix, the `trailer.separators` and every configured
/// `trailer.<token>.key` are honoured here exactly as they are there.
///
/// [`block_get`]: super::interpret_trailers::block_get
pub(crate) fn has_conforming_footer(sub: &[u8], sob: &[u8], cfg: &TrailerConfig) -> u8 {
    // `opts.no_divider = 1`: the caller already cut the buffer where it wants.
    let block = super::interpret_trailers::block_get(sub, true, cfg);
    if block.start == block.end {
        return 0;
    }
    let mut found_sob = false;
    let mut found_sob_last = false;
    let last_idx = block.lines.len().wrapping_sub(1);
    for (i, line) in block.lines.iter().enumerate() {
        if line.starts_with(sob) {
            found_sob = true;
            if i == last_idx {
                found_sob_last = true;
            }
        }
    }
    if found_sob_last {
        3
    } else if found_sob {
        2
    } else {
        1
    }
}

/// Port of `ignore_non_trailer()` (commit.c): the number of trailing bytes to
/// ignore — a run of comment/blank lines (and an old `Conflicts:` block) at the
/// very end, or everything past a `>8` scissors line.
///
/// git's copy in `commit.c` and the one `trailer.c` uses are the same routine
/// over the same `comment_line_str`, so this defers to the shared body rather
/// than keeping a second one that could only drift from it.
pub(crate) fn ignore_non_trailer(buf: &[u8]) -> usize {
    let cfg = trailer_config();
    super::interpret_trailers::ignored_log_message_bytes(
        buf,
        buf.len(),
        super::interpret_trailers::c_len(buf),
        cfg,
    )
}

/// The trailer configuration, read once per process.
///
/// This is `ensure_configured()`'s `static int configured`: the sign-off path
/// asks for it twice (once to find the tail to keep, once to scan the block),
/// and git reads the configuration for the first of those only. It cannot fail
/// either — a configuration git cannot parse has already aborted the command
/// long before a trailer is looked at.
pub(crate) fn trailer_config() -> &'static TrailerConfig {
    static CONFIGURED: std::sync::OnceLock<TrailerConfig> = std::sync::OnceLock::new();
    CONFIGURED
        .get_or_init(|| super::interpret_trailers::load_config().unwrap_or_default())
}

#[cfg(test)]
mod pathspec_file_tests {
    use super::read_pathspec_file;
    use crate::quote::unquote_c_style;

    fn unquoted(line: &str) -> Option<String> {
        unquote_c_style(line.as_bytes()).map(|v| String::from_utf8(v).expect("ascii fixtures"))
    }

    /// `parse_pathspec_file()` C-unquotes a line that opens with `"`, and the
    /// decoding stops at the closing quote because git passes a NULL `endp` and
    /// never looks at what follows. Verified against stock git 2.55.0, where a file
    /// holding `"a b"junk` stages `a b`.
    #[test]
    fn a_quoted_line_decodes_and_ignores_its_tail() {
        assert_eq!(unquoted(r#""a b""#).as_deref(), Some("a b"));
        assert_eq!(unquoted(r#""a b"junk"#).as_deref(), Some("a b"));
        assert_eq!(unquoted(r#""tab\there""#).as_deref(), Some("tab\there"));
        assert_eq!(unquoted(r#""q\"q""#).as_deref(), Some("q\"q"));
    }

    /// The octal escape is the strict three-digit form with a leading digit of `0`
    /// through `3`; every other shape is `-1`, which the caller turns into
    /// `line is badly quoted`. Stock git 2.55.0 accepts `"\101"` and refuses `"\1"`,
    /// `"\41"` and `"\501"` — the last because a first digit above `3` would
    /// overflow the byte. A port that accepted one or two digits, or any first digit
    /// up to `7`, silently invented pathspecs git rejects.
    #[test]
    fn the_octal_escape_is_exactly_three_digits_and_fits_a_byte() {
        assert_eq!(unquoted(r#""\101""#).as_deref(), Some("A"));
        assert_eq!(unquoted(r#""\1""#), None);
        assert_eq!(unquoted(r#""\41""#), None);
        assert_eq!(unquoted(r#""\501""#), None);
    }

    /// The other `goto error` paths: an unterminated line, an escape git has no arm
    /// for, and a trailing backslash that runs off the end of the string. git walks a
    /// NUL-terminated buffer, so running off the end lands on a byte no arm accepts.
    #[test]
    fn a_malformed_quoting_is_refused_rather_than_guessed() {
        assert_eq!(unquoted(r#""unterminated"#), None);
        assert_eq!(unquoted(r#""bad\q""#), None);
        assert_eq!(unquoted(r#""trailing\"#), None);
        // Not quoted at all: the caller only asks about lines opening with `"`.
        assert_eq!(unquoted("plain"), None);
    }

    /// `strbuf_getline` yields one line per separator plus a final unterminated tail,
    /// so a trailing newline closes the last line instead of opening an empty one and
    /// an empty file has no lines at all. An interior blank line *is* an entry, and
    /// `parse_pathspec()` dies on it — which is why `read_pathspec_file` carries that
    /// check rather than each of its five callers. Verified against stock git 2.55.0:
    /// `printf 'A\n'` stages `A`, `printf 'A\n\n'` dies, an empty file is a no-op.
    #[test]
    fn blank_lines_are_entries_but_a_trailing_separator_is_not() {
        let dir = std::env::temp_dir().join(format!("zvcs-pathspec-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch directory");
        let read = |body: &str| {
            let path = dir.join("list");
            std::fs::write(&path, body).expect("scratch file");
            read_pathspec_file(&path.to_string_lossy(), false)
        };

        assert_eq!(read("A\n").expect("one entry"), vec!["A".to_string()]);
        assert_eq!(read("A").expect("one entry"), vec!["A".to_string()]);
        assert_eq!(read("").expect("no entries"), Vec::<String>::new());
        assert_eq!(
            read("A\n\n").unwrap_err().to_string(),
            "empty string is not a valid pathspec. \
             please use . instead if you meant to match all paths"
        );
        // A badly quoted line fails inside the read loop, so it reports before the
        // empty-entry check ever sees the finished list.
        assert_eq!(
            read("\n\"bad\n").unwrap_err().to_string(),
            r#"line is badly quoted: "bad"#
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A missing file is `xfopen()`'s `die_errno()`, which is git's `fatal:` at 128
    /// rather than this port's own `zvcs: <cmd>:` line at 1 — and `strerror()` has no
    /// Rust `(os error <n>)` tail to carry.
    #[test]
    fn a_missing_file_reports_the_way_git_does() {
        let missing = std::env::temp_dir()
            .join(format!("zvcs-absent-{}", std::process::id()))
            .join("nope");
        let err = read_pathspec_file(&missing.to_string_lossy(), false).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("could not open '{}' for reading: No such file or directory", missing.display())
        );
        assert!(err.downcast_ref::<crate::fatal::Fatal>().is_some(), "carries git's exit 128");
    }
}
