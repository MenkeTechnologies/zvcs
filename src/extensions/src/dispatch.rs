//! Subcommand routing for the shadow `git` binary.
//!
//! Two namespaces share one dispatch table:
//!   * **superset** verbs (`z*`) — the novel coordination layer, [`superset`].
//!   * **git-compat** porcelain — stock git subcommands served via gitoxide,
//!     ported incrementally, [`porcelain`].

use crate::{porcelain, superset};
use anyhow::Result;
use std::process::ExitCode;

/// zvcs-native extension verbs — the superset that stock git does not have.
pub const SUPERSET_VERBS: &[&str] = &[
    "zsync", "zbump", "zdaemon", "zconfig", "zrepos", "zreindex", "zjobs", "zjob", "zcommit", "zpush",
    "zsubmit", "zevents", "ztail", "zcommands", "zintercept", "zaudit", "zscan", "zsigs", "zreview", "zremote",
    "znative",
    "zrollback", "zsched",
    "zpin", "zunpin", "zbroadcast", "zhandoff", "zon", "zsince", "zcontend", "zwaitfor", "zgraph", "zrewind",
    "zguard", "zpolicy",
    "zrepl", "zbanner", "zclaim", "zunclaim", "zwho", "zstatus", "zlog", "zundo", "zsnapshot", "zrestore",
    "zsnapshots", "zworktree", "zstash", "zunstash", "zstashes", "zup", "zforeach", "zhook",
    "ztrigger", "zwatch", "zshadow", "zdashed", "zverbs", "zselectors", "zcd", "zpwd", "zls", "zenv", "zunset", "zecho",
    "zdoctor", "zmkdir", "ztouch", "zrm", "zcp", "zmv", "zcat", "zln",
    "zheads", "zdirty", "zbranches", "ztags", "zremotes", "zsize", "zage", "zpull", "zattach",
    "zgrep", "zahead", "zbehind", "zunpushed", "zunpulled", "zauthors", "zhot", "zconflicts",
    "zfetch", "zgc", "zfsck", "zprune", "zreset", "zabort", "zcheckout", "ztagall", "zcommitall", "zpushall", "zclean",
    "zwait", "zqueue", "zbarrier",
    "zstale", "zlast", "zbig", "zfiles", "zcommits", "zpristine", "zdivergent", "zorphans", "zsessions", "zidle", "zdashboard", "ztop",
    "zppid", "zprocs", "zprecache",
];

/// Every git-compat porcelain verb this dispatch table serves, generated from
/// the porcelain module set alongside the match arms below (scripts/wire_dispatch.pl)
/// so the two can never drift. Consumed by [`is_verb`].
pub const PORCELAIN_VERBS: &[&str] = &[
    // ---- BEGIN generated porcelain verbs (scripts/wire_dispatch.pl) ----
    "add",
    "am",
    "annotate",
    "apply",
    "archimport",
    "archive",
    "backfill",
    "bisect",
    "blame",
    "branch",
    "bugreport",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "check-ref-format",
    "checkout",
    "checkout--worker",
    "checkout-index",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "column",
    "commit",
    "commit-graph",
    "commit-tree",
    "config",
    "count-objects",
    "credential",
    "credential-cache",
    "credential-cache--daemon",
    "credential-netrc",
    "credential-osxkeychain",
    "credential-store",
    "cvsexportcommit",
    "cvsimport",
    "cvsserver",
    "daemon",
    "describe",
    "diagnose",
    "diff",
    "diff-files",
    "diff-index",
    "diff-pairs",
    "diff-tree",
    "difftool",
    "difftool--helper",
    "fast-export",
    "fast-import",
    "fetch",
    "fetch-pack",
    "filter-branch",
    "fmt-merge-msg",
    "for-each-ref",
    "for-each-repo",
    "format-patch",
    "format-rev",
    "fsck",
    "fsck-objects",
    "fsmonitor--daemon",
    "gc",
    "get-tar-commit-id",
    "grep",
    "hash-object",
    "help",
    "history",
    "hook",
    "http-backend",
    "http-fetch",
    "http-push",
    "imap-send",
    "index-pack",
    "init",
    "init-db",
    "instaweb",
    "interpret-trailers",
    "jump",
    "last-modified",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "mailinfo",
    "mailsplit",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-index",
    "merge-octopus",
    "merge-one-file",
    "merge-ours",
    "merge-recursive",
    "merge-recursive-ours",
    "merge-recursive-theirs",
    "merge-resolve",
    "merge-subtree",
    "merge-tree",
    "mergetool",
    "mktag",
    "mktree",
    "multi-pack-index",
    "mv",
    "name-rev",
    "notes",
    "p4",
    "pack-objects",
    "pack-redundant",
    "pack-refs",
    "patch-id",
    "pickaxe",
    "prune",
    "prune-packed",
    "pull",
    "push",
    "quiltimport",
    "range-diff",
    "read-tree",
    "rebase",
    "receive-pack",
    "reflog",
    "refs",
    "remote",
    "remote-ext",
    "remote-fd",
    "remote-ftp",
    "remote-ftps",
    "remote-http",
    "remote-https",
    "repack",
    "replace",
    "replay",
    "repo",
    "request-pull",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "send-email",
    "send-pack",
    "sh-i18n--envsubst",
    "shell",
    "shortlog",
    "show",
    "show-branch",
    "show-index",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "stripspace",
    "submodule",
    "submodule--helper",
    "subtree",
    "switch",
    "symbolic-ref",
    "tag",
    "unpack-file",
    "unpack-objects",
    "update-index",
    "update-ref",
    "update-server-info",
    "upload-archive",
    "upload-archive--writer",
    "upload-pack",
    "url-parse",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "version",
    "web--browse",
    "whatchanged",
    "worktree",
    "write-tree",
    // ---- END generated porcelain verbs ----
];

/// git's `NEED_WORK_TREE` commands, verbatim from the command table in `git.c`
/// (v2.55.0, lines 530-663): the ones `run_builtin()` puts through
/// `setup_work_tree()` before the builtin is entered, so they refuse in a bare
/// repository no matter what they were asked to do.
///
/// The flag is the whole rule for these; a command not listed here may still need
/// a work tree for *some* of its options and asks for it itself — `ls-files` for
/// its five worktree selectors (`builtin/ls-files.c:707`), `reset` for every mode
/// but `--soft` (`builtin/reset.c:471`), `update-index`, `rm`, `diff`,
/// `diff-index`, `read-tree -u`, `sparse-checkout`, `check-attr`, `grep` and
/// `describe --dirty` likewise.
const NEED_WORK_TREE: &[&str] = &[
    "add",
    "am",
    "check-ignore",
    "checkout",
    "checkout--worker",
    "checkout-index",
    "cherry-pick",
    "clean",
    "commit",
    "diff-files",
    "merge",
    "merge-recursive",
    "merge-recursive-ours",
    "merge-recursive-theirs",
    "merge-subtree",
    "mv",
    "pull",
    "rebase",
    "restore",
    "revert",
    "stage",
    "stash",
    "status",
    "switch",
];

/// git.c:499-500, `run_builtin()`'s `setup_work_tree()` for a `NEED_WORK_TREE`
/// builtin. Also used by callers that run such a builtin in-process as a
/// `run_command()` child (`bisect` spawning `checkout`), since the child passes
/// the same gate.
///
/// Only a repository that was found but has no work tree refuses here: when
/// there is none at all, git's `RUN_SETUP` has already died with "not a git
/// repository", which each command still reports for itself.
pub(crate) fn setup_work_tree() -> anyhow::Result<()> {
    // `if (repo->worktree_config_is_bogus) die(…)` is the first line of
    // `setup_work_tree()` (setup.c:500-501).
    if crate::config::worktree_config_is_bogus() {
        return Err(crate::fatal::need_work_tree());
    }
    if let Ok(repo) = crate::setup::discover() {
        // A relative `core.worktree` is installed by walking to it —
        // `if (chdir(git_work_tree_cfg)) die_errno(_("cannot chdir to '%s'"), …)`
        // (setup.c:936-937) — inside `setup_git_directory()`, which runs
        // *before* `run_builtin()` reaches `setup_work_tree()`. So a value
        // naming a directory that is not there is reported by its own message
        // and never gets as far as the work-tree gate below; without this
        // `git status` in such a repository answered
        // `this operation must be run in a work tree` where stock answers
        // `cannot chdir to 'nosuch': No such file or directory`.
        if let Some(message) = crate::setup::core_worktree_chdir_error(&repo) {
            return Err(crate::fatal::die(message));
        }
        // `setup_work_tree()` dies the same way for a work tree that is not
        // configured and for one it cannot `chdir()` into (setup.c:503-505).
        if !repo.workdir().is_some_and(|wt| wt.is_dir()) {
            return Err(crate::fatal::need_work_tree());
        }
    }
    crate::setup::note_setup_work_tree();
    Ok(())
}

/// The verbs [`run`] does not put through setup's `core.bare` + `core.worktree`
/// check ([`crate::config::check_bare_and_worktree`]).
///
/// Their `commands[]` entries carry neither `RUN_SETUP` nor `RUN_SETUP_GENTLY`
/// (git.c:545-679), and their builtins never call `setup_git_directory*()` on the
/// way to an answer. Three more call `setup_git_directory_gently()` themselves in
/// one mode only and so make the check at that point: `check-ref-format --branch`
/// (builtin/check-ref-format.c:47), `stripspace -s`/`-c`
/// (builtin/stripspace.c:57) and `help <topic>` (builtin/help.c:743).
///
/// Measured against git 2.55.0 in a repository with `core.bare = true` and
/// `core.worktree = ..`: each of these, run bare, prints no warning, while every
/// other builtin prints it before its own output.
pub(crate) const SETUP_FREE_VERBS: &[&str] = &[
    "check-ref-format",
    "clone",
    "credential-cache",
    "credential-cache--daemon",
    "credential-store",
    "get-tar-commit-id",
    "help",
    "init",
    "init-db",
    "mailsplit",
    "remote-ext",
    "remote-fd",
    "stripspace",
    "url-parse",
    "verify-pack",
    "version",
];

/// The verbs that put this repository through `prepare_repo_settings()` before
/// they do anything else (`crate::repo_settings`).
///
/// git has no flag for this the way it has `NEED_WORK_TREE`: the settings block
/// is built lazily, the first time some code path asks for one of its members, so
/// which commands reach it is a property of the call graph rather than of the
/// command table. The three doors that matter are `repo_read_index()` /
/// `do_write_index()` (`read-cache.c:2191`, `:2323`, `:2830`),
/// `repo_settings_get_warn_ambiguous_refs()` (`repo-settings.c:182`, reached by
/// every revision-name lookup) and pack access (`packfile.c:736`, `:1797`) — which
/// between them cover almost everything that reads a repository.
///
/// Rather than guess at that call graph, this list was measured: every entry was
/// run under git 2.55.0 with `-c core.packedGitLimit=bogus` and answered
/// `fatal: bad numeric config value …` — several of them in more than one form
/// (`stash list` and `stash show`, `reset --soft` and `reset --hard`,
/// `sparse-checkout list` and `sparse-checkout disable`, `rev-parse --git-dir` and
/// `rev-parse --show-toplevel`, …), so the verb as a whole behaves this way and
/// not just one of its modes.
///
/// Deliberately absent, because git reaches the settings block for *some* of their
/// modes only and a per-verb gate would validate too early for the rest:
/// `for-each-ref` (`--format=%(refname)` never peels an object and never dies),
/// `commit-graph` and `multi-pack-index` (`write` dies, `verify` does not),
/// `notes` (`add` dies, `list` does not) and `bisect` (`start` dies, `log` does
/// not). Also absent: the verbs that reach it only through the object database —
/// `branch`, `tag`, `update-ref`, `count-objects`, `hash-object`, `cherry` and the
/// like die for `branch -v` or `hash-object -w` and run for plain `branch` or
/// `hash-object`. Those are refused lazily, on the first object access, by the
/// object store's first-use hook (`crate::setup`'s `object_store_first_use`),
/// the way git's `odb_source_packed_prepare()` → `prepare_multi_pack_index_one()`
/// → `prepare_repo_settings()` (odb/source-packed.c:842, midx.c:745, v2.56.0)
/// does.
const REPO_SETTINGS_VERBS: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "backfill",
    "blame",
    "cat-file",
    "check-attr",
    "check-ignore",
    "checkout",
    "checkout-index",
    "cherry-pick",
    "clean",
    "commit",
    "commit-tree",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "fast-export",
    "fetch",
    "format-patch",
    "fsck",
    "fsck-objects",
    "grep",
    "last-modified",
    "log",
    "ls-files",
    "merge",
    "merge-base",
    // `repo_config(repo, git_default_config, NULL)` then `prepare_repo_settings()`
    // (builtin/merge-ours.c:27-28) — config first; see
    // [`CONFIG_BEFORE_SETTINGS_VERBS`].
    "merge-ours",
    // The script verbs below are here because of their first git call rather
    // than their own code: sourcing `git-sh-setup` without `NONGIT_OK` runs
    // `git_dir_init`, whose `GIT_DIR=$(git rev-parse --git-dir) || exit`
    // (git-sh-setup.sh:327) reaches both gates, so the script ends at
    // rev-parse's 128. Measured under git 2.55.0 with
    // `-c core.packedGitLimit=bogus` and `-c core.createObject=bogus`: all three
    // exit 128. `mergetool` sets `NONGIT_OK` and calls `git_dir_init` itself,
    // after its option loop, so it runs the same gates from its own driver.
    "merge-octopus",
    "merge-one-file",
    "merge-resolve",
    "merge-tree",
    "mktree",
    "mv",
    "name-rev",
    "pickaxe",
    "prune",
    "prune-packed",
    "pull",
    "range-diff",
    "read-tree",
    "rebase",
    "reflog",
    "repack",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "submodule",
    "switch",
    "unpack-file",
    "update-index",
    "update-server-info",
    "verify-commit",
    "verify-tag",
    "whatchanged",
    "worktree",
    "write-tree",
];

/// The verbs that run git's `git_default_config()` callback (`crate::default_config`)
/// but never reach the settings block, on top of every entry in
/// [`REPO_SETTINGS_VERBS`], which reaches both.
///
/// git's real rule is "any command that parses the configuration at all", which is
/// nearly everything; it is spelled as an inclusion list here for the same reason
/// as above — every entry was measured under git 2.55.0 with
/// `-c core.createObject=bogus` and with
/// `-c sparse.expectFilesOutsideOfPatterns=bogus`, and both refused it. Commands
/// left out because they were measured *not* to refuse: `remote`, `ls-remote`,
/// `cherry`, `bundle`, `column`, `stripspace` (without `--strip-comments`),
/// `check-ref-format`, `config`, `version`, `sh-i18n--envsubst`. Commands left out
/// because their behavior varies by mode — `bisect` refuses `reset` but not
/// `start`, `stripspace` refuses `-s` but not a bare run — are absent rather than
/// guessed at, so this gate under-matches git rather than refusing something git
/// would run.
/// The entries of [`REPO_SETTINGS_VERBS`] that reach the settings block and
/// **not** `git_default_config()`.
///
/// The two gates are usually reached together, which is why one list drives
/// both — but not always. `prune`, `prune-packed` and `mktree` are `RUN_SETUP`
/// entries whose builtins contain no `git_config()` call at all: the setup they
/// get reads the repository format and the index (which is where the settings
/// block comes from), and nothing ever runs the default callback. Measured
/// against git 2.55.0 in a repository with one commit:
///
/// ```text
/// $ git -c core.abbrev=bogus prune-packed          rc=0
/// $ git -c core.createObject=bogus prune-packed    rc=0
/// $ git -c core.checkstat=bogus prune-packed       rc=0
/// $ git -c index.version=bogus prune-packed        fatal: bad numeric config value 'bogus' …
/// ```
///
/// The same three answers hold for `prune` and `mktree`. Before this list, a
/// valueless `[core]` / `abbrev` in a system config file made `git prune-packed`
/// die at 128 where git prunes and exits 0 — the port refusing work git performs.
const SETTINGS_ONLY_VERBS: &[&str] = &["mktree", "prune", "prune-packed"];

/// The entries of [`REPO_SETTINGS_VERBS`] whose builtin runs `git_config()` *before*
/// `prepare_repo_settings()`, so a value the config callback refuses is reported
/// ahead of one only the settings block reads. Measured against git 2.55.0:
///
/// ```text
/// $ git -c index.version=bogus -c core.createObject=bogus merge-ours
/// fatal: invalid mode for object creation: bogus
/// $ git -c core.packedGitLimit=bogus -c core.abbrev=bogus pull . side
/// fatal: bad numeric config value 'bogus' for 'core.abbrev': invalid unit
/// ```
///
/// `cmd_pull()` runs `repo_config(the_repository, git_pull_config, NULL)`
/// (builtin/pull.c:1018) before anything that prepares the settings.
const CONFIG_BEFORE_SETTINGS_VERBS: &[&str] = &["merge-ours", "pull"];

/// The entries of [`REPO_SETTINGS_VERBS`] that run `git_config()` up front but prepare the
/// settings block only with the first object they read, so a branch operand that resolves to
/// nothing ends in `merge-tree: <name> - not something we can merge` ahead of a `core.*`
/// value only the settings block refuses. Measured against git 2.55.0:
///
/// ```text
/// $ git -c core.deltaBaseCacheLimit=no merge-tree nosuch main
/// merge-tree: nosuch - not something we can merge
/// $ git -c core.deltaBaseCacheLimit=no merge-tree main nosuch
/// fatal: bad numeric config value 'no' for 'core.deltabasecachelimit': invalid unit
/// ```
///
/// The refusal is left to the object store's first-use hook (`crate::setup`).
///
/// `verify-tag` is the same: `repo_config(git_default_config)` first, and the settings block only
/// when `gpg_verify_tag()` reads the tag, so an operand that names no ref ends in
/// `error: tag '<name>' not found.` with a bad `core.packedGitLimit` unread.
const SETTINGS_ON_FIRST_OBJECT_VERBS: &[&str] = &["merge-tree", "verify-tag"];

/// Whether `sub` reads its configuration even when no repository was found.
///
/// A `RUN_SETUP` builtin never gets that far — `setup_git_directory()` dies with
/// "not a git repository" first (git.c:478-481). The builtins below are the
/// `RUN_SETUP_GENTLY` or setup-free entries of git.c's `commands[]` table whose
/// `cmd_*` calls `repo_config(the_repository, <callback>, …)` whatever setup
/// found, and `repo_config()` with `the_repository` walks the system and global
/// files and the command line even with no git directory (config.c:2334-2342,
/// 1570-1602):
///
/// | verb | read | callback |
/// |---|---|---|
/// | `apply` | `init_apply_state()` → `git_apply_config()` (apply.c:50-55, :129) | `git_xmerge_config` → default |
/// | `archive` | `write_archive()` (archive.c:764) | `git_default_config` |
/// | `clone` | builtin/clone.c:1012, before `parse_options()` | `git_clone_config` → default |
/// | `credential` | builtin/credential.c:20, first statement | `git_default_config` |
/// | `diff` | builtin/diff.c:489, after the gentle setup | `git_diff_ui_config` |
/// | `grep` | builtin/grep.c:1182, before `parse_options()` | `grep_cmd_config` |
/// | `hash-object` | builtin/hash-object.c:115 | `git_default_config` |
/// | `hook` | `run` only, builtin/hook.c:171 | `git_default_config` |
/// | `index-pack` | builtin/index-pack.c:1918 | `git_index_pack_config` → default |
/// | `interpret-trailers` | builtin/interpret-trailers.c:169 | `git_default_config` |
/// | `shortlog` | builtin/shortlog.c:424 | `git_default_config` |
/// | `var` | `<variable>` only, builtin/var.c:234 | `git_default_config` |
/// | `verify-pack` | builtin/verify-pack.c:85 | `git_default_config` |
///
/// Three modes are carved out because the C never reaches the read in them:
/// `hash-object -w` runs the dying `setup_git_directory()` first
/// (builtin/hash-object.c:102-103); `archive --remote` hands off to
/// `run_remote_archiver()` and never calls `write_archive()`
/// (builtin/archive.c:105-106); and `var -l` / a wrong argument count take the
/// `show_config` path or `usage()` (builtin/var.c:226-232).
///
/// Left out: `difftool` and `merge-file` pass their `repo` argument, which
/// `run_builtin()` sets to `NULL` outside a repository (git.c:506), and
/// `repo_config(NULL, …)` is `read_very_early_config()` — no command line
/// (config.c:2336-2338, 1705-1716). `mailinfo` and `patch-id` read their own
/// callbacks in the verb. `init`/`init-db` read in two passes around creating
/// the directory (setup.c:2859, :2565), which a gate ahead of the verb cannot
/// reproduce. Measured against git 2.55.0 outside any repository with
/// `-c core.abbrev=bogus`: every entry answers `fatal: bad numeric config value
/// 'bogus' for 'core.abbrev': invalid unit` at 128.
fn runs_config_without_repository(sub: &str, args: &[String]) -> bool {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    match sub {
        "apply" | "clone" | "credential" | "diff" | "grep" | "index-pack"
        | "interpret-trailers" | "shortlog" | "verify-pack" => true,
        "archive" => !args.iter().any(|a| a == "--remote" || a.starts_with("--remote=")),
        "hash-object" => !has("-w"),
        "hook" => args.first().map(String::as_str) == Some("run"),
        "var" => args.len() == 1 && args[0] != "-l",
        // `run_builtin()` skips `RUN_SETUP` for a lone `-h` or `--help-all` (git.c:478), and
        // `cmd_stash()` reads `git_stash_config` before it parses anything
        // (builtin/stash.c:2484).
        "stash" => args.len() == 1 && (args[0] == "-h" || args[0] == "--help-all"),
        _ => false,
    }
}

const DEFAULT_CONFIG_EXTRA_VERBS: &[&str] = &[
    "branch",
    "check-mailmap",
    "clone",
    "commit-graph",
    "count-objects",
    "credential",
    "difftool",
    // `repo_config(repo, fmt_merge_msg_config, …)` ahead of `parse_options()`
    // (builtin/fmt-merge-msg.c:56); see `crate::cmd_config::validate_fmt_merge_msg`.
    "fmt-merge-msg",
    "for-each-ref",
    // `cmd_gc()` reads `gc_config()` (builtin/gc.c:899) ahead of `parse_options()` but reaches
    // `prepare_repo_settings()` only with the first object-database access, after every usage
    // error; `porcelain::gc` loads the settings block itself at that point.
    "gc",
    "hash-object",
    "hook",
    "index-pack",
    "init",
    // `init-db` is `init` under its historical name and runs the same
    // `cmd_init_db()`, so it reads the same configuration. Measured against git
    // 2.55.0 in an existing repository: `git -c core.abbrev=bogus init-db`,
    // `-c core.createObject=bogus` and `-c core.checkstat=bogus` each refuse it
    // at 128, and a valueless `[core]` / `abbrev` in a config *file* gives
    // `error: missing value for 'core.abbrev'` followed by
    // `fatal: bad config variable 'core.abbrev' in file '<f>' at line 2`.
    // Without this the port re-initialised the repository — a mutation git
    // refuses to make.
    "init-db",
    "interpret-trailers",
    // `repo_config(the_repository, git_default_config, NULL)` ahead of
    // `parse_options()` (builtin/ls-tree.c:381); the settings block is read
    // lazily, after the tree-ish is named, by `porcelain::ls_tree` itself.
    "ls-tree",
    // `repo_config(the_repository, git_diff_basic_config, NULL)` ahead of the option parse, so a
    // bad `advice.*` / `core.*` default-config value ends it before the `-z` usage error.
    "diff-pairs",
    "mailinfo",
    // `cmd_merge_recursive`'s `init_merge_options()`; see
    // `crate::cmd_config::validate_merge_recursive`.
    "merge-recursive",
    "merge-recursive-ours",
    "merge-recursive-theirs",
    "merge-subtree",
    "multi-pack-index",
    "notes",
    // `pack_refs_core()` runs `repo_config(repo, git_default_config, NULL)`
    // (pack-refs.c:37) and never prepares the settings block: measured against
    // git 2.55.0, `-c core.abbrev=bogus pack-refs` dies while
    // `-c index.version=bogus`, `-c core.packedGitLimit=bogus` and
    // `-c feature.experimental=bogus pack-refs` exit 0.
    "pack-refs",
    "patch-id",
    "push",
    "replace",
    "rerere",
    // Measured under git 2.55.0: `show-branch` refuses `core.createObject=bogus`,
    // `sparse.expectFilesOutsideOfPatterns=bogus`, `core.ignorecase=bogus` and
    // `push.default=bogus`, and it is one of the verbs that also refuses
    // `color.ui=bogus` — see `config_callback`.
    "show-branch",
    "symbolic-ref",
    "tag",
    "update-ref",
    // `repo_config(the_repository, git_default_config, NULL)` ahead of `show_usage_if_asked()`
    // and the argument loop (builtin/unpack-objects.c:624-628), so even `-h` meets it.
    "unpack-objects",
    "var",
    "verify-pack",
];

/// The config *callback* a verb installs, which decides how much of git's config
/// it validates.
///
/// `git_default_config()` is only the innermost link of a chain: a command that
/// produces a diff installs `git_diff_ui_config`, whose last act is to call
/// `git_default_config`, and `status`/`commit`/`log`/`format-patch` add one more
/// layer each on top of that (`crate::diff_config`, `crate::status_config`,
/// `crate::log_config` document the composition and cite the C). Since
/// `configset_iter()` runs the *whole* chain over each value in turn, a verb gets
/// exactly one callback here rather than several stacked gates — otherwise two bad
/// keys in one config would report in chain order instead of config order.
///
/// Every membership below was measured against git 2.55.0 by giving the verb a
/// value only that layer refuses:
///
/// | probe | refused by |
/// |---|---|
/// | `-c diff.context=-1` | the UI layer and up |
/// | `-c diff.renameLimit=bogus` | the basic layer and up |
/// | `-c color.ui=bogus` | `git_color_config`, which the UI layer includes and the basic layer does not |
///
/// A verb absent from all four lists gets [`crate::default_config`] alone, which
/// under-matches git rather than refusing something git would run.
#[derive(Copy, Clone, PartialEq, Eq)]
enum ConfigCallback {
    /// `git_default_config` (config.c's chain terminus).
    Default,
    /// `git_ident_config` alone (builtin/reflog.c:421).
    Ident,
    /// `reflog_expire_config` (reflog.c:35) — the two `gc.reflogExpire*` keys, then the default.
    ReflogExpire,
    /// `git_color_default_config`: `git_color_config` then the default.
    Color,
    /// `git_diff_basic_config`: the plumbing diff callback, no colour.
    DiffBasic,
    /// `git_diff_ui_config`: the porcelain diff callback.
    DiffUi,
    /// `git_stash_config` (builtin/stash.c:978-998), which `cmd_stash()` installs
    /// ahead of every subcommand (builtin/stash.c:2484): the four `stash.*` booleans,
    /// then `git_diff_basic_config`.
    Stash,
    /// `git stash show`: `git_stash_config` in `cmd_stash()`, then `show_stash()`'s own
    /// `repo_config(the_repository, git_diff_ui_config, NULL)` (builtin/stash.c:1053).
    StashShow,
    /// `git_log_config` (builtin/log.c:462).
    Log,
    /// The same `git_log_config`, reached through the `git log` child
    /// `list_stash()` spawns — so the refusal is the child's, and since 2.56
    /// `cmd_stash` hands the child's status through (builtin/stash.c:2498-2510):
    /// exit 128.
    StashList,
    /// `git_format_config` (builtin/log.c:978).
    Format,
    /// `git_status_config` (builtin/commit.c:1451).
    Status,
    /// `git_commit_config` (builtin/commit.c:1669).
    Commit,
    /// `git_checkout_config` (builtin/checkout.c:1277), installed by
    /// `checkout_main()` for `checkout`, `switch` and `restore`.
    Checkout,
    /// `git_reset_config` (builtin/reset.c): the default chain with `submodule.recurse` read as
    /// a boolean first.
    Reset,
    /// `grep_cmd_config` (builtin/grep.c:297).
    Grep,
    /// `git_blame_config` (builtin/blame.c:714).
    Blame,
    /// `git_fetch_config` (builtin/fetch.c:115).
    Fetch,
    /// `repack_config` (builtin/repack.c:55).
    Repack,
    /// `gc_config` (builtin/gc.c:176) — targeted lookups, then the default walk.
    Gc,
    /// `merge_recursive_config` (merge-recursive.c:3847) — targeted lookups,
    /// then `git_xmerge_config`.
    MergeRecursive,
    /// `git_merge_config` (builtin/merge.c:661) — its own keys, then
    /// `fmt_merge_msg_config`, then `git_diff_ui_config`.
    Merge,
    /// `git_branch_config` (builtin/branch.c:84) — its own keys, then
    /// `git_color_config`, then the default.
    Branch,
    /// `git_tag_config` (builtin/tag.c:210) — `tag.gpgsign`, `tag.sort`,
    /// `tag.forcesignannotated`, `column.*`, then `git_color_config` and the
    /// default.
    Tag,
    /// `git_pull_config` (builtin/pull.c:226) — `rebase.autostash`,
    /// `pull.autostash`, `submodule.recurse`, then the default.
    Pull,
    /// `git_push_config` (builtin/push.c:477) — the `push.*` keys,
    /// `submodule.recurse`, `color.push[.<slot>]`, then the default.
    Push,
    /// `fmt_merge_msg_config` (fmt-merge-msg.c:26) — its own `merge.*` keys,
    /// then the default.
    FmtMergeMsg,
    /// A callback the verb walks itself, in parse order, with
    /// `git_default_config()` as its tail — so the gate must not run the default
    /// walk first and report a `core.*` value ahead of one of the verb's own keys
    /// that precedes it. The verb also needs the walk outside a repository, where
    /// this gate does not run: `patch-id` (`git_patch_id_config`,
    /// builtin/patch-id.c:204) and `mailinfo` (`git_mailinfo_config`,
    /// mailinfo.c:1252).
    Verb,
}

/// Which callback `sub` installs.
///
/// The first token of a `reflog` command line that is not the verb itself: the subcommand, or
/// whatever `cmd_reflog()` treats as the implied `show`'s first argument.
fn reflog_subcommand(args: &[String]) -> Option<&str> {
    args.iter().map(String::as_str).find(|a| *a != "reflog")
}

fn config_callback(sub: &str, args: &[String]) -> ConfigCallback {
    match sub {
        // `cmd_reflog()` hands `show` — named, or implied by a first token that is
        // no subcommand — to `cmd_log_reflog()` (builtin/reflog.c:154, :491),
        // which runs `repo_config(the_repository, git_log_config, &cfg)`
        // (builtin/log.c:792). `expire` runs `reflog_expire_config`
        // (builtin/reflog.c:216), whose chain ends at `git_default_config`; `write`
        // runs `git_ident_config` alone (builtin/reflog.c:421); `list`, `exists`,
        // `delete` and `drop` read no callback at all. Measured on 2.54.0 with
        // `-c core.ignorecase=bogus`, `-c core.abbrev=bogus` and
        // `-c color.advice.reset=bogus`: those four exit 0, while `expire`, `show`
        // and bare `reflog` die.
        "reflog" => match reflog_subcommand(args) {
            Some("list" | "exists" | "delete" | "drop") => ConfigCallback::Verb,
            Some("write") => ConfigCallback::Ident,
            Some("expire") => ConfigCallback::ReflogExpire,
            _ => ConfigCallback::Log,
        },
        "status" => ConfigCallback::Status,
        "commit" => ConfigCallback::Commit,
        "checkout" | "switch" | "restore" => ConfigCallback::Checkout,
        "reset" | "read-tree" => ConfigCallback::Reset,
        "log" | "show" | "whatchanged" => ConfigCallback::Log,
        "format-patch" => ConfigCallback::Format,
        "diff" | "range-diff" => ConfigCallback::DiffUi,
        // `cmd_stash()` reads `git_stash_config` for every subcommand
        // (builtin/stash.c:2484), which ends in `git_diff_basic_config`
        // (builtin/stash.c:997). `list_stash()` and `show_stash()` read more after it:
        // the first runs a `git log` child (builtin/stash.c:969-975), the second
        // `git_diff_ui_config` (builtin/stash.c:1053). Measured on
        // 2.56.0 with `-c <key>=bogus`: `stash list` dies for `color.ui`,
        // `color.diff`, `diff.context`, `log.date` and `format.pretty` at the
        // child's 128, which `cmd_stash` passes through (builtin/stash.c:2498-2510);
        // `stash show` dies for the diff-UI keys only, at 128, and leaves
        // `log.date` / `format.pretty` alone.
        "stash" => {
            let first = args.iter().map(String::as_str).find(|a| *a != "stash");
            match first {
                Some("list") => ConfigCallback::StashList,
                Some("show") => ConfigCallback::StashShow,
                _ => ConfigCallback::Stash,
            }
        }
        "diff-files" | "diff-index" | "diff-pairs" | "diff-tree" | "merge-tree" | "cherry-pick" | "revert" => {
            ConfigCallback::DiffBasic
        }
        "grep" => ConfigCallback::Grep,
        "blame" | "annotate" | "pickaxe" => ConfigCallback::Blame,| "annotate" => ConfigCallback::Blame,
        "fetch" => ConfigCallback::Fetch,
        "repack" => ConfigCallback::Repack,
        "gc" => ConfigCallback::Gc,
        "merge-recursive" | "merge-recursive-ours" | "merge-recursive-theirs" | "merge-subtree" => {
            ConfigCallback::MergeRecursive
        }
        "merge" => ConfigCallback::Merge,
        "branch" => ConfigCallback::Branch,
        "fmt-merge-msg" => ConfigCallback::FmtMergeMsg,
        "tag" => ConfigCallback::Tag,
        "pull" => ConfigCallback::Pull,
        "push" => ConfigCallback::Push,
        "add" | "stage" | "clean" | "show-branch" => ConfigCallback::Color,
        "patch-id" | "mailinfo" => ConfigCallback::Verb,
        _ => ConfigCallback::Default,
    }
}

/// Whether a `reflog` invocation reaches the settings block. Measured on 2.54.0
/// with `-c core.packedGitLimit=bogus`: `show`, `expire` with `--all` or a ref,
/// `delete` of an `@{}` spec and `drop` of a ref die; `list`, `exists`, `write`,
/// bare `expire`, `drop --all` and a `delete` of a name with no `@{` do not.
fn reflog_reads_settings(args: &[String]) -> bool {
    let rest: Vec<&str> = args.iter().map(String::as_str).skip_while(|a| *a == "reflog").skip(1).collect();
    let positional = rest.iter().any(|a| !a.starts_with('-'));
    match reflog_subcommand(args) {
        Some("list" | "exists" | "write") => false,
        Some("expire") => positional || rest.contains(&"--all"),
        Some("delete") => rest.iter().any(|a| a.contains("@{")),
        Some("drop") => positional,
        _ => true,
    }
}

/// The verbs whose `-h` is answered *before* their config callback runs, so a
/// value git would otherwise refuse never gets looked at.
///
/// git.c:474-477 demotes a lone `-h` to a gentle setup, but that only decides
/// whether a *repository* is required — each builtin still chooses for itself
/// whether `show_usage_with_options_if_asked()` comes before or after its
/// `repo_config()` call, and most put the config first. Measured under git 2.55.0
/// with `-c core.createObject=bogus <verb> -h` and `-c core.ignorecase=bogus
/// <verb> -h`: the verbs below answer with their usage block (exit 0 since 2.56,
/// 129 before), and every other
/// verb this dispatcher gates answers 128 with the config diagnostic.
///
/// `diff-files`, `diff-index` and `diff-tree` are in here for the same reason
/// they are on the plumbing layer of `config_callback`: their `cmd_*` calls
/// `show_usage_with_options_if_asked()` first.
const HELP_BEFORE_CONFIG_VERBS: &[&str] = &[
    "am",
    "backfill",
    "branch",
    "checkout-index",
    "commit",
    "diff-files",
    "diff-index",
    "diff-pairs",
    "diff-tree",
    "fsck",
    "fsck-objects",
    "gc",
    "hash-object",
    "hook",
    "index-pack",
    "init",
    "last-modified",
    "ls-files",
    "merge",
    // `show_usage_if_asked()` is `cmd_merge_ours`'s first statement.
    "merge-ours",
    // `git-sh-setup` answers a first-position `-h` before `git_dir_init` runs
    // the `rev-parse` that reads the configuration.
    "merge-octopus",
    "merge-one-file",
    "merge-resolve",
    "mktree",
    "prune",
    "prune-packed",
    "rebase",
    "reflog",
    "rerere",
    "rev-list",
    "rev-parse",
    "sparse-checkout",
    // `git submodule -h` is a shell script, whose `-h` never meets the C ordering
    // at all; it is listed so the gate does not make it worse by refusing a value
    // stock accepts here.
    "submodule",
    "status",
    "unpack-file",
    "update-index",
    "var",
];

/// The four verbs whose `-h` is answered *after* `prepare_repo_settings()`, which
/// is the reverse of the rule for every other verb.
///
/// Measured with `-c core.packedGitLimit=bogus <verb> -h`: `diff`, `show`, `pull`
/// and `fetch` answer 128, and everything else answers 129 — including the verbs
/// that *do* let their config callback beat `-h`, so the two gates genuinely
/// disagree and cannot share one flag.
const SETTINGS_BEFORE_HELP_VERBS: &[&str] =
    &["checkout", "diff", "fetch", "pull", "restore", "show", "switch"];

/// The verbs that run a *second* config pass over `grep_config` alone, because
/// `repo_init_revisions()` installs it for `--grep`/`-S` after the command's own
/// callback has already run. See `crate::cmd_config` for the measurement that
/// fixes the order.
///
/// `git grep` is absent because it reaches the same keys through its own
/// callback, in one chain; `rev-list`, `shortlog`, `diff-tree`, `diff` and
/// `status` are absent because they were measured not to reach them at all. `range-diff`
/// is absent because only the `git log` child it spawns reaches them, after its own
/// operand checks (`porcelain::range_diff`). `reflog` joins them when it shows (bare, or
/// `reflog show`), which the caller decides.
const GREP_REVISION_VERBS: &[&str] =
    &["log", "show", "whatchanged", "format-patch"];

/// Whether this command line reaches `check_updates()` (`unpack-trees.c:404`) and
/// therefore `get_parallel_checkout_configs()` at `:482` — the read of
/// `checkout.workers` and `checkout.thresholdForParallelism`
/// ([`crate::worktree::parallel_checkout_configs`]).
///
/// The call is unconditional inside `check_updates()`, so it happens even when
/// there is nothing to update (`git checkout main` while already on `main` still
/// refuses a bad value), but only for the modes that go through the worktree
/// update at all. Measured against git 2.55.0 with
/// `-c checkout.thresholdForParallelism=bogus` — refused / not refused:
///
/// ```text
/// checkout main          refused    reset --soft HEAD    not refused
/// checkout b2            refused    reset --mixed HEAD   not refused
/// checkout -- f          refused    reset                not refused
/// switch main            refused    reset --hard HEAD    refused
/// restore f              refused    reset --merge HEAD   refused
/// restore --worktree f   refused    reset --keep HEAD    refused
/// restore --staged f     not ref.   read-tree HEAD       not refused
/// restore --staged
///         --worktree f   refused    read-tree -m HEAD    not refused
/// checkout-index -a      refused    read-tree -m -u HEAD refused
/// ```
///
/// `merge`, `rebase`, `cherry-pick`, `revert`, `stash` and `clone` reach
/// `check_updates()` too, but only on the paths where they actually rewrite the
/// worktree, which is not decidable from the command line; they are left out so
/// this never refuses something git would have run.
fn updates_worktree(sub: &str, args: &[String]) -> bool {
    let has = |names: &[&str]| {
        args.iter()
            .any(|a| names.iter().any(|n| a == n || a.starts_with(&format!("{n}="))))
    };
    match sub {
        "checkout" | "switch" | "checkout-index" => true,
        // `restore` writes the worktree unless `--staged` was given alone;
        // `--staged --worktree` writes both (builtin/checkout.c's `opts->checkout_worktree`).
        "restore" => !has(&["--staged", "-S"]) || has(&["--worktree", "-W"]),
        // `reset`'s three worktree-touching modes (builtin/reset.c's `reset_type`).
        "reset" => has(&["--hard", "--merge", "--keep"]),
        // `read-tree -u` only means anything with `-m`/`--reset`/`--prefix`, which
        // is exactly when it updates.
        "read-tree" => has(&["-u", "--update"]),
        _ => false,
    }
}

/// Whether `sub` names a verb [`run`] dispatches — a superset verb or a ported
/// porcelain command. Alias expansion uses this to stop at a real command
/// (builtins win over an `alias.<cmd>` of the same name, exactly as git does)
/// rather than mistaking it for an alias.
pub fn is_verb(sub: &str) -> bool {
    SUPERSET_VERBS.contains(&sub) || PORCELAIN_VERBS.contains(&sub)
}

/// One-line usage for each z-verb, printed on `-h`/`--help`. `None` for anything
/// that is not a z-verb, so the dispatcher leaves other commands' `-h` alone.
fn z_usage(sub: &str) -> Option<&'static str> {
    Some(match sub {
        "zsync" => "usage: git zsync [--force] — reconcile submodules to origin/main AND fan this checkout's HEAD out to all its local dups (offline); --force hard-resets every dup (diverged/dirty included)",
        "zbump" => "usage: git zbump [<submodule-path>...] — forward-only submodule gitlink bumps",
        "zevents" => "usage: git zevents [-n <count>] [--kind commit|stage|status|reconcile] [--repo <substr>] [--json] [--no-follow] — one live feed of commits/reconciles/status-changes across the whole tree",
        "zpin" => "usage: git zpin [<path>...|list] [--json] — freeze repos from daemon autonomy (no autobump/reconcile until unpinned)",
        "zunpin" => "usage: git zunpin [<path>...|--all] — unfreeze pinned repos",
        "zbroadcast" => "usage: git zbroadcast [--to <session>] [<msg>...] — post an inter-agent message, or (no args) read your unread inbox",
        "zhandoff" => "usage: git zhandoff <repo-path> <session> — reassign a repo's claim to another agent session and notify it",
        "zon" => "usage: git zon [--kind commit|stage|status|reconcile] [--repo <substr>] -- <cmd> | git zon list | git zon rm <id> — run a command on a semantic feed event",
        "zsince" => "usage: git zsince <duration|snapshot> [--kind K] [--repo R] [--json] — everything across the tree since a time (90s/45m/2d/1h30m) or snapshot",
        "zcontend" => "usage: git zcontend [--json] — live agent-vs-agent contention: claims, per-repo job backlog, contested repos",
        "zwaitfor" => "usage: git zwaitfor <clean|idle|synced|<repo> <sha>> [--timeout <secs>] — block until a tree-wide state holds",
        "zgraph" => "usage: git zgraph [--json] — fleet topology: dup groups (same origin, multiple local checkouts)",
        "zrewind" => "usage: git zrewind <duration> [--dry-run] — restore the whole tree (repo + submodules) to the state it had <duration> ago via per-repo reflog reset",
        "zguard" => "usage: git zguard deny|warn <pattern> [--when detached|dirty|protected|unsigned] [-m <msg>] | list | rm <id> | clear | test <cmd>... — fleet-wide command policy that refuses/warns on matching git commands",
        // The alias needs its own line: `git zverbs` prints one usage per verb,
        // and a shared string would list `zguard` twice and `zpolicy` never.
        "zpolicy" => "usage: git zpolicy <deny|warn|list|rm|clear|test> ... — alias of `git zguard`",
        "ztail" => "usage: git ztail [-n <count>] [--kind commit|stage|status|reconcile] [--repo <substr>] [--json] [--no-follow] — alias of git zevents",
        "zcommands" => "usage: git zcommands [-n <count>] [--repo <substr>] [--json] [--no-follow] [--off] [--clear] — live feed of every git command run across the fleet",
        "znative" => "usage: git znative load|add|remove|list|info|update|gc|clean [SOURCE|NAME] — the plugin package manager: install and register native (Rust cdylib) and script (git-<verb>) plugins from one content-addressed store",
        "zintercept" => "usage: git zintercept before|after|around <pattern> -- <cmd> | list | remove <id> | clear — AOP hooks that run advice around matching git commands",
        "zaudit" => "usage: git zaudit [--agent <ppid>] [--repo <substr>] [--cmd <substr>] [--mutating] [--summary] [-n <count>] [--json] — queryable audit trail over the fleet command log",
        "zscan" => "usage: git zscan [selectors] — parallel secret scan of tracked content across indexed repos (exits non-zero if any found)",
        "zsigs" => "usage: git zsigs [selectors] [-n <count>] — fleet commit-signature check: flag unsigned/bad/unverifiable HEAD commits (gpg/ssh via %G?); exits non-zero if any found",
        "zreview" => "usage: git zreview [selectors] — aggregate the pending uncommitted change (short status + diffstat) of every dirty indexed repo",
        "zremote" => "usage: git zremote set <old> <new> [selectors] [-n|--dry-run] — rewrite remote URLs across the fleet, replacing substring <old> with <new>",
        "zrollback" => "usage: git zrollback [selectors] [--steps <n>] [--apply] [--force] — fleet-wide undo of the last mutating op (reset --hard HEAD@{n}); dry-run unless --apply; skips dirty/mid-op/would-diverge repos unless --force",
        "zsched" => "usage: git zsched add <duration> -- <cmd> | list | rm <id> | clear | run <id> — daemon-hosted scheduled fleet commands (a built-in cron for the tree)",
        "zdaemon" => "usage: git zdaemon <start|stop|restart|status|info|ping|log>",
        "zconfig" => "usage: git zconfig [<name> [on|off|<count>|default]] — toggle daemon features (see `git help zconfig`)",
        "zrepos" => "usage: git zrepos [<pattern>...] [--json] — list indexed repos; patterns filter by case-insensitive substring",
        "zreindex" => "usage: git zreindex [--sync|--async] [<path>...] — (re)crawl for git repos and refresh the index",
        "zshadow" => "usage: git zshadow [<dir>] [-n|--print] [--all] — install the ~/.zvcs shadow (git shim, dashed links, man pages, zsh _git) and print the PATH/MANPATH/fpath lines to eval",
        "zdashed" => "usage: git zdashed [<dir>] — install a git-<verb> symlink for every builtin",
        "zjobs" => "usage: git zjobs [-n <count>] [--json] — list recent ledger jobs (newest first)",
        "zjob" => "usage: git zjob <id> | git zjob <stop|restart> <id> — show or control a job",
        "zcommit" => "usage: git zcommit [<path>...] -m <msg> [--push] — queue an atomic staged-commit job",
        "zpush" => "usage: git zpush [<refspec>] — queue an async push job with a network-free ff pre-flight",
        "zsubmit" => "usage: git zsubmit [--] <command> [args...] — run an arbitrary command as an async daemon job (track with zjobs/zjob)",
        "zrepl" => "usage: git zrepl — interactive console over every zvcs command (z-verbs + git porcelain)",
        "zbanner" => "usage: git zbanner [--color|--no-color] — reprint the zrepl startup banner (logo + live system/verb/repo stats)",
        "zclaim" => "usage: git zclaim [<path>] — lease a repo for this session",
        "zunclaim" => "usage: git zunclaim [--force] [<path>] — release a lease on a repo",
        "zwho" => "usage: git zwho [--json] — list active claims (who is working what)",
        "zstatus" => "usage: git zstatus [--all] [--json] — cached working-tree status of indexed repos",
        "zprecache" => "usage: git zprecache [-n <commits>] [-q] — precompute the log caches (abbreviations, --stat tallies) for recent commits",
        "zlog" => "usage: git zlog [-n <count>] — machine-wide reflog timeline across all indexed repos",
        "zundo" => "usage: git zundo [<path>] — rewind a repo one reflog step (reset --hard to previous HEAD)",
        "zsnapshot" => "usage: git zsnapshot <name> — record the tree's HEADs as a restore point",
        "zrestore" => "usage: git zrestore <name> — reset the whole tree back to a snapshot",
        "zsnapshots" => "usage: git zsnapshots — list snapshot names and their repo counts",
        "zworktree" => "usage: git zworktree <add <name>|list|remove <name>> — tree-wide private worktrees",
        "zstash" => "usage: git zstash [<name>] — stash every dirty repo in the tree under <name>",
        "zunstash" => "usage: git zunstash [<name>] — pop the tree-wide stash back (LIFO)",
        "zstashes" => "usage: git zstashes — list tree-wide stashes and their repo counts",
        "zup" => "usage: git zup [<path>] — reconcile the tree at cwd (or <path>) to latest",
        "zforeach" => "usage: git zforeach [<pattern>...|--repo <p>|--dirty|--ahead|--behind|--claimed|--session <s>] -- <command>...",
        "zhook" => "usage: git zhook <set <command>|unset|show|list|test>",
        "ztrigger" => "usage: git ztrigger <DIR> <command>... [--throttle <dur>] | git ztrigger <list|rm DIR|test DIR|tail|top> — run a command on any file change in DIR (leading-edge throttle, default 500ms; tail/top show fires live)",
        "zwatch" => "usage: git zwatch <DIR> | git zwatch <list|rm DIR> — watch DIR (index + cached status) without a command",
        "zverbs" => "usage: git zverbs [--json|--html] — list every zvcs extension verb and its usage (--json for scripting, --html emits the full docs/reference.html reference page)",
        "zselectors" => "usage: git zselectors — print the shared [selectors] grammar (see also `git help zselectors`)",
        "zcd" => "usage: git zcd [<dir>|-] — change the working directory (for the zrepl console)",
        "zpwd" => "usage: git zpwd — print the working directory",
        "zls" => "usage: git zls [-alrt] [<path>] — git-aware directory listing (per-file status like eza --git)",
        "zenv" => "usage: git zenv [<NAME=VALUE>...|<NAME>...] — print, set, or query environment variables",
        "zunset" => "usage: git zunset <NAME>... — remove environment variables",
        "zecho" => "usage: git zecho [-n] [<arg>...] — print arguments joined by a space",
        "zdoctor" => "usage: git zdoctor — health check of the zvcs environment (shadow, daemon, ledger, man pages)",
        "zmkdir" => "usage: git zmkdir [-p] <dir>... — create directories",
        "ztouch" => "usage: git ztouch <file>... — create files or bump their mtime",
        "zrm" => "usage: git zrm [-r] [-f] <path>... — remove files/directories (filesystem, not git rm)",
        "zcp" => "usage: git zcp [-r] <src>... <dst> — copy files/directories",
        "zmv" => "usage: git zmv <src>... <dst> — move/rename files/directories",
        "zcat" => "usage: git zcat <file>... — print file contents to stdout",
        "zln" => "usage: git zln [-s] <target> <link> — create a hard link or symlink (-s)",
        "zheads" => "usage: git zheads [selectors] [--json] — HEAD branch/id (+dirty) of each indexed repo, in parallel",
        "zdirty" => "usage: git zdirty [selectors] [--json] — list indexed repos with uncommitted tracked changes, in parallel",
        "zbranches" => "usage: git zbranches [selectors] [--json] — local branches of each indexed repo, in parallel",
        "ztags" => "usage: git ztags [selectors] [--json] — tag count of each indexed repo, in parallel",
        "zremotes" => "usage: git zremotes [selectors] [--json] — remotes and fetch URLs of each indexed repo",
        "zsize" => "usage: git zsize [selectors] [--json] — on-disk .git size of each indexed repo (largest first)",
        "zage" => "usage: git zage [selectors] [--json] — how long ago each indexed repo's HEAD commit was made",
        "zpull" => "usage: git zpull [selectors] — parallel fetch + fast-forward of every indexed repo (ff-only)",
        "zattach" => "usage: git zattach [selectors] — re-attach every detached-HEAD indexed repo to its mainline branch (local, no-clobber, no network)",
        "zgrep" => "usage: git zgrep [selectors] [-i] <pattern> [--json] — parallel regex search of tracked content across indexed repos",
        "zahead" => "usage: git zahead [selectors] [--json] — indexed repos with commits not yet on their upstream",
        "zbehind" => "usage: git zbehind [selectors] [--json] — indexed repos whose upstream is ahead of them",
        "zunpushed" => "usage: git zunpushed [selectors] [--json] — per-repo unpushed commits (id + summary); the detailed zahead",
        "zunpulled" => "usage: git zunpulled [selectors] [--json] — per-repo commits the upstream has that local lacks; the detailed zbehind",
        "zauthors" => "usage: git zauthors [selectors] [--json] — commit counts by author across indexed repos, ranked",
        "zhot" => "usage: git zhot [selectors] [<days>] [--json] — indexed repos ranked by commits in the last <days> (default 30)",
        "zconflicts" => "usage: git zconflicts [selectors] [--json] — indexed repos mid-merge/rebase/cherry-pick/revert/bisect or with conflicts",
        "zfetch" => "usage: git zfetch [selectors] — parallel git fetch across every indexed repo",
        "zgc" => "usage: git zgc [selectors] — parallel git gc across every indexed repo",
        "zfsck" => "usage: git zfsck [selectors] — parallel git fsck across every indexed repo",
        "zprune" => "usage: git zprune [selectors] — parallel git prune across every indexed repo",
        "zreset" => "usage: git zreset [selectors] [--soft|--mixed|--hard] [<ref>] — parallel git reset across indexed repos",
        "zabort" => "usage: git zabort [selectors] — abort an in-progress merge/rebase/cherry-pick/revert in every mid-op repo",
        "zcheckout" => "usage: git zcheckout [selectors] <branch> — check out <branch> in every indexed repo that has it",
        "ztagall" => "usage: git ztagall [selectors] <tag> — create <tag> at HEAD in every indexed repo",
        "zcommitall" => "usage: git zcommitall [selectors] -m <msg> — commit tracked changes (commit -a) in every dirty repo",
        "zpushall" => "usage: git zpushall [selectors] — push every indexed repo that is ahead of its upstream",
        "zclean" => "usage: git zclean -f [selectors] — remove untracked files (git clean -fd) in every indexed repo (-f required)",
        "zwait" => "usage: git zwait [<path>] — block until the repo's async jobs drain",
        "zqueue" => "usage: git zqueue — list queued/running async jobs",
        "zbarrier" => "usage: git zbarrier — block until the whole async job queue is idle",
        "zstale" => "usage: git zstale [selectors] [<days>] [--json] — indexed repos whose HEAD is older than <days> (default 90)",
        "zlast" => "usage: git zlast [selectors] [--json] — indexed repos ordered by HEAD commit time, newest first",
        "zbig" => "usage: git zbig [selectors] [<n>] [--json] — largest tracked files across indexed repos (top <n>, default 20)",
        "zfiles" => "usage: git zfiles [selectors] [--json] — tracked file count of each indexed repo (largest first)",
        "zcommits" => "usage: git zcommits [selectors] [--json] — HEAD-history commit count of each indexed repo (deepest first)",
        "zpristine" => "usage: git zpristine [selectors] [--json] — indexed repos that are clean, attached, and in sync (nothing to do)",
        "zdivergent" => "usage: git zdivergent [selectors] [--json] — indexed repos both ahead of and behind their upstream",
        "zorphans" => "usage: git zorphans [selectors] [--json] — indexed repos with no remote configured",
        "zsessions" => "usage: git zsessions [--json] — active sessions ranked by repos held",
        "zidle" => "usage: git zidle [selectors] — indexed repos with no active claim (free to pick up)",
        "zdashboard" => "usage: git zdashboard [--json] — instant one-screen health summary from the status cache + ledger",
        "zppid" => "usage: git zppid [--json] — per-process commit tally: each invoking process (ppid) and how many commits it has landed",
        "zprocs" => "usage: git zprocs [--json] — per-process command breakdown: how many of each mutating verb (commit/push/add/merge/…) each process has run",
        "ztop" => "usage: git ztop [selectors] [--interval <secs>] [--once] [--mono] — live htop-style fleet monitor, most churn on top",
        _ => return None,
    })
}

/// `git zverbs` — print every superset (`z*`) verb with its one-line usage. The
/// text is [`z_usage`] itself, minus the `usage: git ` lead-in, so the listing is
/// the same source of truth each verb's own `-h` prints and can never drift.
fn print_verbs(args: &[String]) -> Result<ExitCode> {
    if args.iter().any(|a| a == "--html") {
        print!("{}", superset::manpage::html_reference());
        return Ok(ExitCode::SUCCESS);
    }
    let json = args.iter().any(|a| a == "--json");
    for verb in SUPERSET_VERBS {
        if let Some(usage) = z_usage(verb) {
            let u = usage.strip_prefix("usage: git ").unwrap_or(usage);
            if json {
                println!("{}", serde_json::json!({"verb": verb, "usage": u}));
            } else {
                println!("{u}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Index-mutating verbs whose primary operation takes the repo write lock. On
/// lane contention these auto-queue as a job instead of blocking (see [`run`]).
/// Deliberately excludes verbs that only lock conditionally or are not index
/// writers (`config` reads, `fetch`/`fetch-pack`/`http-fetch`, `remote`, `init`),
/// so those never get deferred.
const LOCK_VERBS: &[&str] = &[
    "add", "am", "apply", "checkout", "cherry-pick", "commit", "commit-tree", "merge",
    "mv", "rebase", "reset", "restore", "revert", "rm", "stage", "stash", "switch",
    "read-tree", "update-index", "write-tree", "tag", "branch", "notes", "replace",
    "replay", "rerere", "sparse-checkout", "submodule", "mktag", "mktree",
    // Superset verbs that take the repo's write lane. `zbump` (forward-only
    // submodule gitlink bumps) is THE pointer-bump path — `git add` deliberately
    // skips gitlinks. `zsync` fast-forwards local dups off the source repo's lane.
    // Both must queue under contention like `commit` rather than block.
    "zbump", "zsync",
];

/// Whether deferring this command to the job queue could silently swallow work
/// somebody is synchronously waiting for.
///
/// Queueing is a fair-scheduling feature for a command a HUMAN (or an agent)
/// typed: `zvcs: queued job #N`, exit 0, the work lands shortly after. It is a
/// correctness bug for a command another `git` process spawned as a child and is
/// blocked on — hooks, `add -p`'s `apply`, `clone --recurse-submodules`'s
/// `submodule update`, `subtree`'s and `am`'s re-execs, `filter-branch`'s
/// filters. Those parents read exit 0 as "it worked".
///
/// Answers `true` when an ancestor is a `git`/`zvcs` process, and also when the
/// platform will not report our ancestry at all: blocking on a contended lane is
/// never a wrong answer, whereas queueing can be. `ZVCS_NO_QUEUE` forces `true`
/// for callers this cannot see (a child across an ssh or container boundary).
fn queueing_would_swallow_work() -> bool {
    if std::env::var_os("ZVCS_NO_QUEUE").is_some() {
        return true;
    }
    superset::zppid::git_ancestor().unwrap_or(true)
}

/// The verbs that keep running with a `.git/config` git's parser would refuse.
///
/// git's repository config is read by the dispatcher, not the builtin, so the
/// list is not "which commands call `git_config()`" but "which `commands[]`
/// entries have neither `RUN_SETUP` nor `RUN_SETUP_GENTLY` *and* never reach a
/// config read on their own". Measured against git 2.55.0 in a repository whose
/// `.git/config` ends in `[]` — these exit 0, everything else measured exits 128
/// with `fatal: bad config line 8 in file .git/config`:
///
/// ```text
/// version   stripspace   url-parse http://x   credential-cache exit   mailsplit -o.
/// ```
///
/// A second group belongs here for a different reason: `check-ref-format`,
/// `clone`, `get-tar-commit-id`, `remote-ext`, `remote-fd` and `verify-pack` do
/// read configuration, but they read it *themselves*, after their own usage
/// check — so bare they answer 129 (or their own fatal) where a `RUN_SETUP` verb
/// would already have died at 128, and given real arguments they die at 128
/// after their command has started. `git clone . dest` prints `Cloning into
/// '…'` first and only then the config refusal. Gating them in the dispatcher
/// would move the diagnostic ahead of output git puts before it; they reach the
/// same message through the error path in `lib.rs` instead.
///
/// `help` is handled separately below, because it splits on its arguments.
const CONFIG_GATE_EXEMPT_VERBS: &[&str] = &[
    "check-ref-format",
    "clone",
    "credential-cache",
    "credential-cache--daemon",
    "credential-store",
    "get-tar-commit-id",
    "mailsplit",
    "remote-ext",
    "remote-fd",
    "stripspace",
    "url-parse",
    "verify-pack",
    "version",
];

/// `git help` reads configuration only where `cmd_help()` does, see
/// [`crate::porcelain::help::reads_config`]. Measured against git 2.56.0 under a
/// malformed `.git/config`: bare `help`, `-g`, `--developer-interfaces`, `-c`,
/// `-a --no-aliases` and every usage refusal answer as if the file were sound, while
/// `-a`, `--aliases-for-completion` and `help <verb>` exit 128 — and `git <verb>
/// --help` is rewritten to the last of those, so it dies too.
fn help_reads_config(args: &[String]) -> bool {
    crate::porcelain::help::reads_config(args)
}

/// Whether the dispatcher's `read_early_config()` reads the repository's config
/// for this invocation — outside [`CONFIG_GATE_EXEMPT_VERBS`], and for `help`
/// only in the forms [`help_reads_config`] names. Both refusals raised during
/// that read, a line the parser rejects and an `extensions.<key>` value
/// `check_repo_format()` rejects, answer to it.
fn reads_repository_config(sub: &str, args: &[String]) -> bool {
    !CONFIG_GATE_EXEMPT_VERBS.contains(&sub) && (sub != "help" || help_reads_config(args))
}

/// The verbs that answer without ever opening the repository through the path
/// that would surface a repository-format refusal, and therefore need
/// `read_and_verify_repository_format()` reproduced for them explicitly.
///
/// Every other verb opens the repository and gets the same message through the
/// error path in `lib.rs` — `gix` raises `ObjectFormatRequiresV1` and
/// `UnsupportedRepositoryFormatVersion` from its own open, which
/// [`crate::config::repository_format_message`] renders in git's words. These
/// three do not: `init`/`init-db` create rather than open, and `rev-parse`
/// answers `--git-dir` and friends off the discovery walk alone. git checks the
/// format for all of them — `cmd_init_db()` through its own
/// `check_and_apply_repository_format()`, `rev-parse` through
/// `setup_git_directory()` — so the check has to happen before they run.
/// Measured against git 2.55.0 with `extensions.objectFormat = sha256` at
/// `core.repositoryFormatVersion = 0`: all three exit 128 with
/// `fatal: repo version is 0, but v1-only extension found:\n\tobjectformat`.
const REPO_FORMAT_GATE_VERBS: &[&str] = &["init", "init-db", "rev-parse"];

/// The verbs `check_repository_format_gently()` is called for with a non-`NULL`
/// `nongit_ok`, which turns its refusal into a warning and lets the command run
/// **outside** the repository:
///
/// ```c
/// if (verify_repository_format(candidate, &err) < 0) {
///         if (nongit_ok) {
///                 warning("%s", err.buf);
///                 *nongit_ok = -1;
///                 return -1;
///         }
///         die("%s", err.buf);
/// }
/// ```
///
/// That is git.c's `RUN_SETUP_GENTLY` class plus the entries with no setup flag
/// whose builtins call `setup_git_directory_gently()` for themselves. Everything
/// *not* listed here reaches the `die()` arm, which is what
/// [`repository_format_gate`] reproduces.
///
/// `rev-parse` is deliberately absent even though its `commands[]` entry carries
/// no flag: `cmd_rev_parse()` calls the ungentle `setup_git_directory()` for
/// every mode but `--parseopt`/`--sq-quote`, and dies. `grep` and `archive` are
/// present for the opposite reason — they are `RUN_SETUP_GENTLY` entries that
/// [`crate::NO_SETUP_VERBS`] excludes, because the question that list answers
/// ("what still works with no repository at all") is not this one.
///
/// The warning half runs each verb with the repository suppressed from the top of
/// the work tree ([`crate::setup::refuse_repository_format_gently`]): in
/// [`gentle_format_gate`] for `diff` and the `RUN_SETUP_GENTLY` entries, and where
/// the verb calls `setup_git_directory_gently()` itself for the rest (`help <topic>`,
/// `check-ref-format --branch`, `hash-object`, `stripspace -s`/`-c` through
/// [`gentle_setup_gates`]). Every `read_early_config()` then has
/// `discover_git_directory_reason()` (setup.c:1765-1767) emit a second
/// `warning: ignoring git dir '<dir>': …` ([`crate::setup::read_early_config_ignored_format`]),
/// and a later `setup_git_directory()` dies with the refusal ([`crate::fatal::no_repository_walked`]).
/// The verbs that never set up (`version`, `url-parse`, `mailsplit`, `remote-ext`, …)
/// never meet the format; `upload-pack`, `receive-pack` and `upload-archive--writer`
/// meet it in `enter_repo()`, which dies ([`crate::setup::enter_repo_gitfile_gate`]).
const FORMAT_GENTLE_VERBS: &[&str] = &[
    "apply",
    "archive",
    "bugreport",
    "bundle",
    "check-ref-format",
    "clone",
    "column",
    "config",
    "credential",
    "credential-cache",
    "credential-cache--daemon",
    "credential-store",
    "diagnose",
    "diff",
    "difftool",
    "for-each-repo",
    "get-tar-commit-id",
    "grep",
    "hash-object",
    "help",
    "hook",
    "index-pack",
    "interpret-trailers",
    "ls-remote",
    "mailinfo",
    "mailsplit",
    "merge-file",
    "mergetool",
    "patch-id",
    "receive-pack",
    "remote-ext",
    "remote-fd",
    "shortlog",
    "show-index",
    "stripspace",
    "upload-archive",
    "upload-archive--writer",
    "upload-pack",
    "url-parse",
    "var",
    "verify-pack",
    "version",
];

/// `read_and_verify_repository_format()` (setup.c:753-777) for the verb about to
/// run, or `None` to carry on.
///
/// Two readings of the repository's format meet here and they answer different
/// questions:
///
/// * **`gix`'s own**, for [`REPO_FORMAT_GATE_VERBS`] — the verbs that would never
///   open the repository and so would never surface `gix`'s error at all. It
///   covers what `gix` itself refuses (`ObjectFormatRequiresV1`,
///   `UnsupportedRepositoryFormatVersion`) and nothing more.
/// * **The port of `verify_repository_format()`**
///   ([`crate::config::repository_format_refusal`]), which covers the arms `gix`
///   has no error for at all. The one that matters is
///   `unknown repository extension found:` — an `extensions.<anything>` git does
///   not know, at `core.repositoryFormatVersion = 1`. `gix` reads such a
///   repository happily, so every verb ran and exited 0 where stock git exits
///   128. It also reaches `noop-v1` and the other v1-only extensions at version
///   0, which `gix` only diagnoses for `objectformat`.
///
/// The second check runs for every verb outside [`FORMAT_GENTLE_VERBS`], which is
/// exactly the set git calls `check_repository_format_gently()` for with a
/// `NULL` `nongit_ok` and therefore dies for. It is ordered after the `gix`
/// reading so the verbs in both keep the message they already produced.
///
/// `rev-parse --parseopt` and `--sq-quote` are handled before
/// `setup_git_directory()` in `builtin/rev-parse.c` and so skip both, exactly as
/// they skip the settings block.
fn repository_format_gate(sub: &str, args: &[String]) -> Option<ExitCode> {
    if rev_parse_before_setup_mode(sub, args) {
        return None;
    }
    let msg = format_refusal(sub, args)?;
    crate::trace2::error(&msg);
    eprintln!("fatal: {msg}");
    Some(ExitCode::from(crate::fatal::EXIT_FATAL))
}

/// `cmd_rev_parse()` answers `--parseopt` and `--sq-quote` before `setup_git_directory()`
/// only as `argv[1]` (builtin/rev-parse.c:725-729); anywhere later they are ordinary
/// arguments of a command that has already set up.
fn rev_parse_before_setup_mode(sub: &str, args: &[String]) -> bool {
    sub == "rev-parse"
        && matches!(args.first().map(String::as_str), Some("--parseopt" | "--sq-quote"))
}

/// The `err.buf` half of [`repository_format_gate`], split out so the two
/// readings read as the two questions they are.
fn format_refusal(sub: &str, args: &[String]) -> Option<String> {
    // `check_repo_format()` refusing an `extensions.<key>` value happens inside
    // the config *reader*, so it precedes every reading below — and it prints its
    // own `error:` line ahead of the reader's `fatal:`.
    //
    // Being part of that read, it refuses exactly the verbs whose repository
    // config is read at all — [`config_file_gate`]'s set — and not only the ones
    // setup dies for. Measured against git 2.55.0 with `extensions.objectFormat =
    // bogus` at version 1: the `RUN_SETUP_GENTLY` verbs `column`, `config`,
    // `diff`, `grep`, `bundle`, `hash-object`, `var`, `merge-file`,
    // `interpret-trailers`, `patch-id`, `mailinfo`, `help -a` and the rest all
    // print `error: invalid value for 'extensions.objectformat': 'bogus'` and
    // `fatal: bad config line …` at 128, while `version`, `stripspace`,
    // `url-parse`, `mailsplit`, `check-ref-format`, `credential-store get` and a
    // bare `help` run.
    if reads_repository_config(sub, args) {
        if let Some(fatal) = extension_value_refusal(sub) {
            return Some(fatal);
        }
    }
    if REPO_FORMAT_GATE_VERBS.contains(&sub) {
        let discovered = crate::setup::discover().err();
        if let Some(gix::discover::Error::Open(gix::open::Error::Config(config))) = &discovered {
            if let Some(msg) = crate::config::repository_format_message(config) {
                // `gix` stops at the first offender it knows; git lists every one, so the
                // port of `verify_repository_format()` answers whenever it has the file.
                return Some(crate::config::repository_format_refusal().unwrap_or(msg));
            }
        }
    }
    // `read_repository_format()` dies inside the config reader on a version it cannot
    // parse, so the gentle verbs are refused as well. `stripspace` is the exception: it reaches
    // the read only in `-s` and `-c`, after its option parse, through [`gentle_setup_gates`].
    // `version`, `url-parse`, `credential-cache` and `mailsplit` never reach it at all (measured
    // under git 2.56.0: `mailsplit -o.` with `core.repositoryFormatVersion = all` prints `0`).
    if !matches!(sub, "stripspace" | "version" | "url-parse" | "credential-cache" | "mailsplit") {
        if let Some(msg) = crate::config::repository_version_refusal() {
            return Some(msg);
        }
    }
    if FORMAT_GENTLE_VERBS.contains(&sub) {
        return None;
    }
    crate::config::repository_format_refusal()
}

/// The `commands[]` entries flagged `RUN_SETUP_GENTLY` (git.c:537-679): `run_builtin()`
/// calls `setup_git_directory_gently(the_repository, &no_repo)` for each before the
/// builtin's own `fn` (git.c:486-487), so a refused format warns there, ahead of any
/// option parse, `-h` included.
const RUN_SETUP_GENTLY_VERBS: &[&str] = &[
    "apply",
    "archive",
    "bugreport",
    "bundle",
    "column",
    "config",
    "credential",
    "diagnose",
    "difftool",
    "for-each-repo",
    "grep",
    "hook",
    "index-pack",
    "interpret-trailers",
    "ls-remote",
    "mailinfo",
    "merge-file",
    "patch-id",
    "shortlog",
    "show-index",
    "var",
];

/// The warning half of `check_repository_format_gently()` for the gentle verbs
/// this port carries on outside the repository for, see
/// [`crate::setup::refuse_repository_format_gently`].
///
/// * `diff`: its `nongit` arm is `DIFF_NO_INDEX_IMPLICIT` (builtin/diff.c:458-477),
///   which [`crate::porcelain::diff`] already reaches whenever discovery finds nothing.
/// * [`RUN_SETUP_GENTLY_VERBS`]: `run_builtin()`'s own setup, then — unless the entry
///   carries `DELAY_PAGER_CONFIG` (`config` alone) or the command line already chose
///   a pager — `check_pager_config()` (git.c:493-495), whose `read_early_config()`
///   re-walks to the refused repository and warns `ignoring git dir`.
///
/// `--help` first is `handle_builtin()`'s rewrite to `git help <cmd>`, which never
/// reaches the verb's setup.
fn gentle_format_gate(sub: &str, args: &[String]) -> Option<ExitCode> {
    if args.first().is_some_and(|a| a == "--help") {
        return None;
    }
    if sub == "diff" {
        return crate::setup::refuse_repository_format_gently();
    }
    if !RUN_SETUP_GENTLY_VERBS.contains(&sub) {
        return None;
    }
    if let Some(code) = crate::setup::refuse_repository_format_gently() {
        return Some(code);
    }
    if sub != "config" && crate::pager::pager_choice_open() {
        crate::setup::read_early_config_ignored_format();
    }
    None
}

/// `check_repo_format()` refusing an `extensions.<key>` value of the repository's config: prints
/// the `error:` line and returns the `fatal:` text, or `None` to carry on.
fn extension_value_refusal(sub: &str) -> Option<String> {
    // Named the way [`config_file_gate`] names it: `cmd_init_db()` reads the
    // config through `set_git_dir(real_path(…))`, so `init` spells the file
    // absolutely where a `RUN_SETUP` verb keeps the relative `.git/config`.
    let naming = match sub {
        "init" | "init-db" => crate::config::GitDirNaming::Absolute,
        _ => crate::config::GitDirNaming::AsDiscovered,
    };
    let (diagnostic, fatal) = crate::config::extension_value_refusal(naming)?;
    if let Some(diagnostic) = diagnostic {
        eprintln!("error: {diagnostic}");
    }
    Some(fatal)
}

/// The reads of the repository's configuration that `setup_git_directory_gently()` performs
/// for a verb which only reaches it in some modes, after the verb has parsed its own options:
/// a line the parser rejects, an `extensions.<key>` value `check_repo_format()` rejects, and a
/// repository version it cannot parse. [`reads_repository_config`] exempts such a verb from the
/// dispatcher's own pass, so the verb calls this at the point git does. Then the format check
/// itself, whose refusal is only a warning here (setup.c:771-777), see
/// [`crate::setup::refuse_repository_format_gently`]. Returns the exit code to leave with.
pub(crate) fn gentle_setup_gates(sub: &str) -> Option<ExitCode> {
    let refused = crate::config::bad_config_line(crate::config::ConfigScopes::Repository, crate::config::GitDirNaming::AsDiscovered)
        .or_else(|| extension_value_refusal(sub))
        .or_else(crate::config::repository_version_refusal);
    let Some(msg) = refused else {
        return crate::setup::refuse_repository_format_gently();
    };
    crate::trace2::error(&msg);
    eprintln!("fatal: {msg}");
    Some(ExitCode::from(crate::fatal::EXIT_FATAL))
}

/// `fatal: bad config line <n> in file <path>` for the repository's own config
/// files, or `None` to carry on.
///
/// Returns the exit code to leave with. The diagnostic is written here rather
/// than returned as an error because it is not the command's — `run_builtin()`
/// dies with it before the command exists.
fn config_file_gate(sub: &str, args: &[String]) -> Option<ExitCode> {
    if !reads_repository_config(sub, args) {
        return None;
    }
    // `cmd_init_db()` resolves the directory for itself and calls
    // `set_git_dir(real_path(…))` instead of using the setup that leaves the
    // relative `.git` behind, so its message names the absolute path.
    let naming = match sub {
        "init" | "init-db" => crate::config::GitDirNaming::Absolute,
        _ => crate::config::GitDirNaming::AsDiscovered,
    };
    // `git jump` is an external command: git.c reaches the repository configuration only through
    // `read_early_config()`, which never applies `extensions.worktreeConfig`.
    let scopes = match sub {
        "jump" => crate::config::ConfigScopes::EarlyRepository,
        _ => crate::config::ConfigScopes::Repository,
    };
    // `git config` is `RUN_SETUP_GENTLY`: setup reads the repository's config for
    // its format alone, through `read_repository_format()`, which follows no
    // `include.path` (setup.c). Whether it reads them again with its includes is
    // its own options' business — the pager check, `respect_includes`, the
    // `core.configLockTimeout` read of a write — so it meets an include it
    // refuses at that point ([`crate::porcelain::config`]). Every refusal of an
    // include is left to those points — no value, a directory, a circular chain,
    // a remote URL in a `hasconfig:remote.*.url:` include — since `config` opens
    // the repository without includes when it does not follow them. Only an
    // included file that will not parse still dies here, as gix cannot open the
    // repository past it.
    let msg = match sub {
        "config" => match crate::config::first_unparsable_config_file(scopes, naming) {
            Some(stop) if !stop.is_include_stop() => {
                stop.print_preface();
                stop.message()
            }
            _ => crate::config::bad_config_line_without_includes(scopes, naming)?,
        },
        _ => crate::config::bad_config_line(scopes, naming)?,
    };
    crate::trace2::error(&msg);
    eprintln!("fatal: {msg}");
    Some(ExitCode::from(crate::fatal::EXIT_FATAL))
}

/// Which configuration callback `git init` is running when it reads the repository it is
/// creating.
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum InitConfigPass {
    /// `init_db()`'s `repo_config(git_default_core_config)` (setup.c): the `core.*` keys
    /// alone, read before the skeleton is laid down.
    Core,
    /// `create_default_files()`'s `repo_config(git_default_config)` (setup.c), after the
    /// templates were copied: every key `git_default_config()` checks.
    Full,
}

/// The configuration gates `git init` / `git init-db` run, at the point `cmd_init_db()`
/// reaches them rather than ahead of the command.
///
/// `cmd_init_db()` parses its options, enters the operand directory (creating it), validates
/// `--object-format` / `--ref-format` and only then reads configuration — the files of the
/// git directory it is initialising (`./.git`, or `$GIT_DIR`), not those of whatever
/// repository the cwd was in. [`InitConfigPass::Core`] also carries the repository-format
/// reads (`read_and_verify_repository_format()`), which precede the `core.*` walk.
///
/// `git_dir` stands in for `$GIT_DIR` while the gates run, because they locate the
/// repository through it. Returns the exit code to leave with, as the other gates do.
pub(crate) fn init_config_gate(
    sub: &str,
    git_dir: &std::path::Path,
    pass: InitConfigPass,
) -> Result<Option<ExitCode>> {
    struct GitDirEnv(Option<std::ffi::OsString>);
    impl Drop for GitDirEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(previous) => std::env::set_var("GIT_DIR", previous),
                None => std::env::remove_var("GIT_DIR"),
            }
        }
    }
    let _restore = GitDirEnv(std::env::var_os("GIT_DIR"));
    std::env::set_var("GIT_DIR", git_dir);

    if pass == InitConfigPass::Core {
        if let Some(code) = config_file_gate(sub, &[]) {
            return Ok(Some(code));
        }
        if let Some(code) = repository_format_gate(sub, &[]) {
            return Ok(Some(code));
        }
    }
    let repo = crate::setup::discover().ok();
    let mut values = crate::config::walk_config_gently(repo.as_ref());
    if pass == InitConfigPass::Core {
        values.retain(|v| v.key.starts_with("core."));
    }
    crate::default_config::validate_values(values)
        .map_err(crate::default_config::Rejection::into_error)?;
    Ok(None)
}

/// Whether `refs/stash` exists, i.e. whether `list_stash()` would reach its
/// `git log` child at all (builtin/stash.c:963-964). Used only to decide
/// whether that child's config refusals are owed.
fn stash_ref_exists(repo: &gix::Repository) -> bool {
    repo.try_find_reference("refs/stash").ok().flatten().is_some()
}

/// The entries of git.c's `commands[]` flagged `RUN_SETUP` (not `_GENTLY`).
const RUN_SETUP_VERBS: &[&str] = &[
    "add", "am", "annotate", "backfill", "bisect", "blame", "branch", "cat-file",
    "check-attr", "check-ignore", "check-mailmap", "checkout", "cherry", "cherry-pick",
    "clean", "commit", "commit-graph", "commit-tree", "count-objects", "describe",
    "diff-files", "diff-index", "diff-pairs", "diff-tree", "fast-export", "fast-import",
    "fetch", "fetch-pack", "fmt-merge-msg", "for-each-ref", "format-patch", "format-rev",
    "fsck", "fsck-objects", "fsmonitor--daemon", "gc", "history", "last-modified", "log",
    "ls-files", "ls-tree", "maintenance", "merge", "merge-base", "merge-index", "merge-ours",
    "merge-recursive", "merge-recursive-ours", "merge-recursive-theirs", "merge-subtree",
    "merge-tree", "mktag", "mktree", "multi-pack-index", "mv", "name-rev", "notes",
    "pack-objects", "pack-redundant", "pack-refs", "pickaxe", "prune", "prune-packed", "pull",
    "push", "range-diff", "read-tree", "rebase", "reflog", "refs", "remote", "repack",
    "replace", "replay", "repo", "rerere", "reset", "restore", "rev-list", "revert", "rm",
    "send-pack", "show", "show-branch", "show-ref", "sparse-checkout", "stage", "stash",
    "status", "submodule--helper", "switch", "symbolic-ref", "tag", "unpack-file",
    "unpack-objects", "update-index", "update-ref", "update-server-info", "verify-commit",
    "verify-tag", "whatchanged", "worktree", "write-tree",
];

/// `run_builtin()`'s `setup_git_directory()` for a `RUN_SETUP` builtin (git.c:474-481):
/// with no repository it dies "not a git repository" before the builtin parses a
/// single option — so `git update-ref --bogus` outside one is that fatal at 128,
/// not the option's usage error at 129. A lone `-h` or `--help-all` demotes the
/// setup to gentle, and `--help` never gets here (`handle_builtin()` rewrote it).
///
/// The walk is probed first, without opening anything; only when it finds nothing
/// is the full discovery asked, for the answer and the sentence setup would give.
fn run_setup_gate(sub: &str, args: &[String]) -> Option<ExitCode> {
    let help = args.len() == 1 && (args[0] == "-h" || args[0] == "--help-all");
    if help || args.first().is_some_and(|a| a == "--help") || !RUN_SETUP_VERBS.contains(&sub) {
        return None;
    }
    // The walk stops at `$GIT_CEILING_DIRECTORIES` like setup's does; a ceiling with no entry above
    // the starting directory is no ceiling at all (see `setup::discover_with_overrides`).
    let walk = gix::discover::upwards::Options {
        match_ceiling_dir_or_error: false,
        ..Default::default()
    }
    .apply_environment();
    if gix::discover::upwards_opts(std::path::Path::new("."), walk).is_ok() {
        return None;
    }
    let err = crate::setup::discover().err()?;
    let msg = crate::fatal::discovery_message(&err)?;
    eprintln!("fatal: {msg}");
    Some(ExitCode::from(crate::fatal::EXIT_FATAL))
}

pub fn run(sub: &str, args: &[String]) -> Result<ExitCode> {
    // Fleet command log: record this invocation when `git zcommands` has turned
    // logging on. A single `stat` (no work) when it is off, so the hot path pays
    // essentially nothing; best-effort, never fails the command.
    superset::zcommands::log_invocation(sub, args);

    // `prepare_repo_settings()` + the builtin's own `command_requires_full_index = 0`: how
    // every index this command reads is to be held (`crate::sparse_index`).
    crate::sparse_index::note_command(sub, args);

    // `packet_trace_identity()`, which the transport builtins call first thing.
    crate::trace::identity_for(sub);

    // Fleet-wide command policy (`git zguard`): refuse or warn on a matching
    // command before it runs. A single `stat` when no rule is set. The policy
    // management verbs are exempt so a bad rule can never lock you out of fixing it.
    if sub != "zguard" && sub != "zpolicy" && superset::guard::active() {
        match superset::guard::check(sub, args) {
            superset::guard::Verdict::Deny(msg) => {
                eprintln!("{msg}");
                return Ok(ExitCode::from(1));
            }
            superset::guard::Verdict::Warn(msgs) => {
                for m in &msgs {
                    eprintln!("{m}");
                }
            }
            superset::guard::Verdict::Allow => {}
        }
    }

    // AOP intercepts (ported from zshrs): if before/after/around advice is
    // registered for this command, orchestrate it. Returns Some when interception
    // handled the command (around, or before+after wrapping); None otherwise —
    // including the before-only case, whose advice has already run by then.
    if let Some(result) = superset::intercepts::maybe_intercept(sub, args) {
        return result;
    }

    // Plugin verb overrides (`git znative`): a native plugin may REPLACE an
    // existing verb, in which case its handler runs here instead of the built-in
    // implementation — and calls back through `dispatch_verb` when it wants the
    // original. The check is one failed `stat` on `$ZVCS_HOME/pkg/overrides.tsv`
    // for anyone who has installed no overriding plugin, which is why the table
    // is deleted rather than written empty when there are none.
    if sub != "znative" {
        if let Some(result) = crate::plugin_host::try_override(sub, args) {
            return result;
        }
    }

    // The repository half of `do_git_config_sequence()`. `run_builtin()`
    // (git.c:479-491) runs `setup_git_directory()` and then `check_pager_config()`
    // — which is `read_early_config()`, the whole system→XDG→user→repo→worktree
    // sequence — *before* it calls the builtin's own `fn`. So a `.git/config` that
    // will not parse refuses the command in the dispatcher, ahead of its
    // parse-options usage error, ahead of `-h`, and ahead of the work-tree gate
    // below. That ordering is the whole of defect (2): `git merge-index` with a
    // malformed config must die at 128 rather than print its usage at 129, and
    // `cmd_merge_index()` (builtin/merge-index.c:81-131) contains no config call
    // at all — the read is entirely the dispatcher's.
    //
    // The global scopes were already checked before any argument was looked at
    // (see `run_command` in `lib.rs`); this is only the two files that need a
    // repository to name.
    //
    // `hash-object` has no setup flag in `commands[]` (git.c:588): `run_builtin()`
    // neither sets up the repository nor reads the pager config, and
    // `cmd_hash_object()` runs `parse_options()` before its own setup and
    // `repo_config()` (builtin/hash-object.c:99-115). An option it refuses is
    // therefore 129 ahead of every configuration diagnostic. `--help` first is
    // still `handle_builtin()`'s rewrite below, and a lone
    // `--git-completion-helper[-all]` is answered inside that same
    // `parse_options()` call (parse-options.c:1057-1060), so it is too.
    if sub == "hash-object" && args.first().is_none_or(|a| a != "--help") {
        if let Some(result) = crate::gitcomp::answer(sub, args) {
            return result;
        }
        if let Some(code) = porcelain::hash_object_options_refused(args) {
            return Ok(code);
        }
    }
    if let Some(code) = run_setup_gate(sub, args) {
        return Ok(code);
    }
    // `init` reads the configuration of the repository it is about to create, not the one
    // the cwd happens to sit in, and only after it has entered (and created) its operand
    // directory: `porcelain::init` runs these gates itself, see [`init_config_gate`].
    if !matches!(sub, "init" | "init-db") {
        if let Some(code) = config_file_gate(sub, args) {
            return Ok(code);
        }
        if let Some(code) = repository_format_gate(sub, args) {
            return Ok(code);
        }
        if let Some(code) = gentle_format_gate(sub, args) {
            return Ok(code);
        }
    }

    // `handle_builtin()` (git.c): `git <cmd> --help` is rewritten to
    // `git help <cmd>`, which opens the manual page. Only the *first* argument
    // counts — `git log --oneline --help` stays with `log`, where parse-options
    // treats it as `-h`. Every command reached this way used to answer with its
    // own "unknown option" instead of documentation.
    if args.first().is_some_and(|a| a == "--help") && !sub.starts_with('z') {
        let mut help_args: Vec<String> = vec![sub.to_string()];
        help_args.extend(args[1..].iter().cloned());
        return porcelain::help(&help_args);
    }

    // Every z-verb answers `-h`/`--help` with a one-line usage, uniformly and
    // before dispatch. `z_usage` returns `None` for anything that is not a known
    // z-verb, so this never intercepts a porcelain command's own `-h`.
    if sub.starts_with('z') && args.iter().any(|a| a == "-h" || a == "--help") {
        if let Some(usage) = z_usage(sub) {
            println!("{usage}");
            return Ok(ExitCode::SUCCESS);
        }
    }

    // git.c:499-500, `run_builtin()`:
    //
    //     if (!help && p->option & NEED_WORK_TREE)
    //             setup_work_tree(the_repository);
    //
    // The gate is the dispatcher's, not the builtin's, which is why it precedes
    // everything a `NEED_WORK_TREE` command would otherwise say — its usage error,
    // its "nothing to commit", its "Already up to date." A lone `-h` (or
    // `--help-all`) skips it, since git.c:474-477 demotes that to a gentle setup so
    // `git <cmd> -h` answers outside a repository too.
    //
    // Only a repository that was found but has no work tree refuses here: when
    // there is none at all, git's `RUN_SETUP` has already died with "not a git
    // repository", which each command still reports for itself.
    // `setup_git_directory_gently()`'s `core.bare` + `core.worktree` warning
    // (setup.c:1144-1149). It belongs to setup, so it precedes everything the
    // builtin says — its usage, its `-h`, the work-tree gate below — and it is
    // placed after the `--help` rewrite because `cmd_help()` runs its own setup.
    let rev_parse_before_setup =
        rev_parse_before_setup_mode(sub, args);
    if !SETUP_FREE_VERBS.contains(&sub)
        && !SUPERSET_VERBS.contains(&sub)
        && !rev_parse_before_setup
    {
        crate::config::check_bare_and_worktree()?;
    }

    let help_only = args.len() == 1 && (args[0] == "-h" || args[0] == "--help-all");
    if !help_only && NEED_WORK_TREE.contains(&sub) {
        setup_work_tree()?;
    }
    // `warn_on_auto_comment_char = true;` ahead of the first repository config
    // read in `cmd_commit()`, `cmd_merge()` and `cmd_rebase()` (after their
    // `show_usage_with_options_if_asked()`), and in `cmd_revert()` and
    // `cmd_cherry_pick()` (before any option is parsed, so `-h` warns too):
    // builtin/commit.c:1800-1804, builtin/merge.c:1380-1385,
    // builtin/rebase.c:1252-1260, builtin/revert.c:289-291, :309-311.
    if crate::comment_char_config::warns_on_auto_comment_char(sub)
        && !(help_only && matches!(sub, "commit" | "merge" | "rebase"))
    {
        if let Ok(repo) = crate::setup::discover() {
            crate::comment_char_config::check_auto_comment_char_config(&repo);
        }
    }

    // `prepare_repo_settings()` (repo-settings.c:30) — the per-repository settings
    // block git resolves before the command runs. It is a *gate* here because the
    // keys it reads are read through `repo_config_get_bool`/`_ulong`, which die on
    // a value they cannot parse, and it runs early enough that nothing else is
    // printed first. See `crate::repo_settings` for what is honored and what is
    // only validated.
    //
    // `rev-parse --parseopt` / `--sq-quote` are the one documented mode of a
    // listed verb that runs without repository setup at all (builtin/rev-parse.c
    // handles both before `setup_git_directory()`), so they skip the gate the way
    // git skips the settings block for them.
    let rev_parse_no_setup = rev_parse_before_setup_mode(sub, args);
    // Each gate has its own answer to "does `-h` come first?", and the two do not
    // agree — see [`HELP_BEFORE_CONFIG_VERBS`] and [`SETTINGS_BEFORE_HELP_VERBS`].
    // `cmd_sparse_checkout()` runs its top-level `parse_options()` before both
    // `git_config(git_default_config)` and `prepare_repo_settings()`
    // (builtin/sparse-checkout.c:938-944), so a missing or unknown subcommand, or
    // any option ahead of it, is a 129 usage error no config value can pre-empt.
    // `cmd_var()` checks `argc != 2` and answers with `usage()` before it reads
    // any configuration, and `-l` lists the configuration before anything
    // validates it (builtin/var.c:225-234); see `porcelain::var`.
    // `cmd_rerere()` parses its options and then walks the configuration itself with
    // `git_xmerge_config` (builtin/rerere.c:67-69), so the dispatcher's own walk would
    // be a second one and every diagnostic would come out twice.
    let parse_before_config = (sub == "sparse-checkout"
        && crate::porcelain::sparse_checkout_top_level_refused(args))
        || (sub == "var" && (args.len() != 1 || args[0] == "-l"))
        || sub == "rerere"
        // `cmd_history_*()` parse options and count operands ahead of
        // `repo_config(git_default_config)`; `porcelain::history` keeps that order.
        || sub == "history"
        // `cmd_backfill()` parses its options and revisions, then reads
        // `git_default_config`, the sparse patterns and the settings block, in that order;
        // `porcelain::backfill` keeps it itself.
        || sub == "backfill"
        // `cmd_last_modified()` parses its options, then reads `git_default_config`; the settings
        // block waits for the first revision. `porcelain::last_modified` keeps that order.
        || sub == "last-modified"
        // `cmd_unpack_file()` resolves its operand, so it reports a usage error or an
        // unknown name, ahead of `repo_config(git_default_config)`
        // (builtin/unpack-file.c); `porcelain::unpack_file` keeps that order.
        || sub == "unpack-file"
        // `cmd_hook_run()` reads `git_default_config` after its `parse_options()` and the
        // missing-event usage error (builtin/hook.c:171), and `cmd_hook()` and `hook list` never
        // do; `porcelain::hook` validates it itself at that point.
        || sub == "hook"
        // `cmd_init_db()` reads configuration last — after its options, its operand
        // directory and the format checks — and from the repository it creates; see
        // [`init_config_gate`].
        || matches!(sub, "init" | "init-db");
    // `cmd_mv()` runs `git_default_config` first but reaches `prepare_repo_settings()` at
    // its `repo_read_index()`, after the option parse and the operand-count usage error;
    // `porcelain::mv` keeps that order itself.
    let parse_before_settings = sub == "mv"
        // `cmd_cat_file()` likewise: `parse_options()` first, then the settings block; `porcelain::cat_file`
        // loads it itself at that point.
        || sub == "cat-file"
        // `cmd_prune_packed()` parses its options and refuses a stray operand ahead of
        // `prune_packed_objects()`, which is where the settings block is first prepared;
        // `porcelain::prune_packed` loads it itself at that point.
        || sub == "prune-packed"
        // `cmd_worktree()`'s top-level `parse_options()` refuses a missing or unknown
        // subcommand and any option ahead of it before a subcommand reads the settings.
        || (sub == "worktree" && crate::porcelain::worktree_top_level_refused(args));
    let reflog_no_settings = sub == "reflog" && !reflog_reads_settings(args);
    let settings_help_skip =
        (help_only && !SETTINGS_BEFORE_HELP_VERBS.contains(&sub))
            || parse_before_config
            || parse_before_settings
            || reflog_no_settings;
    let config_help_skip =
        (help_only && HELP_BEFORE_CONFIG_VERBS.contains(&sub)) || parse_before_config;
    let in_repo_settings =
        !settings_help_skip && !rev_parse_no_setup && REPO_SETTINGS_VERBS.contains(&sub)
            && !SETTINGS_ON_FIRST_OBJECT_VERBS.contains(&sub);
    // `git_default_config()`'s own two keys (`crate::default_config`) are checked
    // while the config is *parsed*, so they refuse a much wider set of commands
    // than the settings block does — `branch` and `hash-object` die for them and
    // not for `core.packedGitLimit`.
    let in_default_config = !config_help_skip
        && (REPO_SETTINGS_VERBS.contains(&sub) || DEFAULT_CONFIG_EXTRA_VERBS.contains(&sub))
        && !SETTINGS_ONLY_VERBS.contains(&sub)
        && !rev_parse_no_setup;
    let in_parallel_checkout = !help_only && updates_worktree(sub, args);
    if in_repo_settings || in_default_config || in_parallel_checkout {
        // A builtin whose `commands[]` entry carries no setup flag (`clone`, `verify-pack`)
        // never opens the repository the working directory sits in, so its
        // `repo_config()` sees system, global and command-line values only.
        let found = if SETUP_FREE_VERBS.contains(&sub) { None } else { crate::setup::discover().ok() };
        if let Some(repo) = found {
            // Settings block first, because that is the order the two diagnostics
            // come out of stock git for a command that reaches both: with
            // `-c core.createObject=bogus -c core.packedGitLimit=bogus`, git 2.55.0's
            // `status` reports `core.packedgitlimit`. The settings block is read by
            // targeted `repo_config_get_*` lookups that skip the default callback,
            // and `read_index()` asks for it before the command gets as far as
            // calling `git_config()`. A verb that calls `git_config()` itself
            // before `prepare_repo_settings()` takes the opposite order — see
            // [`CONFIG_BEFORE_SETTINGS_VERBS`].
            let settings_first = !CONFIG_BEFORE_SETTINGS_VERBS.contains(&sub);
            let load_settings =
                || crate::repo_settings::RepoSettings::load(&repo).map_err(crate::fatal::die);
            if in_repo_settings && settings_first {
                load_settings()?;
            }
            if in_default_config {
                // `porcelain::diff` reads `diff.submodule` for itself and prints
                // git's unknown-format warning at that point, so the gate must
                // not print a second one. Claiming it here leaves that verb with
                // exactly the one warning git emits; every other verb has no
                // second reader and takes the gate's.
                // See `crate::diff_config::claim_submodule_warning`.
                if sub == "diff" {
                    crate::diff_config::claim_submodule_warning();
                }
                let outcome = match config_callback(sub, args) {
                    ConfigCallback::Default => {
                        crate::default_config::validate(&repo).map(|_| ())
                    }
                    ConfigCallback::Color => crate::diff_config::validate_color(&repo),
                    ConfigCallback::DiffBasic => crate::diff_config::validate_basic(&repo),
                    ConfigCallback::DiffUi => crate::diff_config::validate_ui(&repo),
                    ConfigCallback::Stash => crate::cmd_config::validate_stash(&repo),
                    ConfigCallback::StashShow => crate::cmd_config::validate_stash(&repo)
                        .and_then(|()| crate::diff_config::validate_ui(&repo)),
                    ConfigCallback::Log => crate::log_config::validate_log(&repo),
                    // Two callbacks. `cmd_stash` installs `git_stash_config`, which
                    // ends in `git_diff_basic_config`, in the parent
                    // (builtin/stash.c:2484 -> :997), so a key *that*
                    // callback reads dies there like any other fatal. Everything
                    // else `git_log_config` reads is refused by the `git log` child
                    // `list_stash()` spawns (builtin/stash.c:969-975), and since 2.56
                    // `cmd_stash` returns a non-negative `fn()` status as it is
                    // (builtin/stash.c:2498-2510) — the child's `die()` 128, where
                    // 2.55's `!!fn(...)` made it 1. Measured on 2.56.0:
                    // `-c color.ui=bogus stash list` and `-c diff.renameLimit=bogus
                    // stash list` both exit 128.
                    // The child's half is owed only when there *is* a child.
                    // `list_stash()` returns before spawning anything when the
                    // stash ref is absent:
                    //
                    //     if (!refs_ref_exists(get_main_ref_store(the_repository), ref_stash))
                    //             return 0;
                    //
                    // (builtin/stash.c:963-964), so `git -c color.ui=bogus stash
                    // list` is silent at 0 with an empty stash and the fatal at 128
                    // with an entry. The parent's `git_stash_config` runs either way.
                    ConfigCallback::StashList => match crate::cmd_config::validate_stash(&repo) {
                        Err(rejection) => Err(rejection),
                        Ok(()) if !stash_ref_exists(&repo) => Ok(()),
                        Ok(()) => match crate::log_config::validate_log(&repo) {
                            Ok(()) => Ok(()),
                            Err(rejection) => {
                                let fatal = rejection.into_fatal();
                                if !fatal.is_empty() {
                                    eprintln!("fatal: {fatal}");
                                }
                                return Err(anyhow::Error::new(crate::fatal::Silent(
                                    crate::fatal::EXIT_FATAL,
                                )));
                            }
                        },
                    },
                    ConfigCallback::Format => crate::log_config::validate_format(&repo),
                    ConfigCallback::Status => crate::status_config::validate_status(&repo),
                    ConfigCallback::Commit => crate::status_config::validate_commit(&repo),
                    ConfigCallback::Checkout => crate::cmd_config::validate_checkout(&repo),
                    ConfigCallback::Reset => crate::cmd_config::validate_reset(&repo),
                    ConfigCallback::Grep => crate::cmd_config::validate_grep(&repo),
                    ConfigCallback::Blame => crate::cmd_config::validate_blame(&repo),
                    ConfigCallback::Fetch => crate::cmd_config::validate_fetch(&repo),
                    ConfigCallback::Repack => crate::cmd_config::validate_repack(&repo),
                    ConfigCallback::Gc => crate::cmd_config::validate_gc(&repo),
                    ConfigCallback::MergeRecursive => {
                        crate::cmd_config::validate_merge_recursive(&repo)
                    }
                    ConfigCallback::Merge => crate::cmd_config::validate_merge(&repo),
                    ConfigCallback::Branch => crate::cmd_config::validate_branch(&repo),
                    ConfigCallback::Tag => crate::cmd_config::validate_tag(&repo),
                    ConfigCallback::Pull => crate::cmd_config::validate_pull(&repo),
                    ConfigCallback::Push => crate::cmd_config::validate_push(&repo),
                    ConfigCallback::FmtMergeMsg => {
                        crate::cmd_config::validate_fmt_merge_msg(&repo)
                    }
                    ConfigCallback::ReflogExpire => crate::cmd_config::validate_reflog_expire_chain(&repo),
                    ConfigCallback::Ident => crate::default_config::validate_ident(&repo),
                    ConfigCallback::Verb => Ok(()),
                };
                if let Err(rejection) = outcome {
                    return Err(rejection.into_error());
                }
                // `repo_init_revisions()`'s own pass, which runs after the
                // command's callback has finished.
                // `reflog` is `git log -g` when it shows: `cmd_log_reflog()` runs the same
                // `repo_init_revisions()`, the other subcommands never do.
                let reflog_shows = sub == "reflog" && config_callback(sub, args) == ConfigCallback::Log;
                if GREP_REVISION_VERBS.contains(&sub) || reflog_shows {
                    if let Err(rejection) = crate::cmd_config::validate_grep_only(&repo) {
                        return Err(rejection.into_error());
                    }
                }
            }
            if in_repo_settings && !settings_first {
                load_settings()?;
            }
            // `check_updates()` reads the parallel-checkout pair after the config
            // has been parsed, so it reports last of the three.
            if in_parallel_checkout {
                if let Err(msg) = crate::worktree::parallel_checkout_configs(&repo) {
                    return Err(crate::fatal::die(msg));
                }
            }
        } else if in_default_config && runs_config_without_repository(sub, args) {
            // No repository: a `RUN_SETUP_GENTLY` or setup-free builtin still
            // runs `repo_config(the_repository, <callback>, …)`, which with no
            // git directory walks the system and global files and the command
            // line (config.c:1570-1602) — so a refused value dies here exactly
            // as it does inside a repository.
            let values = crate::config::walk_config_gently(None);
            let outcome = match config_callback(sub, args) {
                ConfigCallback::DiffUi => crate::diff_config::validate_ui_values(values),
                ConfigCallback::Stash => crate::cmd_config::validate_stash_values(values),
                ConfigCallback::Grep => crate::cmd_config::validate_grep_values(values),
                _ => crate::default_config::validate_values(values).map(|_| ()),
            };
            if let Err(rejection) = outcome {
                return Err(rejection.into_error());
            }
        }
    }

    // `git <builtin> --git-completion-helper[-all]`. In git it is answered inside
    // the builtin's `parse_options()` (parse-options.c:1052-1059), so everything
    // `run_builtin()` does first — repository setup, the config read, the
    // work-tree gate — has already happened above; nothing after this point, the
    // write lane included, is reached.
    if let Some(result) = crate::gitcomp::answer(sub, args) {
        return result;
    }

    // Lock-contention → queue. For an index-mutating verb, try to take the repo's
    // write lane WITHOUT blocking: if it is already held, submit this command as a
    // job (it will run on the daemon's fair FIFO) and return its number instead of
    // waiting. If the lane is free we hold it here for the whole command (the
    // command's own inner `acquire` is a reentrant no-op). `ZVCS_QUEUED` marks a
    // job's own re-run so it BLOCKS on the lock rather than re-queueing (loop guard).
    //
    // With no daemon there is no queue to defer to, so `try_acquire` falls back to
    // the lane FILE and still answers `Held`. That guard is what makes the command
    // safe: the index write is a read-modify-write, and two unserialized writers
    // each write back their own copy of the base index — the loser's change is gone
    // and both exit 0. `NoDaemon` now means the strictly weaker "not even a lane
    // file is possible here", which is the only case that still runs unserialized.
    // `-h`/`--help` never writes the index, so a contended repo must not turn a
    // help request into a queued job with empty output.
    let is_help = args.iter().any(|a| a == "-h" || a == "--help");
    // Interactive hunk selection (`add -p`, `reset -p`, `checkout -p`,
    // `restore -p`, `commit -p`/`-i`) writes nothing itself: it renders hunks,
    // waits on the user, and hands each accepted selection to a `git apply`
    // CHILD, which takes the lane for the microseconds it needs. Holding the
    // lane in the parent would (a) block every other zvcs writer for as long as
    // the user reads, and (b) deadlock the child, which would find the lane busy
    // and queue itself as a job instead of applying. Same reasoning as `-h`: the
    // verb is in `LOCK_VERBS` for its non-interactive form only.
    let is_interactive_patch = matches!(
        sub,
        "add" | "stage" | "reset" | "checkout" | "restore" | "commit" | "stash"
    ) && args.iter().any(|a| {
        a == "-p"
            || a == "--patch"
            // `-i`/`--interactive` only reaches the hunk selector from `add` and
            // `commit`; SHORT `-i` is `--include` for `commit` and unrelated for
            // `am`, so only `add`/`stage` may spell it that way. `commit
            // --interactive` was missing here while `commit.rs` already skipped its
            // own lock for it, so dispatch held the lane across the selector — the
            // exact position the `commit -p` fix was meant to vacate.
            || (matches!(sub, "add" | "stage") && (a == "-i" || a == "--interactive"))
            || (sub == "commit" && a == "--interactive")
    });
    let is_lock_verb = LOCK_VERBS.contains(&sub) && !is_help && !is_interactive_patch;
    let queued_rerun = std::env::var_os("ZVCS_QUEUED").is_some();
    crate::lock::reset_state_changed();
    let _queue_guard = if is_lock_verb && !queued_rerun {
        match crate::setup::discover() {
            Ok(repo) => match crate::lock::RepoLock::try_acquire(repo.git_dir()) {
                crate::lock::TryLock::Held(g) => Some(g),
                crate::lock::TryLock::Busy { owner_resolved } if queueing_would_swallow_work() => {
                    // We are a synchronous child of another `git` process, which
                    // is blocked waiting for our EFFECT. Becoming a job here would
                    // print `queued job #N`, exit 0, and hand the parent a success
                    // it did not earn — the wrong-answer-with-success-status shape
                    // that swallowed `commit -p`'s hunks and `clone
                    // --recurse-submodules`'s submodules. Block on the lane instead
                    // and do the real work; `acquire` returns a no-op guard at once
                    // when the holder is one of our own ancestors, so the parent's
                    // own hold cannot deadlock us.
                    if !owner_resolved {
                        // …unless the coordinator cannot name the holder, in which
                        // case that ancestor check is unavailable and waiting could
                        // be waiting on our own parent, forever. Fail, loudly and
                        // non-zero: a caller that is blocked on us must not read
                        // this as success, and must not read it as a hang either.
                        eprintln!(
                            "zvcs: {sub}: repo lane is busy and the coordinator cannot name its holder \
                             (it predates the lane-owner query); refusing to defer a command another \
                             git process is waiting on. Restart it: git zdaemon restart"
                        );
                        return Ok(ExitCode::from(1));
                    }
                    Some(crate::lock::RepoLock::acquire(repo.git_dir()))
                }
                crate::lock::TryLock::Busy { .. } => {
                    return crate::superset::queue::queue_verb(sub, args)
                }
                // No coordinator AND no lane file (a mount without `flock`).
                // Nothing to hold; the command runs unserialized.
                crate::lock::TryLock::NoDaemon => None,
            },
            Err(_) => None,
        }
    } else {
        None
    };

    // The lane above only serializes zvcs writers. A FOREIGN writer (stock git,
    // an IDE, a hook) holds git's `O_EXCL` `.git/index.lock`, which the daemon
    // cannot see and the ported index writer refuses to wait on. Give that lock a
    // short budget to clear before running, so the usual millisecond overlap
    // becomes a wait rather than the error it used to be. A queued job's re-run
    // waits too — by then it owns the lane, and only a foreign holder is left.
    //
    // The wait guards ONE file: `<git-dir>/index`. A process whose index is
    // somewhere else — a commit hook, which git spawns with `GIT_INDEX_FILE` set
    // to the index the commit is being built from (`commit.c:1744`,
    // `strvec_pushf(&opt.env, "GIT_INDEX_FILE=%s", index_file)`) — writes another
    // file entirely, and `<git-dir>/index.lock` is not its lock. For `-a`/`-i`
    // that variable names `<git-dir>/index.lock` itself (builtin/commit.c:451,
    // `ret = get_lock_file_path(&index_lock)`), so waiting for it to disappear
    // would be a hook waiting out the parent that spawned it, for the whole
    // budget, before being queued as a job the parent never sees.
    if is_lock_verb {
        if let Ok(repo) = crate::setup::discover() {
            if repo.index_path() == repo.git_dir().join("index") {
                crate::lock::wait_for_foreign_index_lock(repo.git_dir());
            }
        }
    }

    // Per-process commit tally: for a commit-producing verb, capture HEAD now so we
    // can credit the running process (by ppid) after the command if HEAD advanced.
    // `.then` skips the gix probe entirely for every non-commit verb, so the hot
    // path pays nothing.
    let commit_head_before = superset::zppid::is_commit_verb(sub).then(superset::zppid::head_commit);
    let track_mutating = superset::zppid::is_mutating_verb(sub);
    // Resolving WHO ran this command costs a few process-info syscalls; start
    // them now so they run alongside the command rather than after it.
    let attribution = track_mutating.then(superset::zppid::spawn_resolve);

    let result = match sub {
        // ---- superset (novel) ----
        "zsync" => superset::zsync(args),
        "zbump" => superset::zbump(args),
        "zevents" | "ztail" => superset::zevents(args),
        "zpin" => superset::zpin(args),
        "zunpin" => superset::zunpin(args),
        "zbroadcast" => superset::zbroadcast(args),
        "zhandoff" => superset::zhandoff(args),
        "zon" => superset::zon(args),
        "zsince" => superset::zsince(args),
        "zcontend" => superset::zcontend(args),
        "zwaitfor" => superset::zwaitfor(args),
        "zgraph" => superset::zgraph(args),
        "zrewind" => superset::zrewind(args),
        "zguard" | "zpolicy" => superset::guard::zguard(args),
        "zcommands" => superset::zcommands(args),
        "znative" => superset::znative(args),
        "zintercept" => superset::zintercept(args),
        "zaudit" => superset::zaudit(args),
        "zscan" => superset::zscan(args),
        "zsigs" => superset::zsigs(args),
        "zreview" => superset::zreview(args),
        "zremote" => superset::zremote(args),
        "zrollback" => superset::zrollback(args),
        "zsched" => superset::zsched(args),
        "zdaemon" => superset::zdaemon(args),
        "zconfig" => superset::zconfig(args),
        "zrepos" => superset::zrepos(args),
        "zreindex" => superset::zreindex(args),
        "zshadow" => superset::zshadow(args),
        "zdashed" => superset::zdashed(args),
        "zjobs" => superset::zjobs(args),
        "zjob" => superset::zjob(args),
        "zcommit" => superset::zcommit(args),
        "zpush" => superset::zpush(args),
        "zsubmit" => superset::zsubmit(args),
        "zrepl" => superset::zrepl(args),
        "zbanner" => superset::zbanner(args),
        "zclaim" => superset::zclaim(args),
        "zunclaim" => superset::zunclaim(args),
        "zwho" => superset::zwho(args),
        "zstatus" => superset::zstatus(args),
        "zprecache" => superset::zprecache(args),
        "zlog" => superset::zlog(args),
        "zundo" => superset::zundo(args),
        "zsnapshot" => superset::zsnapshot(args),
        "zrestore" => superset::zrestore(args),
        "zsnapshots" => superset::zsnapshots(args),
        "zworktree" => superset::zworktree(args),
        "zstash" => superset::zstash(args),
        "zunstash" => superset::zunstash(args),
        "zstashes" => superset::zstashes(args),
        "zup" => superset::zup(args),
        "zforeach" => superset::zforeach(args),
        "zhook" => superset::zhook(args),
        "ztrigger" => superset::ztrigger(args),
        "zwatch" => superset::zwatch(args),
        "zverbs" => print_verbs(args),
        "zselectors" => superset::zselectors(args),
        "zcd" => superset::zcd(args),
        "zpwd" => superset::zpwd(args),
        "zls" => superset::zls(args),
        "zenv" => superset::zenv(args),
        "zunset" => superset::zunset(args),
        "zecho" => superset::zecho(args),
        "zdoctor" => superset::zdoctor(args),
        "zmkdir" => superset::zmkdir(args),
        "ztouch" => superset::ztouch(args),
        "zrm" => superset::zrm(args),
        "zcp" => superset::zcp(args),
        "zmv" => superset::zmv(args),
        "zcat" => superset::zcat(args),
        "zln" => superset::zln(args),
        "zheads" => superset::zheads(args),
        "zdirty" => superset::zdirty(args),
        "zbranches" => superset::zbranches(args),
        "ztags" => superset::ztags(args),
        "zremotes" => superset::zremotes(args),
        "zsize" => superset::zsize(args),
        "zage" => superset::zage(args),
        "zpull" => superset::zpull(args),
        "zattach" => superset::zattach(args),
        "zgrep" => superset::zgrep(args),
        "zahead" => superset::zahead(args),
        "zbehind" => superset::zbehind(args),
        "zunpushed" => superset::zunpushed(args),
        "zunpulled" => superset::zunpulled(args),
        "zauthors" => superset::zauthors(args),
        "zhot" => superset::zhot(args),
        "zconflicts" => superset::zconflicts(args),
        "zfetch" => superset::zfetch(args),
        "zgc" => superset::zgc(args),
        "zfsck" => superset::zfsck(args),
        "zprune" => superset::zprune(args),
        "zreset" => superset::zreset(args),
        "zabort" => superset::zabort(args),
        "zcheckout" => superset::zcheckout(args),
        "ztagall" => superset::ztagall(args),
        "zcommitall" => superset::zcommitall(args),
        "zpushall" => superset::zpushall(args),
        "zclean" => superset::zclean(args),
        "zwait" => superset::zwait(args),
        "zqueue" => superset::zqueue(args),
        "zbarrier" => superset::zbarrier(args),
        "zstale" => superset::zstale(args),
        "zlast" => superset::zlast(args),
        "zbig" => superset::zbig(args),
        "zfiles" => superset::zfiles(args),
        "zcommits" => superset::zcommits(args),
        "zpristine" => superset::zpristine(args),
        "zdivergent" => superset::zdivergent(args),
        "zorphans" => superset::zorphans(args),
        "zsessions" => superset::zsessions(args),
        "zidle" => superset::zidle(args),
        "zdashboard" => superset::zdashboard(args),
        "zppid" => superset::zppid(args),
        "zprocs" => superset::zprocs(args),
        "ztop" => superset::ztop(args),

        // ---- BEGIN generated porcelain arms (scripts/wire_dispatch.pl) ----
        "add" => porcelain::add(args),
        "am" => porcelain::am(args),
        "annotate" => porcelain::annotate(args),
        "apply" => porcelain::apply(args),
        "archimport" => porcelain::archimport(args),
        "archive" => porcelain::archive(args),
        "backfill" => porcelain::backfill(args),
        "bisect" => porcelain::bisect(args),
        "blame" => porcelain::blame(args),
        "branch" => porcelain::branch(args),
        "bugreport" => porcelain::bugreport(args),
        "bundle" => porcelain::bundle(args),
        "cat-file" => porcelain::cat_file(args),
        "check-attr" => porcelain::check_attr(args),
        "check-ignore" => porcelain::check_ignore(args),
        "check-mailmap" => porcelain::check_mailmap(args),
        "check-ref-format" => porcelain::check_ref_format(args),
        "checkout" => porcelain::checkout(args),
        "checkout--worker" => porcelain::checkout__worker(args),
        "checkout-index" => porcelain::checkout_index(args),
        "cherry" => porcelain::cherry(args),
        "cherry-pick" => porcelain::cherry_pick(args),
        "clean" => porcelain::clean(args),
        "clone" => porcelain::clone(args),
        "column" => porcelain::column(args),
        "commit" => porcelain::commit(args),
        "commit-graph" => porcelain::commit_graph(args),
        "commit-tree" => porcelain::commit_tree(args),
        "config" => porcelain::config(args),
        "count-objects" => porcelain::count_objects(args),
        "credential" => porcelain::credential(args),
        "credential-cache" => porcelain::credential_cache(args),
        "credential-cache--daemon" => porcelain::credential_cache__daemon(args),
        "credential-netrc" => porcelain::credential_netrc(args),
        "credential-osxkeychain" => porcelain::credential_osxkeychain(args),
        "credential-store" => porcelain::credential_store(args),
        "cvsexportcommit" => porcelain::cvsexportcommit(args),
        "cvsimport" => porcelain::cvsimport(args),
        "cvsserver" => porcelain::cvsserver(args),
        "daemon" => porcelain::daemon(args),
        "describe" => porcelain::describe(args),
        "diagnose" => porcelain::diagnose(args),
        "diff" => porcelain::diff(args),
        "diff-files" => porcelain::diff_files(args),
        "diff-index" => porcelain::diff_index(args),
        "diff-pairs" => porcelain::diff_pairs(args),
        "diff-tree" => porcelain::diff_tree(args),
        "difftool" => porcelain::difftool(args),
        "difftool--helper" => porcelain::difftool__helper(args),
        "fast-export" => porcelain::fast_export(args),
        "fast-import" => porcelain::fast_import(args),
        "fetch" => porcelain::fetch(args),
        "fetch-pack" => porcelain::fetch_pack(args),
        "filter-branch" => porcelain::filter_branch(args),
        "fmt-merge-msg" => porcelain::fmt_merge_msg(args),
        "for-each-ref" => porcelain::for_each_ref(args),
        "for-each-repo" => porcelain::for_each_repo(args),
        "format-patch" => porcelain::format_patch(args),
        "format-rev" => porcelain::format_rev(args),
        "fsck" => porcelain::fsck(args),
        "fsck-objects" => porcelain::fsck_objects(args),
        "fsmonitor--daemon" => porcelain::fsmonitor__daemon(args),
        "gc" => porcelain::gc(args),
        "get-tar-commit-id" => porcelain::get_tar_commit_id(args),
        "grep" => porcelain::grep(args),
        "hash-object" => porcelain::hash_object(args),
        "help" => porcelain::help(args),
        "history" => porcelain::history(args),
        "hook" => porcelain::hook(args),
        "http-backend" => porcelain::http_backend(args),
        "http-fetch" => porcelain::http_fetch(args),
        "http-push" => porcelain::http_push(args),
        "imap-send" => porcelain::imap_send(args),
        "index-pack" => porcelain::index_pack(args),
        "init" => porcelain::init(args),
        "init-db" => porcelain::init_db(args),
        "instaweb" => porcelain::instaweb(args),
        "interpret-trailers" => porcelain::interpret_trailers(args),
        "jump" => porcelain::jump(args),
        "last-modified" => porcelain::last_modified(args),
        "log" => porcelain::log(args),
        "ls-files" => porcelain::ls_files(args),
        "ls-remote" => porcelain::ls_remote(args),
        "ls-tree" => porcelain::ls_tree(args),
        "mailinfo" => porcelain::mailinfo(args),
        "mailsplit" => porcelain::mailsplit(args),
        "maintenance" => porcelain::maintenance(args),
        "merge" => porcelain::merge(args),
        "merge-base" => porcelain::merge_base(args),
        "merge-file" => porcelain::merge_file(args),
        "merge-index" => porcelain::merge_index(args),
        "merge-octopus" => porcelain::merge_octopus(args),
        "merge-one-file" => porcelain::merge_one_file(args),
        "merge-ours" => porcelain::merge_ours(args),
        "merge-recursive" => porcelain::merge_recursive(args),
        "merge-recursive-ours" => porcelain::merge_recursive_ours(args),
        "merge-recursive-theirs" => porcelain::merge_recursive_theirs(args),
        "merge-resolve" => porcelain::merge_resolve(args),
        "merge-subtree" => porcelain::merge_subtree(args),
        "merge-tree" => porcelain::merge_tree(args),
        "mergetool" => porcelain::mergetool(args),
        "mktag" => porcelain::mktag(args),
        "mktree" => porcelain::mktree(args),
        "multi-pack-index" => porcelain::multi_pack_index(args),
        "mv" => porcelain::mv(args),
        "name-rev" => porcelain::name_rev(args),
        "notes" => porcelain::notes(args),
        "p4" => porcelain::p4(args),
        "pack-objects" => porcelain::pack_objects(args),
        "pack-redundant" => porcelain::pack_redundant(args),
        "pack-refs" => porcelain::pack_refs(args),
        "patch-id" => porcelain::patch_id(args),
        "pickaxe" => porcelain::pickaxe(args),
        "prune" => porcelain::prune(args),
        "prune-packed" => porcelain::prune_packed(args),
        "pull" => porcelain::pull(args),
        "push" => porcelain::push(args),
        "quiltimport" => porcelain::quiltimport(args),
        "range-diff" => porcelain::range_diff(args),
        "read-tree" => porcelain::read_tree(args),
        "rebase" => porcelain::rebase(args),
        "receive-pack" => porcelain::receive_pack(args),
        "reflog" => porcelain::reflog(args),
        "refs" => porcelain::refs(args),
        "remote" => porcelain::remote(args),
        "remote-ext" => porcelain::remote_ext(args),
        "remote-fd" => porcelain::remote_fd(args),
        "remote-ftp" => porcelain::remote_ftp(args),
        "remote-ftps" => porcelain::remote_ftps(args),
        "remote-http" => porcelain::remote_http(args),
        "remote-https" => porcelain::remote_https(args),
        "repack" => porcelain::repack(args),
        "replace" => porcelain::replace(args),
        "replay" => porcelain::replay(args),
        "repo" => porcelain::repo(args),
        "request-pull" => porcelain::request_pull(args),
        "rerere" => porcelain::rerere(args),
        "reset" => porcelain::reset(args),
        "restore" => porcelain::restore(args),
        "rev-list" => porcelain::rev_list(args),
        "rev-parse" => porcelain::rev_parse(args),
        "revert" => porcelain::revert(args),
        "rm" => porcelain::rm(args),
        "send-email" => porcelain::send_email(args),
        "send-pack" => porcelain::send_pack(args),
        "sh-i18n--envsubst" => porcelain::sh_i18n__envsubst(args),
        "shell" => porcelain::shell(args),
        "shortlog" => porcelain::shortlog(args),
        "show" => porcelain::show(args),
        "show-branch" => porcelain::show_branch(args),
        "show-index" => porcelain::show_index(args),
        "show-ref" => porcelain::show_ref(args),
        "sparse-checkout" => porcelain::sparse_checkout(args),
        "stage" => porcelain::stage(args),
        "stash" => porcelain::stash(args),
        "status" => porcelain::status(args),
        "stripspace" => porcelain::stripspace(args),
        "submodule" => porcelain::submodule(args),
        "submodule--helper" => porcelain::submodule__helper(args),
        "subtree" => porcelain::subtree(args),
        "switch" => porcelain::switch(args),
        "symbolic-ref" => porcelain::symbolic_ref(args),
        "tag" => porcelain::tag(args),
        "unpack-file" => porcelain::unpack_file(args),
        "unpack-objects" => porcelain::unpack_objects(args),
        "update-index" => porcelain::update_index(args),
        "update-ref" => porcelain::update_ref(args),
        "update-server-info" => porcelain::update_server_info(args),
        "upload-archive" => porcelain::upload_archive(args),
        "upload-archive--writer" => porcelain::upload_archive__writer(args),
        "upload-pack" => porcelain::upload_pack(args),
        "url-parse" => porcelain::url_parse(args),
        "var" => porcelain::var(args),
        "verify-commit" => porcelain::verify_commit(args),
        "verify-pack" => porcelain::verify_pack(args),
        "verify-tag" => porcelain::verify_tag(args),
        "version" => porcelain::version(args),
        "web--browse" => porcelain::web__browse(args),
        "whatchanged" => porcelain::whatchanged(args),
        "worktree" => porcelain::worktree(args),
        "write-tree" => porcelain::write_tree(args),
        // ---- END generated porcelain arms ----

        // An unrecognized verb: a typo or a name this engine has no command for.
        // The CLI never reaches here (it routes unknowns through the external
        // `git-<verb>` / autocorrect path in lib.rs); direct callers like `zrepl`
        // do, so give git's own honest wording rather than implying the verb is a
        // real command merely awaiting a port.
        _ => anyhow::bail!("is not a git command. See 'git --help'."),
    };

    // Per-process activity: for a mutating verb, credit the running process (commit
    // tally on a real HEAD advance, per-verb count otherwise). `commit_head_before`
    // is Some only for commit verbs, so it drives the effective-commit path.
    if track_mutating {
        superset::zppid::note_mutating(sub, commit_head_before.flatten(), attribution);
    }

    // Lock contention → queue, the second half of the rule the pre-flight gate
    // above starts. If the command still failed on a lockfile it could not take
    // (a foreign holder that outlasted the wait), submit it as a job instead of
    // reporting gitoxide's "could not be obtained immediately" — the daemon runs
    // it on the repo's fair FIFO once the lane is free.
    //
    // `ZVCS_QUEUED` marks a job's own re-run: it must NOT re-queue itself, or a
    // permanently stuck lock would spawn jobs forever. There the error stands and
    // the ledger records the failure.
    //
    // Nor does a command that already changed the repository: its re-run would start
    // from the half-finished state (`crate::lock::mark_state_changed`).
    let may_queue = is_lock_verb && !queued_rerun && !crate::lock::state_changed();
    match result {
        // A child another git process is waiting on never becomes a job: the parent would
        // read the job's 0 as the child's answer. It fails as git's child does.
        Err(err)
            if may_queue && crate::lock::is_lock_contention(&err) && !queueing_would_swallow_work() =>
        {
            eprintln!("zvcs: {sub}: index is locked by another writer — queueing");
            superset::queue::queue_verb(sub, args)
        }
        // A ref race takes no lockfile at all: both writers wrote cleanly and this
        // one lost the compare-and-swap on the ref's expected value. Re-running
        // after the winner lands is what fixes it, so it queues like a lock
        // conflict rather than dropping the command.
        Err(err) if may_queue && crate::lock::is_ref_race(&err) && !queueing_would_swallow_work() => {
            eprintln!("zvcs: {sub}: ref moved under another writer — queueing");
            superset::queue::queue_verb(sub, args)
        }
        other => other,
    }
}
