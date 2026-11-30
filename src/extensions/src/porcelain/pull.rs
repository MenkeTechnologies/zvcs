//! `git pull` — fetch the configured (or named) remote, then integrate the
//! fetched upstream into the current branch.
//!
//! `pull` is `fetch` followed by an integration step. The fetch is delegated to
//! the ported [`fetch`](super::fetch), so its option surface is available to
//! `pull` verbatim: `--all`, `-f`/`--force`, `-t`/`--tags`, `-p`/`--prune`,
//! `--depth`/`--deepen`/`--unshallow`, `--shallow-since`/`--shallow-exclude`,
//! `-q`/`-v`, `--progress`/`--no-progress`, `--dry-run`, `-a`/`--append`,
//! `--show-forced-updates`/`--no-show-forced-updates`,
//! `-k`/`--keep`, `--recurse-submodules`, `-j`/`--jobs`, `--upload-pack`,
//! `-o`/`--server-option`, `--refmap`, `-4`/`--ipv4`, `-6`/`--ipv6`,
//! `--negotiation-restrict`/`--negotiation-tip`/`--negotiation-include`, and the
//! `From …` per-ref summary git prints to stderr.
//!
//! The integration step is the ported [`merge`](super::merge) by default, or the
//! ported [`rebase`](super::rebase) when a rebase is requested. The rebase is
//! selected the way git's `config_get_rebase()` selects it: a CLI
//! `--rebase[=<value>]`/`-r`/`--no-rebase` wins, else `branch.<name>.rebase`,
//! else `pull.rebase`; `<value>` is `true`/`false`/`merges`/`interactive`
//! (`preserve` is refused as git refuses it). A rebase forwards its compatible
//! knobs to `rebase` — `-s`/`--strategy`, `-X`/`--strategy-option`, `--signoff`,
//! `--autostash` (and `pull.autoStash`/`rebase.autoStash`), `--rebase-merges` (from
//! `--rebase=merges`), `--stat`/`--no-stat`/`-n` — and rebases the current branch
//! onto the fetched upstream. A rebase whose upstream is already a descendant of
//! `HEAD` would replay nothing, so — as git's `can_ff`/`ran_ff` do — the merge runs
//! with a forced `--ff-only` instead and the rebase never starts.
//!
//! Supported invocation forms:
//!   * `git pull`                  — use the current branch's configured upstream.
//!   * `git pull <remote>`         — fetch `<remote>`, merge the configured upstream branch.
//!   * `git pull <remote> <ref>…`  — fetch `<remote>`, integrate what the fetch
//!     marked for-merge in `FETCH_HEAD` (`get_merge_heads()`). A `<ref>` that
//!     lands nowhere under `refs/remotes/` — a tag, a `refs/pull/…` head,
//!     anything outside the remote's refspec — integrates just the same, and
//!     several of them become an octopus.
//!
//! Every `--no-` spelling of a forwarded fetch option (`--no-tags`,
//! `--no-prune`, `--no-force`, `--no-all`, `--no-keep`, …) is accepted and
//! handed to the fetch: git declares them `OPT_PASSTHRU`/`OPT_BOOL` and
//! `recreate_opt()` passes on whichever spelling it saw.
//!
//! The integration step is handed a literal `FETCH_HEAD`, as `run_merge()` does,
//! so the merge re-reads the file and sees every for-merge head: one is an
//! ordinary merge, several are an octopus, and each is named the way the fetch
//! described it (`Merge branch 'main' of <url>`).
//!
//! Gates that sit outside the integration step, all from `cmd_pull()`:
//!   * An unmerged index or a `MERGE_HEAD` left over from an unfinished merge
//!     stops the pull before the fetch (`die_resolve_conflict()` /
//!     `die_conclude_merge()`), exit 128.
//!   * Diverged branches with neither an `--ff…` flag nor `pull.ff`, and no
//!     rebase policy from the command line or config, are refused with the
//!     `advice.diverging` block and `fatal: Need to specify how to reconcile
//!     divergent branches.` — git does not pick an integration strategy on its
//!     own, and neither does this.
//!   * Several merge heads cannot be rebased onto or fast-forwarded to
//!     (`Cannot rebase onto multiple branches.` / `Cannot fast-forward to
//!     multiple branches.`), and cannot start a branch (`Cannot merge multiple
//!     branches into empty head.`).
//!   * When rebasing without `--autostash`, `require_clean_work_tree()` runs
//!     *before* the fetch, so a dirty tree ends the pull with
//!     `error: cannot pull with rebase: You have unstaged changes.` and exit
//!     128 — no network traffic, no tracking refs moved.
//!   * An unborn `HEAD` is `pull_into_void()`: the fetched head is checked out
//!     over the empty tree and becomes the branch's first commit, with an
//!     `initial pull` reflog entry. This is the
//!     `git init && git remote add && git pull` path.
//!
//! Fast-forward policy (merge path only): `pull.ff` (`true`/`false`/`only`) is
//! the default, overriding `merge.ff` for `pull` as git's `config_get_ff()`
//! does; a CLI `--ff`/`--no-ff`/`--ff-only` overrides both, and when neither is
//! set the decision falls through to `merge.ff` inside [`merge`](super::merge).
//!
//! `run_merge()`/`run_rebase()` also forward the accumulated `-q`/`-v`
//! verbosity (git's `argv_push_verbosity()`), so `pull --quiet` silences the
//! integration step's `Updating …`/`Fast-forward`/diffstat block and not just
//! the fetch. `--squash`/`--no-squash` and `--allow-unrelated-histories` are
//! `run_merge()` passthroughs the merge port implements, so they are forwarded
//! on the merge path and — as git does — rejected on the rebase path.
//!
//! `--[no-]commit`, `--[no-]edit`, `--[no-]log[=<n>]` and `--cleanup=<mode>` are
//! `run_merge()` passthroughs too, forwarded as given; the merge port implements
//! all four. git pushes none of them onto the rebase command line and does not
//! reject them there either, so neither does this.
//!
//! `-s`/`--strategy`, `-X`/`--strategy-option` and `--signoff` are forwarded on
//! the *merge* path as well as the rebase one, exactly as `run_merge()` pushes
//! them (builtin/pull.c:541-558); whatever `merge` itself does not implement is
//! refused there, so there is one refusal site rather than two.
//! `--gpg-sign`/`-S` and `--[no-]verify-signatures` are likewise forwarded — the
//! merge port implements both over `crate::gitsig`.
//!
//! `--rebase=interactive` reaches `git rebase` as `--interactive`, exactly as
//! `run_rebase()` pushes it (builtin/pull.c:888-889): the todo list belongs to
//! the rebase, not to pull. `--set-upstream` is forwarded to the fetch, which is
//! where `run_fetch()` pushes it and where the ported fetch implements it.
//!
//! Option *errors* are `parse-options`': an unknown option prints
//! `error: unknown option \`<name>'` and the whole usage block on stderr and
//! exits 129, and a value-taking option with nothing after it prints
//! `error: option \`<name>' requires a value` alone, also 129. Only `-h` writes
//! the usage to stdout, at exit 0.
//!
//! `--autostash` is forwarded to whichever integration step runs — `run_merge()`
//! and `run_rebase()` both push it — so a dirty tree is stashed and restored on
//! either path.
//!
//! The diffstat selectors `-n`, `--stat`/`--no-stat`, `--summary`/`--no-summary`
//! and `--compact-summary`/`--no-compact-summary` are git's `OPT_PASSTHRU`
//! `opt_diffstat` — a single slot, so the last one wins, and the flag git
//! reconstructed from it is handed verbatim to the integration step
//! (`run_merge()`/`run_rebase()` both push `opt_diffstat`). `git rebase` has no
//! `--summary` or `--compact-summary`, so those combined with `--rebase` fail in
//! the rebase step exactly as they do for git.

use anyhow::Result;
use std::process::ExitCode;


use super::{Arg, LongOpt};

/// The short half of `pull_options[]`: `-s`, `-X` and `-o` take a value, `-r`, `-S`
/// and `-j` carry `PARSE_OPT_OPTARG` and only ever an attached one.
const SHORT_OPTS: crate::parseopt::Shorts<'static> = crate::parseopt::Shorts {
    flags: "vqnatpk46h",
    values: "sXo",
    optargs: "rSj",
    number: false,
};

/// `cmd_pull()`'s `struct option pull_options[]` (builtin/pull.c), in table order,
/// as [`super::resolve_long_aliased`] reads it.
///
/// `--ff-only`, `--unshallow` and `--refmap` carry `PARSE_OPT_NONEG` and so have no
/// `--no-` spelling; `-4`/`-6` are `OPT_PASSTHRU`s with only `PARSE_OPT_NOARG`, so
/// they do.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "verbose",                     neg: true,  arg: Arg::None },
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "progress",                    neg: true,  arg: Arg::None },
    LongOpt { name: "recurse-submodules",          neg: true,  arg: Arg::Optional },
    LongOpt { name: "rebase",                      neg: true,  arg: Arg::Optional },
    LongOpt { name: "stat",                        neg: true,  arg: Arg::None },
    LongOpt { name: "summary",                     neg: true,  arg: Arg::None },
    LongOpt { name: "compact-summary",             neg: true,  arg: Arg::None },
    LongOpt { name: "log",                         neg: true,  arg: Arg::Optional },
    LongOpt { name: "signoff",                     neg: true,  arg: Arg::Optional },
    LongOpt { name: "squash",                      neg: true,  arg: Arg::None },
    LongOpt { name: "commit",                      neg: true,  arg: Arg::None },
    LongOpt { name: "edit",                        neg: true,  arg: Arg::None },
    LongOpt { name: "cleanup",                     neg: true,  arg: Arg::Required },
    LongOpt { name: "ff",                          neg: true,  arg: Arg::None },
    LongOpt { name: "ff-only",                     neg: false, arg: Arg::None },
    LongOpt { name: "verify",                      neg: true,  arg: Arg::None },
    LongOpt { name: "verify-signatures",           neg: true,  arg: Arg::None },
    LongOpt { name: "autostash",                   neg: true,  arg: Arg::None },
    LongOpt { name: "strategy",                    neg: true,  arg: Arg::Required },
    LongOpt { name: "strategy-option",             neg: true,  arg: Arg::Required },
    LongOpt { name: "gpg-sign",                    neg: true,  arg: Arg::Optional },
    LongOpt { name: "allow-unrelated-histories",   neg: true,  arg: Arg::None },
    LongOpt { name: "all",                         neg: true,  arg: Arg::None },
    LongOpt { name: "append",                      neg: true,  arg: Arg::None },
    LongOpt { name: "upload-pack",                 neg: true,  arg: Arg::Required },
    LongOpt { name: "force",                       neg: true,  arg: Arg::None },
    LongOpt { name: "tags",                        neg: true,  arg: Arg::None },
    LongOpt { name: "prune",                       neg: true,  arg: Arg::None },
    LongOpt { name: "jobs",                        neg: true,  arg: Arg::Optional },
    LongOpt { name: "dry-run",                     neg: true,  arg: Arg::None },
    LongOpt { name: "keep",                        neg: true,  arg: Arg::None },
    LongOpt { name: "depth",                       neg: true,  arg: Arg::Required },
    LongOpt { name: "shallow-since",               neg: true,  arg: Arg::Required },
    LongOpt { name: "shallow-exclude",             neg: true,  arg: Arg::Required },
    LongOpt { name: "deepen",                      neg: true,  arg: Arg::Required },
    LongOpt { name: "unshallow",                   neg: false, arg: Arg::None },
    LongOpt { name: "update-shallow",              neg: true,  arg: Arg::None },
    LongOpt { name: "refmap",                      neg: false, arg: Arg::Required },
    LongOpt { name: "server-option",               neg: true,  arg: Arg::Required },
    LongOpt { name: "ipv4",                        neg: true,  arg: Arg::None },
    LongOpt { name: "ipv6",                        neg: true,  arg: Arg::None },
    LongOpt { name: "negotiation-restrict",        neg: true,  arg: Arg::Required },
    // `OPT_ALIAS(0, "negotiation-tip", "negotiation-restrict")`: `preprocess_options()`
    // copies the source entry over the alias, keeping only the alias's own name, so it
    // resolves with the source's negatability and value handling.
    LongOpt { name: "negotiation-tip",            neg: true,  arg: Arg::Required },
    LongOpt { name: "negotiation-include",         neg: true,  arg: Arg::Required },
    LongOpt { name: "show-forced-updates",         neg: true,  arg: Arg::None },
    LongOpt { name: "set-upstream",                neg: true,  arg: Arg::None },
];

/// The one `OPT_ALIAS()` group in `pull_options[]`. `is_alias()` (parse-options.c:471)
/// reads it so `--negotiation-` does not report itself as ambiguous between an alias
/// and the option it aliases.
const ALIAS_GROUPS: &[&[&str]] = &[&["negotiation-tip", "negotiation-restrict"]];

/// `usage_with_options()` rendering of `builtin/pull.c`'s option table, verbatim
/// (git's `-h` writes it to stdout and exits 0).
const USAGE: &str = concat!(
    "usage: git pull [<options>] [<repository> [<refspec>...]]\n",
    "\n",
    "    -v, --[no-]verbose    be more verbose\n",
    "    -q, --[no-]quiet      be more quiet\n",
    "    --[no-]progress       force progress reporting\n",
    "    --[no-]recurse-submodules[=<on-demand>]\n",
    "                          control for recursive fetching of submodules\n",
    "\n",
    "Options related to merging\n",
    "    -r, --[no-]rebase[=(false|true|merges|interactive)]\n",
    "                          incorporate changes by rebasing rather than merging\n",
    "    -n                    do not show a diffstat at the end of the merge\n",
    "    --[no-]stat           show a diffstat at the end of the merge\n",
    "    --[no-]compact-summary\n",
    "                          show a compact-summary at the end of the merge\n",
    "    --[no-]log[=<n>]      add (at most <n>) entries from shortlog to merge commit message\n",
    "    --[no-]signoff[=...]  add a Signed-off-by trailer\n",
    "    --[no-]squash         create a single commit instead of doing a merge\n",
    "    --[no-]commit         perform a commit if the merge succeeds (default)\n",
    "    --[no-]edit           edit message before committing\n",
    "    --[no-]cleanup <mode> how to strip spaces and #comments from message\n",
    "    --[no-]ff             allow fast-forward\n",
    "    --ff-only             abort if fast-forward is not possible\n",
    "    --[no-]verify         control use of pre-merge-commit and commit-msg hooks\n",
    "    --[no-]verify-signatures\n",
    "                          verify that the named commit has a valid GPG signature\n",
    "    --[no-]autostash      automatically stash/stash pop before and after\n",
    "    -s, --[no-]strategy <strategy>\n",
    "                          merge strategy to use\n",
    "    -X, --[no-]strategy-option <option=value>\n",
    "                          option for selected merge strategy\n",
    "    -S, --[no-]gpg-sign[=<key-id>]\n",
    "                          GPG sign commit\n",
    "    --[no-]allow-unrelated-histories\n",
    "                          allow merging unrelated histories\n",
    "\n",
    "Options related to fetching\n",
    "    --[no-]all            fetch from all remotes\n",
    "    -a, --[no-]append     append to .git/FETCH_HEAD instead of overwriting\n",
    "    --[no-]upload-pack <path>\n",
    "                          path to upload pack on remote end\n",
    "    -f, --[no-]force      force overwrite of local branch\n",
    "    -t, --[no-]tags       fetch all tags and associated objects\n",
    "    -p, --[no-]prune      prune remote-tracking branches no longer on remote\n",
    "    -j, --[no-]jobs[=<n>] number of submodules pulled in parallel\n",
    "    --[no-]dry-run        dry run\n",
    "    -k, --[no-]keep       keep downloaded pack\n",
    "    --[no-]depth <depth>  deepen history of shallow clone\n",
    "    --[no-]shallow-since <time>\n",
    "                          deepen history of shallow repository based on time\n",
    "    --[no-]shallow-exclude <ref>\n",
    "                          deepen history of shallow clone, excluding ref\n",
    "    --[no-]deepen <n>     deepen history of shallow clone\n",
    "    --unshallow           convert to a complete repository\n",
    "    --[no-]update-shallow accept refs that update .git/shallow\n",
    "    --refmap <refmap>     specify fetch refmap\n",
    "    -o, --[no-]server-option <server-specific>\n",
    "                          option to transmit\n",
    "    -4, --[no-]ipv4       use IPv4 addresses only\n",
    "    -6, --[no-]ipv6       use IPv6 addresses only\n",
    "    --[no-]negotiation-restrict <revision>\n",
    "                          report that we have only objects reachable from this object\n",
    "    --[no-]negotiation-tip <revision>\n",
    "                          alias of --negotiation-restrict\n",
    "    --[no-]negotiation-include <revision>\n",
    "                          ensure this ref is always sent as a negotiation have\n",
    "    --[no-]show-forced-updates\n",
    "                          check for forced-updates on all updated branches\n",
    "    --[no-]set-upstream   set upstream for git pull/fetch\n",
    "\n",
);

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]summary`.
/// Captured byte-for-byte from stock git 2.55.0's `git pull --help-all`.
const USAGE_ALL: &str = r#"usage: git pull [<options>] [<repository> [<refspec>...]]

    -v, --[no-]verbose    be more verbose
    -q, --[no-]quiet      be more quiet
    --[no-]progress       force progress reporting
    --[no-]recurse-submodules[=<on-demand>]
                          control for recursive fetching of submodules

Options related to merging
    -r, --[no-]rebase[=(false|true|merges|interactive)]
                          incorporate changes by rebasing rather than merging
    -n                    do not show a diffstat at the end of the merge
    --[no-]stat           show a diffstat at the end of the merge
    --[no-]summary        (synonym to --stat)
    --[no-]compact-summary
                          show a compact-summary at the end of the merge
    --[no-]log[=<n>]      add (at most <n>) entries from shortlog to merge commit message
    --[no-]signoff[=...]  add a Signed-off-by trailer
    --[no-]squash         create a single commit instead of doing a merge
    --[no-]commit         perform a commit if the merge succeeds (default)
    --[no-]edit           edit message before committing
    --[no-]cleanup <mode> how to strip spaces and #comments from message
    --[no-]ff             allow fast-forward
    --ff-only             abort if fast-forward is not possible
    --[no-]verify         control use of pre-merge-commit and commit-msg hooks
    --[no-]verify-signatures
                          verify that the named commit has a valid GPG signature
    --[no-]autostash      automatically stash/stash pop before and after
    -s, --[no-]strategy <strategy>
                          merge strategy to use
    -X, --[no-]strategy-option <option=value>
                          option for selected merge strategy
    -S, --[no-]gpg-sign[=<key-id>]
                          GPG sign commit
    --[no-]allow-unrelated-histories
                          allow merging unrelated histories

Options related to fetching
    --[no-]all            fetch from all remotes
    -a, --[no-]append     append to .git/FETCH_HEAD instead of overwriting
    --[no-]upload-pack <path>
                          path to upload pack on remote end
    -f, --[no-]force      force overwrite of local branch
    -t, --[no-]tags       fetch all tags and associated objects
    -p, --[no-]prune      prune remote-tracking branches no longer on remote
    -j, --[no-]jobs[=<n>] number of submodules pulled in parallel
    --[no-]dry-run        dry run
    -k, --[no-]keep       keep downloaded pack
    --[no-]depth <depth>  deepen history of shallow clone
    --[no-]shallow-since <time>
                          deepen history of shallow repository based on time
    --[no-]shallow-exclude <ref>
                          deepen history of shallow clone, excluding ref
    --[no-]deepen <n>     deepen history of shallow clone
    --unshallow           convert to a complete repository
    --[no-]update-shallow accept refs that update .git/shallow
    --refmap <refmap>     specify fetch refmap
    -o, --[no-]server-option <server-specific>
                          option to transmit
    -4, --[no-]ipv4       use IPv4 addresses only
    -6, --[no-]ipv6       use IPv6 addresses only
    --[no-]negotiation-restrict <revision>
                          report that we have only objects reachable from this object
    --[no-]negotiation-tip <revision>
                          alias of --negotiation-restrict
    --[no-]negotiation-include <revision>
                          ensure this ref is always sent as a negotiation have
    --[no-]show-forced-updates
                          check for forced-updates on all updated branches
    --[no-]set-upstream   set upstream for git pull/fetch

"#;

/// Which integration step `pull` runs after the fetch, mirroring git's
/// `enum rebase_type` as selected by `config_get_rebase()`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RebaseMode {
    Disabled,
    Plain,
    Merges,
    Interactive,
}

/// `set_reflog_message()` (builtin/pull.c:149), called from `cmd_pull` before
/// `parse_options` runs, so the message is the argv exactly as typed:
///
/// ```c
/// if (!getenv("GIT_REFLOG_ACTION"))
///     set_reflog_message(argc, argv);
/// ```
///
/// `setenv(..., 0)` does not overwrite, which is what makes `pull` win over the
/// integration step: `cmd_merge` runs its own
/// `setenv("GIT_REFLOG_ACTION", "merge <heads>", 0)` (builtin/merge.c:1586) and
/// finds the variable already set, then writes
/// `"<GIT_REFLOG_ACTION>: <msg>"` into the reflog (builtin/merge.c:492). A pull
/// therefore leaves `pull . refs/heads/feature: Fast-forward` where a bare merge
/// would leave `merge FETCH_HEAD: Fast-forward`.
///
/// This sets the variable; the integration step still has to read it. The ported
/// [`merge`](super::merge) builds its reflog message as a hardcoded
/// `merge <spec>: <msg>` and does not consult `GIT_REFLOG_ACTION`, so every
/// `git pull` that reaches it still writes the merge-shaped message — the one
/// remaining half of this port, and the reason the pull reflog does not match
/// stock yet. `am.rs` and `tag.rs` already read the variable, so the convention
/// it belongs to is live.
fn set_reflog_message(args: &[String]) {
    if std::env::var_os("GIT_REFLOG_ACTION").is_some() {
        return;
    }
    let mut msg = String::from("pull");
    for a in args {
        msg.push(' ');
        msg.push_str(a);
    }
    std::env::set_var("GIT_REFLOG_ACTION", msg);
}

/// `rebase_parse_value()` (rebase.c:17-37), the grammar behind `--rebase=<value>`,
/// `pull.rebase` and `branch.<name>.rebase`:
///
/// ```c
/// int v = git_parse_maybe_bool(value);
/// if (!v)                 return REBASE_FALSE;
/// else if (v > 0)         return REBASE_TRUE;
/// else if (!strcmp(value, "merges") || !strcmp(value, "m"))      return REBASE_MERGES;
/// else if (!strcmp(value, "interactive") || !strcmp(value, "i")) return REBASE_INTERACTIVE;
/// else if (!strcmp(value, "preserve") || !strcmp(value, "p"))
///         error(_("%s: 'preserve' superseded by 'merges'"), value);
/// return REBASE_INVALID;
/// ```
///
/// The boolean half is the *full* grammar, words and integers alike, so `2` and
/// `0x10` select a rebase and `0` declines one. The four mode names are `strcmp`
/// and each has a one-letter form. `preserve`/`p` prints its own `error()` line
/// and then falls through to invalid, which is why a refusal for it is two lines.
pub(super) fn rebase_parse_value(v: &str) -> Option<RebaseMode> {
    match crate::optint::maybe_bool(v) {
        Some(false) => return Some(RebaseMode::Disabled),
        Some(true) => return Some(RebaseMode::Plain),
        None => {}
    }
    match v {
        "merges" | "m" => Some(RebaseMode::Merges),
        "interactive" | "i" => Some(RebaseMode::Interactive),
        "preserve" | "p" => {
            eprintln!("error: {v}: 'preserve' superseded by 'merges'");
            None
        }
        _ => None,
    }
}

/// `parse_config_rebase()` (builtin/pull.c:41-54): [`rebase_parse_value`] plus the
/// diagnostic, which names the *key* it was reading:
///
/// ```text
/// $ git -c pull.rebase=bogus pull
/// fatal: invalid value for 'pull.rebase': 'bogus'
/// $ git -c branch.main.rebase=bogus pull
/// fatal: invalid value for 'branch.main.rebase': 'bogus'
/// $ git pull --rebase=bogus
/// error: invalid value for '--rebase': 'bogus'
/// ```
///
/// `fatal` is the C's third argument: a configured value dies, while the option
/// callback only `error()`s and lets `parse_options()` end the run — which is why
/// the command line exits 129 and the config exits 128.
fn parse_config_rebase(key: &str, v: &str, fatal: bool) -> Result<RebaseMode> {
    if let Some(mode) = rebase_parse_value(v) {
        return Ok(mode);
    }
    if fatal {
        crate::git_fatal!("invalid value for '{key}': '{v}'");
    }
    eprintln!("error: invalid value for '{key}': '{v}'");
    Err(anyhow::Error::new(crate::fatal::Silent(129)))
}

/// `config_get_ff()` (builtin/pull.c:171-190): `pull.ff` is a boolean or `only`,
/// and anything else dies.
///
/// It runs early in `cmd_pull()` — before the "no tracking information" refusal
/// and before `config_get_rebase()`, so a bad `pull.ff` beats a bad
/// `pull.rebase` in either config order. Both were measured against git 2.55.0.
fn config_get_ff(repo: &gix::Repository) -> Result<Option<&'static str>> {
    let Some(value) = repo
        .config_snapshot()
        .string("pull.ff")
        .map(|v| v.to_string())
    else {
        return Ok(None);
    };
    // ```c
    // if (!strcmp(value, "only")) return "--ff-only";
    // if (git_parse_maybe_bool(value) == 0) return "--no-ff";
    // if (git_parse_maybe_bool(value) == 1) return "--ff";
    // die(_("invalid value for '%s': '%s'"), "pull.ff", value);
    // ```
    if value == "only" {
        return Ok(Some("--ff-only"));
    }
    match crate::optint::maybe_bool(&value) {
        Some(true) => return Ok(Some("--ff")),
        Some(false) => return Ok(Some("--no-ff")),
        None => {}
    }
    crate::git_fatal!("invalid value for 'pull.ff': '{value}'");
}

/// Resolve the configured rebase policy: `branch.<name>.rebase` overrides
/// `pull.rebase`, and an unset key means a merge.
///
/// The second half of the answer is git's `rebase_unspecified` out-parameter:
/// neither key was set at all, which is what lets `cmd_pull()` tell "merge,
/// because that is configured" apart from "no policy was ever chosen" — only
/// the latter refuses to integrate a diverged branch.
fn config_rebase(repo: &gix::Repository, branch: Option<&str>) -> Result<(RebaseMode, bool)> {
    let snap = repo.config_snapshot();
    // The key is carried along with the value because the diagnostic names it.
    let branch_key = branch.map(|b| format!("branch.{b}.rebase"));
    let raw = branch_key
        .as_ref()
        .and_then(|k| snap.string(k).map(|v| (k.clone(), v.to_string())))
        .or_else(|| {
            snap.string("pull.rebase")
                .map(|v| ("pull.rebase".to_string(), v.to_string()))
        });
    match raw {
        None => Ok((RebaseMode::Disabled, true)),
        Some((key, v)) => Ok((parse_config_rebase(&key, &v, true)?, false)),
    }
}

pub fn pull(args: &[String]) -> Result<ExitCode> {
    set_reflog_message(args);
    // Clustered short options (`-qv`, `-Xours`, `-j2`) are split the way
    // `parse_short_opt()` reads them; the reflog message keeps the words as typed.
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];

    // ---- parse -----------------------------------------------------------
    let mut positionals: Vec<&str> = Vec::new();

    // Fast-forward flag a CLI option selects (merge path); forwarded to `merge`
    // to override both pull.ff and merge.ff. `None` until seen.
    let mut ff_cli: Option<&'static str> = None;

    // Integration selection (CLI). `None` falls through to config.
    let mut rebase_cli: Option<RebaseMode> = None;

    // Integration knobs forwarded to `merge`/`rebase`.
    // git's `opt_diffstat` is a single `OPT_PASSTHRU` slot shared by `-n`,
    // `--stat`/`--no-stat`, `--summary`/`--no-summary` and
    // `--compact-summary`/`--no-compact-summary`: the last occurrence wins and
    // `recreate_opt()` re-renders it, so the literal below is what reaches the
    // integration step.
    let mut diffstat: Option<&'static str> = None;
    let mut strategy: Option<String> = None; // -s / --strategy
    let mut strategy_opts: Vec<String> = Vec::new(); // -X / --strategy-option
    let mut signoff = false;
    let mut autostash: Option<bool> = None;
    // `--squash`/`--no-squash` and `--allow-unrelated-histories`, both
    // `run_merge()` passthroughs the merge port implements.
    let mut squash: Option<bool> = None;
    // `run_merge()`'s verbatim passthroughs — `--[no-]commit`, `--[no-]edit`,
    // `--[no-]log[=<n>]`, `--cleanup=<mode>` — which the merge port implements.
    let mut merge_passthru: Vec<String> = Vec::new();
    let mut allow_unrelated = false;
    // `--verify` (git's default) / `--no-verify`: forwarded to `merge`, which
    // runs the `pre-merge-commit` and `commit-msg` hooks. git's pull passes it
    // only to the merge, never to the rebase.
    let mut no_verify = false;
    // git's `opt_verify_signatures` and `opt_gpg_sign` `OPT_PASSTHRU` slots: the
    // option as `recreate_opt()` re-renders it, or `None` when it never appeared.
    // Both spellings of `--[no-]verify-signatures` land here, which is why the
    // negation is a value rather than the absence of one — `pull_into_void()`
    // tests the slot for non-NULL, not for the positive spelling.
    let mut verify_signatures: Option<&'static str> = None;
    let mut gpg_sign: Option<String> = None;

    // Knobs forwarded to `fetch`.
    let mut f_all = false;
    let mut f_force = false;
    // `None` where git would push nothing at all to the fetch; `Some(false)` is
    // the `--no-` spelling, which git recreates and forwards just like the
    // positive one.
    let mut f_tags: Option<bool> = None;
    let mut f_prune: Option<bool> = None;
    let mut f_unshallow = false;
    let mut f_update_shallow = false;
    let mut f_depth: Option<String> = None;
    let mut f_deepen: Option<String> = None;
    let mut f_shallow_since: Option<String> = None;
    let mut f_shallow_exclude: Vec<String> = Vec::new();
    // `OPT__VERBOSITY(&opt_verbosity)`: one signed count, which
    // `argv_push_verbosity()` hands on as that many `-v` or `-q`.
    let mut verbosity: i32 = 0;
    // Fetch knobs with no merge/rebase meaning, forwarded verbatim.
    let mut f_progress: Option<bool> = None;
    let mut f_dry_run = false;
    let mut f_append = false;
    let mut f_set_upstream = false;
    let mut f_keep: Option<bool> = None;
    let mut f_show_forced: Option<bool> = None;
    let mut f_recurse: Option<String> = None;
    // `Some(None)` is a bare `--jobs`, forwarded as such; `Some(Some(n))` carried
    // its value attached.
    let mut f_jobs: Option<Option<String>> = None;
    let mut f_upload_pack: Option<String> = None;
    let mut f_server_options: Vec<String> = Vec::new();
    let mut f_refmap: Vec<String> = Vec::new();
    // `--negotiation-restrict`/`--negotiation-tip`/`--negotiation-include`, forwarded verbatim so the
    // fetch resolves them against the same repository.
    let mut f_negotiation_restrict: Vec<String> = Vec::new();
    let mut f_negotiation_include: Vec<String> = Vec::new();
    // `-4`/`--ipv4` and `-6`/`--ipv6`, forwarded to the fetch as git's pull does.
    let mut f_address_family: Option<&'static str> = None;

    let mut i = 0;
    while i < args.len() {
        let typed = args[i].as_str();
        i += 1;

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): tested on the token as typed, ahead of both
        // the abbreviation resolver and the `=<value>` split, because it is a
        // `strcmp` — `--help-a` and `--help-all=x` stay unknown options. It
        // renders `USAGE_FULL`, which for `pull` keeps the hidden `--summary`.
        if typed == "--help-all" {
            return Ok(super::show_usage(USAGE_ALL));
        }

        // Respell a unique abbreviation as the name it resolves to, so `--autost`
        // reaches the same arm as `--autostash`. The aliased form is needed because
        // `pull_options[]` has an `OPT_ALIAS()`: without the group, `--negotiation-`
        // would report itself ambiguous between the alias and its source.
        let canonical;
        if let Some(code) = super::long_takes_no_value_aliased(typed, LONG_OPTS, ALIAS_GROUPS) {
            return Ok(code);
        }
        let a = match super::canonical_long_aliased(typed, LONG_OPTS, ALIAS_GROUPS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(typed, &first, &second, USAGE))
            }
        };

        // Split `--opt=value` for the value-taking long options.
        let (key, inline) = match (a.starts_with("--"), a.split_once('=')) {
            (true, Some((k, v))) => (k, Some(v.to_string())),
            _ => (a, None),
        };

        // Value for a value-taking option: inline `=v` or the next argv entry.
        // A missing one is `parse-options`' own error — one line, no usage block,
        // exit 129.
        macro_rules! take_value {
            ($name:literal) => {
                match inline.clone() {
                    Some(v) => v,
                    None => match args.get(i).cloned() {
                        Some(v) => {
                            i += 1;
                            v
                        }
                        None => return Ok(super::missing_option_value(key)),
                    },
                }
            };
        }

        match key {
            // Fast-forward policy (merge path).
            "--ff" => ff_cli = Some("--ff"),
            "--ff-only" => ff_cli = Some("--ff-only"),
            "--no-ff" => ff_cli = Some("--no-ff"),

            // Rebase selection.
            "--rebase" => {
                rebase_cli = Some(match inline.as_deref() {
                    None => RebaseMode::Plain,
                    Some(v) => parse_config_rebase("--rebase", v, false)?,
                });
            }
            "--no-rebase" => rebase_cli = Some(RebaseMode::Disabled),
            "-r" => rebase_cli = Some(RebaseMode::Plain),
            // `-r<value>`: the `PARSE_OPT_OPTARG` spelling of `--rebase=<value>`.
            other if other.starts_with("-r") => {
                rebase_cli = Some(parse_config_rebase("--rebase", &other[2..], false)?);
            }

            // Integration knobs forwarded to merge/rebase.
            "--stat" => diffstat = Some("--stat"),
            "--no-stat" => diffstat = Some("--no-stat"),
            "--summary" => diffstat = Some("--summary"),
            "--no-summary" => diffstat = Some("--no-summary"),
            "-n" => diffstat = Some("-n"),
            "--compact-summary" => diffstat = Some("--compact-summary"),
            "--no-compact-summary" => diffstat = Some("--no-compact-summary"),
            "-s" | "--strategy" => strategy = Some(take_value!("strategy")),
            "--no-strategy" => strategy = None,
            "-X" | "--strategy-option" => strategy_opts.push(take_value!("strategy-option")),
            "--no-strategy-option" => strategy_opts.clear(),
            "--signoff" => signoff = true,
            "--no-signoff" => signoff = false,
            "--autostash" => autostash = Some(true),
            "--no-autostash" => autostash = Some(false),

            // Fetch knobs forwarded to super::fetch. git declares each of these
            // `OPT_PASSTHRU`/`OPT_BOOL`, so every one has a `--no-` spelling that
            // `recreate_opt()` hands to the fetch verbatim — `git pull --no-tags`
            // has to reach `git fetch --no-tags` rather than be rejected here.
            "--all" => f_all = true,
            "--no-all" => f_all = false,
            "-f" | "--force" => f_force = true,
            "--no-force" => f_force = false,
            "-t" | "--tags" => f_tags = Some(true),
            "--no-tags" => f_tags = Some(false),
            "-p" | "--prune" => f_prune = Some(true),
            "--no-prune" => f_prune = Some(false),
            "--unshallow" => f_unshallow = true,
            "--update-shallow" => f_update_shallow = true,
            "--no-update-shallow" => f_update_shallow = false,
            "--depth" => f_depth = Some(take_value!("depth")),
            "--no-depth" => f_depth = None,
            "--deepen" => f_deepen = Some(take_value!("deepen")),
            "--no-deepen" => f_deepen = None,
            "--shallow-since" => f_shallow_since = Some(take_value!("shallow-since")),
            "--no-shallow-since" => f_shallow_since = None,
            "--shallow-exclude" => f_shallow_exclude.push(take_value!("shallow-exclude")),
            "--no-shallow-exclude" => f_shallow_exclude.clear(),
            // `OPT__VERBOSITY` counts up and down; the `--no-` spellings zero
            // their own side rather than being unknown options.
            // `parse_opt_verbosity_cb()` (parse-options-cb.c:65-85): each switch
            // first resets a count going the other way, and either negation zeroes it.
            "-q" | "--quiet" => verbosity = if verbosity <= 0 { verbosity - 1 } else { -1 },
            "-v" | "--verbose" => verbosity = if verbosity >= 0 { verbosity + 1 } else { 1 },
            "--no-quiet" | "--no-verbose" => verbosity = 0,
            "--progress" => f_progress = Some(true),
            "--no-progress" => f_progress = Some(false),
            // git's pull runs the fetch with `--dry-run` and then returns
            // without integrating anything (`builtin/pull.c` returns right after
            // `run_fetch`), so nothing is merged or rebased.
            "--dry-run" => f_dry_run = true,
            "--no-dry-run" => f_dry_run = false,
            "-a" | "--append" => f_append = true,
            "--no-append" => f_append = false,
            "-k" | "--keep" => f_keep = Some(true),
            // Forwarded rather than swallowed: the fetch port is where the
            // "no unpack-objects path" refusal lives, and git's pull passes the
            // flag straight through too.
            "--no-keep" => f_keep = Some(false),
            "--show-forced-updates" => f_show_forced = Some(true),
            "--no-show-forced-updates" => f_show_forced = Some(false),
            // ```c
            // OPT_CALLBACK_F(0, "recurse-submodules", &recurse_submodules_cli, N_("on-demand"),
            //                N_("control recursive fetching of submodules"),
            //                PARSE_OPT_OPTARG, option_fetch_parse_recurse_submodules),
            // ```
            //
            // (builtin/pull.c:127-130.) The value is parsed by `cmd_pull` itself,
            // not by the fetch it spawns, so a bad one is *pull's* `die()` at 128
            // — `bad recurse-submodules argument: <value>` — and never reaches the
            // child whose failures pull reports as 1.
            "--recurse-submodules" => {
                // `parse_fetch_recurse()`: `git_parse_maybe_bool()`'s whole grammar (words
                // and integers, so `1` and an empty value are legal), then `on-demand`.
                f_recurse = Some(match inline.as_deref() {
                    None => "yes".into(),
                    Some(v) => match crate::optint::maybe_bool(v) {
                        Some(true) => "yes".into(),
                        Some(false) => "no".into(),
                        None if v == "on-demand" => "on-demand".into(),
                        None => crate::git_fatal!("bad recurse-submodules argument: {v}"),
                    },
                });
            }
            "--no-recurse-submodules" => f_recurse = Some("no".into()),
            // `OPT_PASSTHRU('j', "jobs", …, PARSE_OPT_OPTARG)`: an attached value
            // is recreated as `--jobs=<n>`, and a bare `--jobs` is forwarded bare —
            // where `git fetch`'s own `--jobs` (which does require a value) picks
            // up whatever positional followed it. That is why `git pull --jobs 2`
            // fetches from `origin` rather than from a remote called `2`.
            "-j" | "--jobs" => {
                f_jobs = Some(inline.clone());
            }
            // `-j<n>`, recreated for the fetch as `--jobs=<n>`.
            other if other.starts_with("-j") => f_jobs = Some(Some(other[2..].to_string())),
            "--no-jobs" => f_jobs = None,
            "--upload-pack" => f_upload_pack = Some(take_value!("upload-pack")),
            "--no-upload-pack" => f_upload_pack = None,
            "-o" | "--server-option" => f_server_options.push(take_value!("server-option")),
            "--no-server-option" => f_server_options.clear(),
            "--refmap" => f_refmap.push(take_value!("refmap")),
            "--negotiation-restrict" | "--negotiation-tip" => {
                f_negotiation_restrict.push(take_value!("negotiation-restrict"));
            }
            "--no-negotiation-restrict" | "--no-negotiation-tip" => f_negotiation_restrict.clear(),
            "--negotiation-include" => f_negotiation_include.push(take_value!("negotiation-include")),
            "--no-negotiation-include" => f_negotiation_include.clear(),
            "-4" | "--ipv4" => f_address_family = Some("--ipv4"),
            "-6" | "--ipv6" => f_address_family = Some("--ipv6"),
            // git's pull knows `--[no-]ipv4`/`--[no-]ipv6` and recreates whichever
            // spelling it saw for the fetch, where the negation is an unknown
            // option — so the negation is forwarded rather than swallowed here.
            "--no-ipv4" => f_address_family = Some("--no-ipv4"),
            "--no-ipv6" => f_address_family = Some("--no-ipv6"),

            // `--verify` (default) / `--no-verify` reach the merge, which runs
            // the `pre-merge-commit` and `commit-msg` hooks.
            "--verify" => no_verify = false,
            "--no-verify" => no_verify = true,

            // `--squash`/`--allow-unrelated-histories` are `run_merge()`
            // passthroughs, and the merge port implements both, so they are
            // forwarded rather than refused. Neither has a rebase equivalent;
            // git rejects them there and so does the merge-only check below.
            _ if a.starts_with("--log=") || a.starts_with("--cleanup=") => {
                merge_passthru.push(a.to_string());
            }
            "--squash" => squash = Some(true),
            "--no-squash" => squash = Some(false),
            "--allow-unrelated-histories" => allow_unrelated = true,
            "--no-allow-unrelated-histories" => allow_unrelated = false,

            // `run_merge()` passthroughs, forwarded as given. None of them has a
            // rebase equivalent, and git does not reject them there either — it
            // simply does not push them onto the rebase command line.
            "--commit" | "--no-commit" | "-e" | "--edit" | "--no-edit" | "--log" | "--no-log" => {
                merge_passthru.push(a.to_string());
            }
            "--cleanup" => {
                let mode = take_value!("cleanup");
                merge_passthru.push(format!("--cleanup={mode}"));
            }
            // `OPT_CLEANUP` is an `OPT_STRING`, so its unset writes NULL over
            // `cleanup_arg` (parse-options.c:200-202) — and `cmd_pull()` only
            // forwards `--cleanup=<mode>` to the merge `if (cleanup_arg)`
            // (builtin/pull.c:549). A `--no-cleanup` therefore discards an earlier
            // value and sends nothing, rather than being an unknown option.
            "--no-cleanup" => merge_passthru.retain(|o| !o.starts_with("--cleanup=")),

            // ```c
            // if (set_upstream)
            //         strvec_push(&args, "--set-upstream");
            // ```
            //
            // (`run_fetch()`, builtin/pull.c.) `--set-upstream` belongs to the
            // *fetch*, not to the integration step: the branch it records is the
            // one `FETCH_HEAD` came from, which only the fetch knows. The ported
            // fetch implements it, so pull forwards it exactly as git does.
            "--no-set-upstream" => f_set_upstream = false,
            "--set-upstream" => f_set_upstream = true,

            // `OPT_PASSTHRU('S', "gpg-sign", …, PARSE_OPT_OPTARG)` and
            // `OPT_PASSTHRU(0, "verify-signatures", …, PARSE_OPT_NOARG)`: pull
            // does not act on either, it re-renders the option and hands it to
            // the integration step, which is where the merge port implements
            // both. `recreate_opt()` (parse-options-cb.c:241) always prefers the
            // long name, so `-S` arrives as `--gpg-sign` and `-S<key>` as
            // `--gpg-sign=<key>`; the last occurrence wins, negations included.
            "-S" | "--gpg-sign" => {
                gpg_sign = Some(match &inline {
                    Some(key) => format!("--gpg-sign={key}"),
                    None => "--gpg-sign".to_string(),
                })
            }
            "--no-gpg-sign" => gpg_sign = Some("--no-gpg-sign".to_string()),
            "--verify-signatures" => verify_signatures = Some("--verify-signatures"),
            "--no-verify-signatures" => verify_signatures = Some("--no-verify-signatures"),

            // `parse_options`' built-in `-h`: the option table on stdout,
            // exit 129. It fires wherever it appears, ahead of everything else.
            "-h" => {
                return Ok(super::show_usage(USAGE));
            }

            "--" => {
                positionals.extend(args[i..].iter().map(String::as_str));
                break;
            }
            // Attached short-option values git's parse-options accepts, e.g.
            // `-Xtheirs` / `-sort` / `-Skeyid`. `recreate_opt()` re-renders the
            // last of these under its long name, so `-Skeyid` becomes
            // `--gpg-sign=keyid`.
            other if other.starts_with("-S") && other.len() > 2 => {
                gpg_sign = Some(format!("--gpg-sign={}", &other[2..]))
            }
            other if other.starts_with("-X") && other.len() > 2 => {
                strategy_opts.push(other[2..].to_string())
            }
            other if other.starts_with("-s") && other.len() > 2 => {
                strategy = Some(other[2..].to_string())
            }
            // `parse-options`' own rejection: the offending name without its
            // dashes, then the whole option table, exit 129.
            other if other.starts_with("--") => {
                eprintln!("error: unknown option `{}'", &typed[2..]);
                eprint!("{USAGE}");
                return Ok(ExitCode::from(129));
            }
            other if other.starts_with('-') && other != "-" => {
                eprintln!("error: unknown switch `{}'", &other[1..2]);
                eprint!("{USAGE}");
                return Ok(ExitCode::from(129));
            }
            // A non-option argument: the resolver hands those back untouched, so
            // the argv slice itself is pushed and the operand keeps `args`' lifetime.
            _ => positionals.push(typed),
        }
    }

    let mut repo = crate::setup::discover()?;
    // A pull moves `HEAD` and the remote-tracking refs, and both write reflogs.
    // Without a configured identity the write fails, and by then the fast-forward
    // has already updated the worktree — a half-applied pull. git synthesizes an
    // identity for reflog purposes rather than failing, which is what `fetch` and
    // `receive-pack` already do here.
    crate::ensure_reflog_identity(&mut repo);
    let repo = repo;
    // `current_branch` comes from `refs_resolve_ref_unsafe("HEAD", 0, NULL, &flag)`
    // (remote.c:645-654), which leaves it NULL when `HEAD` does not resolve at all — as
    // under a reftable stack that failed to open — and the pull goes on without a branch.
    let head_name = match repo.head_name() {
        Err(gix::reference::find::existing::Error::NotFound { .. }) => None,
        other => other?,
    };
    let branch_short = head_name.as_ref().map(|h| h.shorten().to_string());

    // `config_get_ff()` (builtin/pull.c:171-190) runs before the integration
    // policy is resolved and before the "no tracking information" refusal, so a
    // bad `pull.ff` is what a pull reports even when `pull.rebase` is bad too.
    // ```c
    // if (cleanup_arg)
    //         /*
    //          * this only checks the validity of cleanup_arg; we don't need
    //          * a valid value for use_editor
    //          */
    //         get_cleanup_mode(cleanup_arg, 0);
    // ```
    //
    // (builtin/pull.c:1030-1035.) It sits above `parse_repo_refspecs()` and so
    // above `run_fetch()`: an invalid mode ends the pull before anything is
    // fetched, which is why stock leaves no `FETCH_HEAD` behind on this refusal
    // while forwarding the value to the merge and letting *that* reject it would.
    // The mode names are `sequencer.c:684-701`'s.
    if let Some(mode) = merge_passthru
        .iter()
        .rev()
        .find_map(|o| o.strip_prefix("--cleanup="))
    {
        if !matches!(
            mode,
            "default" | "verbatim" | "whitespace" | "strip" | "scissors"
        ) {
            crate::git_fatal!("Invalid cleanup mode {mode}");
        }
    }

    // ```c
    // if (!opt_ff) {
    //         opt_ff = xstrdup_or_null(config_get_ff());
    //         if (opt_rebase >= 0 && opt_ff && !strcmp(opt_ff, "--ff-only")) {
    //                 free(opt_ff);
    //                 opt_ff = xstrdup("--ff");
    //         }
    // }
    // ```
    //
    // (builtin/pull.c:1039-1056, comment included: the downgrade relies on
    // running *before* `config_get_rebase()`, so `opt_rebase >= 0` still means
    // "the command line said so" and not "config did".) `pull.ff=only` answers
    // "how should a divergence be reconciled"; an explicit `--rebase` or
    // `--no-rebase` has already answered it, so the key is demoted to a plain
    // `--ff` and stops refusing the merge the command line asked for.
    let mut opt_ff: Option<&'static str> = ff_cli;
    if opt_ff.is_none() {
        opt_ff = config_get_ff(&repo)?;
        if rebase_cli.is_some() && opt_ff == Some("--ff-only") {
            opt_ff = Some("--ff");
        }
    }

    // Resolve the integration policy git's `config_get_rebase()` computes: a CLI
    // flag wins, else branch.<name>.rebase / pull.rebase.
    let (rebase_mode, rebase_unspecified) = match rebase_cli {
        Some(m) => (m, false),
        None => {
            // `config_get_rebase()` opens with `branch_get("HEAD")` (builtin/pull.c:200),
            // the pull's first touch of the remote state, so remote.c's
            // `read_config()` runs here — in the pull itself, ahead of the fetch child.
            crate::cmd_config::read_remote_config(&repo).map_err(|r| r.into_error())?;
            config_rebase(&repo, branch_short.as_deref())?
        }
    };
    let mut rebasing = rebase_mode != RebaseMode::Disabled;

    // `repo_read_index_unmerged()` / `file_exists(MERGE_HEAD)` in `cmd_pull()`:
    // both sit above `run_fetch()`, so an unfinished merge stops the pull before
    // a single byte moves.
    if let Some(code) = refuse_unfinished_merge(&repo)? {
        return Ok(code);
    }

    // `cmd_pull()` checks the worktree BEFORE `run_fetch()` when it is going to
    // rebase (`builtin/pull.c`: `require_clean_work_tree()` sits above the fetch,
    // and above the merge-head resolution that follows it), so a dirty tree ends
    // the pull without a single byte of network traffic and without the tracking
    // refs moving. `--autostash` skips the check, since the rebase stashes the
    // changes itself.
    if rebasing && !autostash_wanted(&repo, autostash)? {
        if let Some(code) = require_clean_work_tree(&repo, "pull with rebase")? {
            return Ok(code);
        }
    }

    // `if (repo_get_oid(the_repository, "HEAD", &orig_head)) oidclr(&orig_head, ...);`
    // (builtin/pull.c:1068-1069): `HEAD` as it stands before the fetch, null when
    // the branch is unborn. The tests below are against this value, not against
    // `HEAD` after the fetch — the `--update-head-ok` fetch may have moved it.
    let orig_head: Option<gix::ObjectId> = repo.head_id().ok().map(gix::Id::detach);

    // ---- phase 1: fetch --------------------------------------------------
    // Delegate to the ported fetch, which acquires the repo lock itself, prints
    // the git-style `From …` per-ref summary, and honors the forwarded knobs.
    //
    // `strvec_pushl(&cmd.args, "fetch", "--update-head-ok", NULL)` (`run_fetch()`,
    // builtin/pull.c:392): the fetch a pull runs may always write the branch `HEAD`
    // names — that is how a pull into an unborn branch gets its first commit — so
    // `check_not_current_branch()` (builtin/fetch.c:1972-1973) is skipped for it.
    let mut fetch_args: Vec<String> = vec!["--update-head-ok".into()];
    if f_all {
        fetch_args.push("--all".into());
    }
    if f_force {
        fetch_args.push("--force".into());
    }
    match f_tags {
        Some(true) => fetch_args.push("--tags".into()),
        Some(false) => fetch_args.push("--no-tags".into()),
        None => {}
    }
    match f_prune {
        Some(true) => fetch_args.push("--prune".into()),
        Some(false) => fetch_args.push("--no-prune".into()),
        None => {}
    }
    if f_update_shallow {
        fetch_args.push("--update-shallow".into());
    }
    if f_unshallow {
        fetch_args.push("--unshallow".into());
    }
    if let Some(d) = &f_depth {
        fetch_args.push("--depth".into());
        fetch_args.push(d.clone());
    }
    if let Some(d) = &f_deepen {
        fetch_args.push("--deepen".into());
        fetch_args.push(d.clone());
    }
    if let Some(t) = &f_shallow_since {
        fetch_args.push("--shallow-since".into());
        fetch_args.push(t.clone());
    }
    for r in &f_shallow_exclude {
        fetch_args.push("--shallow-exclude".into());
        fetch_args.push(r.clone());
    }
    argv_push_verbosity(&mut fetch_args, verbosity);
    match f_progress {
        Some(true) => fetch_args.push("--progress".into()),
        Some(false) => fetch_args.push("--no-progress".into()),
        None => {}
    }
    if f_dry_run {
        fetch_args.push("--dry-run".into());
    }
    if f_append {
        fetch_args.push("--append".into());
    }
    if f_set_upstream {
        fetch_args.push("--set-upstream".into());
    }
    match f_keep {
        Some(true) => fetch_args.push("--keep".into()),
        Some(false) => fetch_args.push("--no-keep".into()),
        None => {}
    }
    match f_show_forced {
        Some(true) => fetch_args.push("--show-forced-updates".into()),
        Some(false) => fetch_args.push("--no-show-forced-updates".into()),
        None => {}
    }
    if let Some(r) = &f_recurse {
        fetch_args.push(format!("--recurse-submodules={r}"));
    }
    if let Some(j) = &f_jobs {
        match j {
            Some(n) => fetch_args.push(format!("--jobs={n}")),
            None => fetch_args.push("--jobs".into()),
        }
    }
    if let Some(p) = &f_upload_pack {
        fetch_args.push(format!("--upload-pack={p}"));
    }
    for o in &f_server_options {
        fetch_args.push(format!("--server-option={o}"));
    }
    for r in &f_refmap {
        fetch_args.push(format!("--refmap={r}"));
    }
    for t in &f_negotiation_restrict {
        fetch_args.push(format!("--negotiation-restrict={t}"));
    }
    for t in &f_negotiation_include {
        fetch_args.push(format!("--negotiation-include={t}"));
    }
    if let Some(f) = f_address_family {
        fetch_args.push(f.into());
    }
    // git hands the whole `<remote> [<refspec>…]` tail to the fetch whether or not
    // `--all` was given (`run_fetch()`, builtin/pull.c:579-583: `if (repo)
    // strvec_push(repo); strvec_pushv(refspecs)`), so `pull --all <remote>` is the
    // fetch's own refusal — `fetch --all does not take a repository argument` —
    // before anything is written to `FETCH_HEAD`. The refspecs select what is
    // downloaded, and the remote's configured refspecs still update the tracking
    // ref that the merge or rebase below reads, via the opportunistic second stage.
    fetch_args.extend(positionals.iter().map(|p| (*p).to_string()));
    // Network / bad-remote failures surface as `Err`; a ref-rejection returns a
    // non-success code with the summary already printed. The tracking-ref check
    // below then reports the missing upstream, as git's pull does.
    // `run_fetch()` starts a `git fetch` child, and the first thing that child does is
    // `repo_config(the_repository, git_fetch_config, &config)` (builtin/fetch.c:2607), whose
    // `die()`s for a bad `fetch.prune`, `fetch.recurseSubmodules`, `fetch.output`, ... end it at
    // once. The dispatcher runs that pass for a `git fetch` it is handed; the in-process call
    // below bypasses the dispatcher, so the pass is run here, and its refusal travels the same
    // road as any other `die()` inside the fetch.
    // `get_rebase_fork_point()` (builtin/pull.c:1082) looks the upstream up through
    // `remote_get()` before the fetch child starts, so a `--rebase` given on the
    // command line still has the pull read the remote configuration itself.
    if rebasing {
        crate::cmd_config::read_remote_config(&repo).map_err(|r| r.into_error())?;
        // `get_tracking_branch()` runs `refspec_item_init_or_die()` on the first refspec
        // (builtin/pull.c:1079), so a malformed one ends the pull itself at 128 before the
        // fetch child starts.
        if let Some(spec) = positionals.get(1).filter(|s| !s.is_empty()) {
            if !super::fetch::refspec_globs_agree(spec) || !super::fetch::refspec_is_valid(spec) {
                crate::git_fatal!("invalid refspec '{spec}'");
            }
        }
    }
    // `if (get_rebase_fork_point(&rebase_fork_point, repo, *refspecs)) oidclr(...)`
    // (builtin/pull.c:1083-1084): read before the fetch moves the remote-tracking ref,
    // so its reflog still holds the tip the branch was built on.
    let rebase_fork_point: Option<gix::ObjectId> = if rebasing {
        get_rebase_fork_point(&repo, positionals.first().copied(), positionals.get(1).copied())
    } else {
        None
    };
    // The child is a new process with its own `remote_state`, so it reads the remote
    // configuration again, diagnostics and all.
    crate::cmd_config::forget_remote_config_read();
    let fetch_result = crate::cmd_config::validate_fetch(&repo)
        .map_err(|rejection| rejection.into_error())
        .and_then(|()| super::fetch(&fetch_args));
    let fetch_code = match fetch_result {
        Ok(code) => code,
        // git spawns the fetch as a child, so a `die()` inside it prints there and
        // `run_fetch()` sees nothing but a non-zero status — which `cmd_pull`
        // flattens to 1 like every other fetch failure. This port calls the fetch
        // in-process, so its `fatal:` has to be rendered here; letting the error
        // travel on would end the *pull* at 128, which is the status git reserves
        // for a `die()` of its own.
        Err(e) => {
            if let Some(fatal) = e.downcast_ref::<crate::fatal::Fatal>() {
                eprintln!("fatal: {fatal}");
                return Ok(ExitCode::FAILURE);
            }
            if e.downcast_ref::<crate::fatal::Silent>().is_some() {
                return Ok(ExitCode::FAILURE);
            }
            // A lock the child could not take is its `die()` as well.
            if let Some(msg) = crate::fatal::lock_held_fatal(&e) {
                eprintln!("fatal: {msg}");
                return Ok(ExitCode::FAILURE);
            }
            // A closed pipe that kills the child (`check_pipe()`, run-command.c:1150-1161) is one
            // more non-zero status for `run_fetch()`.
            if crate::sigpipe::is_broken_pipe(e.as_ref()) {
                return Ok(ExitCode::FAILURE);
            }
            return Err(e);
        }
    };

    // `cmd_pull()` is `if (run_fetch(...)) return 1;` - a fetch that failed ends the pull right
    // there, with 1 whatever the fetch itself exited with, and no integration step is attempted.
    if fetch_code != ExitCode::SUCCESS {
        return Ok(ExitCode::FAILURE);
    }

    // `--dry-run` stops here: git's pull returns right after `run_fetch` without
    // touching the worktree, so no merge or rebase is attempted and the tracking
    // refs the integration step would need were never written.
    if f_dry_run {
        return Ok(ExitCode::SUCCESS);
    }

    // ```c
    // if (!is_null_oid(&orig_head) && !is_null_oid(&curr_head) &&
    //                 !oideq(&orig_head, &curr_head)) {
    //         warning(_("fetch updated the current branch head.\n"
    //                 "fast-forwarding your working tree from\n"
    //                 "commit %s."), oid_to_hex(&orig_head));
    //         if (checkout_fast_forward(the_repository, &orig_head, &curr_head, 0))
    //                 die(_("Cannot fast-forward your working tree.\n" [...]
    // ```
    //
    // (builtin/pull.c:1093-1118.) A `pull <url> <branch>:<branch>` fetches straight
    // into the branch `HEAD` names, which leaves the index and the worktree on the
    // old commit; they are carried over to the new one before anything is merged.
    let curr_head: Option<gix::ObjectId> = repo.head_id().ok().map(gix::Id::detach);
    if let (Some(orig), Some(curr)) = (orig_head, curr_head) {
        if orig != curr {
            eprintln!(
                "warning: fetch updated the current branch head.\n\
                 fast-forwarding your working tree from\n\
                 commit {orig}."
            );
            let orig_tree = repo.find_object(orig)?.peel_to_tree()?.id;
            let curr_tree = repo.find_object(curr)?.peel_to_tree()?.id;
            let index = (*repo.index_or_empty()?).clone();
            let should_interrupt = std::sync::atomic::AtomicBool::new(false);
            if super::merge::guard_checkout(&repo, orig_tree, curr_tree, &index, None)?.is_some() {
                crate::git_fatal!(
                    "Cannot fast-forward your working tree.\n\
                     After making sure that you saved anything precious from\n\
                     $ git diff {orig}\n\
                     output, run\n\
                     $ git reset --hard\n\
                     to recover."
                );
            }
            super::merge::update_worktree(&repo, &index, Some(orig_tree), curr_tree, &should_interrupt)?;
        }
    }

    // `get_merge_heads()` opens `FETCH_HEAD` with `xfopen()` (builtin/pull.c:393)
    // before `die_no_merge_candidates()` is ever considered, so a fetch that wrote
    // no file dies here. `--append` is how that happens: without it the fetch
    // truncates `FETCH_HEAD` into existence even when there was nothing to fetch.
    let fetch_head = repo.git_dir().join("FETCH_HEAD");
    if let Err(err) = std::fs::metadata(&fetch_head) {
        crate::git_fatal!(
            "could not open '{}' for reading: {}",
            crate::setup::git_path_display(&repo, &fetch_head),
            crate::external::strerror(&err)
        );
    }

    // `get_merge_heads()`: everything the fetch marked for-merge in `FETCH_HEAD`,
    // which is what `cmd_pull()` integrates — not a remote-tracking ref. A
    // `<remote> <ref>` pair that lands nowhere under `refs/remotes/` (a tag, a
    // `refs/pull/…` head) is merged just the same, and several refspecs give
    // several heads.
    let merge_heads = super::merge::fetch_head_for_merge(&repo)?;
    if merge_heads.is_empty() {
        // `die_no_merge_candidates()` (builtin/pull.c:315-366): the fetch
        // succeeded but marked nothing for merge.
        let short = head_name.as_ref().map(|h| h.shorten().to_string());
        let branch_remote = short.as_ref().and_then(|b| {
            crate::config::config_get_string(Some(&repo), &format!("branch.{b}.remote"))
        });
        let merges = short.as_ref().map_or_else(Vec::new, |b| {
            crate::config::multi_values(&repo, &format!("branch.{b}.merge"))
        });
        if positionals.len() >= 2 {
            eprintln!(
                "{}",
                if rebasing {
                    "There is no candidate for rebasing against among the refs that you just fetched."
                } else {
                    "There are no candidates for merging among the refs that you just fetched."
                }
            );
            eprintln!(
                "Generally this means that you provided a wildcard refspec which had no\n\
                 matches on the remote end."
            );
        } else if let (Some(repo_arg), Some(_)) = (positionals.first(), short.as_ref()) {
            if branch_remote.as_deref() != Some(*repo_arg) {
                eprintln!(
                    "You asked to pull from the remote '{repo_arg}', but did not specify\n\
                     a branch. Because this is not the default configured remote\n\
                     for your current branch, you must specify a branch on the command line."
                );
            } else if merges.is_empty() || branch_remote.is_none() {
                return Ok(no_merge_candidates(&repo, short.as_deref(), rebasing));
            } else {
                eprintln!(
                    "Your configuration specifies to merge with the ref '{}'\n\
                     from the remote, but no such ref was fetched.",
                    merges[0]
                );
            }
        } else if short.is_none() || merges.is_empty() || branch_remote.is_none() {
            return Ok(no_merge_candidates(&repo, short.as_deref(), rebasing));
        } else {
            eprintln!(
                "Your configuration specifies to merge with the ref '{}'\n\
                 from the remote, but no such ref was fetched.",
                merges[0]
            );
        }
        return Ok(ExitCode::FAILURE);
    }

    // ---- phase 2: integrate ----------------------------------------------

    // `cmd_pull()`: an unborn `HEAD` has no history to merge into, so git treats
    // the fetched head as the initial state — `pull_into_void()` fast-forwards the
    // empty tree to it and points `HEAD` there with an `initial pull` reflog entry.
    // This is the `git init && git remote add && git pull origin main` flow.
    if orig_head.is_none() {
        if merge_heads.len() > 1 {
            eprintln!("fatal: Cannot merge multiple branches into empty head.");
            return Ok(ExitCode::from(128));
        }
        return pull_into_void(&repo, merge_heads[0].0, curr_head, verify_signatures.is_some(), verbosity < 0);
    }

    // `get_can_ff()` and `already_up_to_date()` are asked of `orig_head`, the `HEAD` read before
    // the fetch (builtin/pull.c:1138-1139), not of `curr_head`: a `pull <remote> +<b>:<b>` that
    // force-updated the checked-out branch still compares the fetched head with the old tip, so a
    // forced update over a diverged branch reaches the divergence refusal below after the
    // working tree was fast-forwarded.
    let head_id = orig_head.expect("orig_head is set: the unborn case returned above");

    // `already_up_to_date()`: every fetched head is already reachable from `HEAD`.
    // git does not report this itself — the integration step does, and *which*
    // line it prints is the difference between the two: the merge says
    // `Already up to date.` while the rebase, which still runs, says
    // `Current branch <b> is up to date.`. Both are exercised against stock git
    // in tests/pull_up_to_date.rs, so nothing is short-circuited here.
    // ```c
    // theirs = lookup_commit_reference(the_repository, &merge_heads->oid[i]);
    // ```
    //
    // (`already_up_to_date()`, builtin/pull.c:963, and `get_can_ff()` at :976
    // does the same on its side.) Both questions are asked of *commits*, and
    // `lookup_commit_reference()` peels a tag object to reach one — so
    // `git pull . v0.2.0` on an annotated tag compares the commit it names, not
    // the tag object. Comparing the tag object instead makes every ancestry test
    // fail, which reads as a diverged branch and refuses a pull git calls
    // `Already up to date.`.
    let commit_of = |id: gix::ObjectId| -> gix::ObjectId {
        repo.find_object(id)
            .ok()
            .and_then(|object| object.peel_to_kind(gix::objs::Kind::Commit).ok())
            .map(|commit| commit.id)
            .unwrap_or(id)
    };
    let already_up_to_date = merge_heads.iter().all(|(id, _)| {
        let id = commit_of(*id);
        repo.merge_base(id, head_id).map(|base| base.detach() == id).unwrap_or(false)
    });

    // Several merge heads have no meaning for a rebase, and cannot all be
    // fast-forwarded to. Both refusals sit *above* `get_can_ff()`
    // (builtin/pull.c:1132-1138), so they are what a two-head `--rebase` or
    // `--ff-only` reports rather than the divergence the head count then forces.
    if merge_heads.len() > 1 {
        if rebasing {
            eprintln!("fatal: Cannot rebase onto multiple branches.");
            return Ok(ExitCode::from(128));
        }
        if opt_ff == Some("--ff-only") {
            eprintln!("fatal: Cannot fast-forward to multiple branches.");
            return Ok(ExitCode::from(128));
        }
    }

    // ```c
    // static int get_can_ff(struct object_id *orig_head, struct oid_array *merge_heads)
    // {
    //         if (merge_heads->nr > 1)
    //                 return 0;
    //         …
    // ```
    //
    // (builtin/pull.c:976-996.) More than one merge head is *never* a
    // fast-forward, however the heads are related: there is one `HEAD` to move
    // and several places to move it to. So `pull <remote> <a> <b>` is divergent
    // by construction, and reaches the refusal below even when both heads are
    // descendants of the branch — which is the only route to that refusal that
    // needs no diverged branch at all. Otherwise: is the one fetched head a
    // descendant of `HEAD`? When it is, a rebase would replay nothing, so git
    // forces `opt_ff = "--ff-only"` and runs the *merge* (`ran_ff`), never
    // starting the rebase.
    let can_ff = merge_heads.len() == 1
        && repo
            .merge_base(commit_of(merge_heads[0].0), head_id)
            .map(|base| base.detach() == head_id)
            .unwrap_or(false);

    // `divergent = !can_ff && !already_up_to_date`: a branch that is merely
    // *ahead* of the fetched head has not diverged, and needs no policy.
    let divergent = !can_ff && !already_up_to_date;

    // ```c
    // /* ff-only takes precedence over rebase */
    // if (opt_ff && !strcmp(opt_ff, "--ff-only")) {
    //         if (divergent)
    //                 die_ff_impossible();
    //         opt_rebase = REBASE_FALSE;
    // }
    // ```
    //
    // (builtin/pull.c:1141-1146.) The refusal belongs to `pull`, not to the
    // `merge` it would otherwise delegate to: dying here is what leaves
    // `ORIG_HEAD` pointing where it did before, because nothing that writes it
    // has run yet.
    if opt_ff == Some("--ff-only") {
        if divergent {
            crate::advice::ff_impossible(&repo);
            eprintln!("fatal: Not possible to fast-forward, aborting.");
            return Ok(ExitCode::from(128));
        }
        rebasing = false;
    }

    // `cmd_pull()`'s divergence gate. With neither an `--ff…` flag nor `pull.ff`,
    // and with the rebase policy left unspecified by both the command line and
    // config, git refuses to pick an integration strategy for a diverged branch —
    // it does not quietly merge.
    if opt_ff.is_none() && rebase_unspecified && divergent {
        show_advice_pull_non_ff();
        eprintln!("fatal: Need to specify how to reconcile divergent branches.");
        return Ok(ExitCode::from(128));
    }

    if rebasing && !can_ff {
        // Rebase the current branch onto the fetched upstream, forwarding the
        // knobs the ported rebase accepts.
        //
        // ```c
        // if (opt_rebase == REBASE_MERGES)
        //         strvec_push(&cmd.args, "--rebase-merges");
        // else if (opt_rebase == REBASE_INTERACTIVE)
        //         strvec_push(&cmd.args, "--interactive");
        // ```
        //
        // (builtin/pull.c:886-889.) The two rebase flavours are mutually
        // exclusive and neither is a mode `pull` implements itself: both are one
        // argument handed to `git rebase`, which owns the todo list either way.
        // `--interactive` with the sequence editor accepting the generated todo
        // unchanged replays exactly what a plain rebase would.
        let mut rebase_args: Vec<String> = Vec::new();
        if rebase_mode == RebaseMode::Merges {
            rebase_args.push("--rebase-merges".into());
        } else if rebase_mode == RebaseMode::Interactive {
            rebase_args.push("--interactive".into());
        }
        if let Some(s) = &strategy {
            rebase_args.push("--strategy".into());
            rebase_args.push(s.clone());
        }
        for x in &strategy_opts {
            rebase_args.push("--strategy-option".into());
            rebase_args.push(x.clone());
        }
        if let Some(opt) = &gpg_sign {
            rebase_args.push(opt.clone());
        }
        if signoff {
            rebase_args.push("--signoff".into());
        }
        // `run_rebase()` warns only for the positive spelling, and forwards
        // neither: a rebase has no merge head to check a signature on.
        if verify_signatures == Some("--verify-signatures") {
            eprintln!("warning: ignoring --verify-signatures for rebase");
        }
        // A clean tree makes autostash a no-op; a dirty tree was already gated by
        // the pre-fetch `require_clean_work_tree()` above unless autostash is on,
        // in which case the rebase port stashes it itself.
        if autostash_wanted(&repo, autostash)? {
            rebase_args.push("--autostash".into());
        }
        // `run_rebase()` pushes `opt_diffstat` verbatim. `git rebase` knows only
        // `-n`/`--stat`/`--no-stat`, so `--summary`/`--compact-summary` reach it
        // as unknown options and fail there, as they do for git.
        if let Some(d) = diffstat {
            rebase_args.push(d.to_string());
        }
        // `argv_push_verbosity(&args)` in `run_rebase()`: the accumulated `-q`/
        // `-v` count reaches the integration step, which is what makes
        // `pull --quiet` quiet rather than only quieting the fetch.
        argv_push_verbosity(&mut rebase_args, verbosity);
        // git's `cmd_pull()` rejects both of these ahead of the rebase, since a
        // rebase has nowhere to put them.
        if squash.is_some() {
            crate::git_fatal!("--squash is incompatible with --rebase");
        }
        if allow_unrelated {
            crate::git_fatal!("--allow-unrelated-histories is incompatible with --rebase");
        }
        // `get_rebase_newbase_and_upstream()` (builtin/pull.c:725-743) and `run_rebase()`'s
        // `--onto <newbase> <upstream>` (:552-554): the new base is always the fetched head,
        // which is what the `rebase (start): checkout <oid>` reflog entry records; the
        // upstream is the fork point unless it is the octopus merge base of `HEAD`, the
        // fetched head and itself, i.e. unless the upstream was never rewound past it.
        let (newbase, upstream) =
            get_rebase_newbase_and_upstream(&repo, curr_head_for_rebase(&repo)?, merge_heads[0].0, rebase_fork_point)?;
        rebase_args.push("--onto".into());
        rebase_args.push(newbase.to_string());
        rebase_args.push(upstream.to_string());
        return super::rebase(&rebase_args);
    }

    // Resolve the fast-forward policy git's `config_get_ff()` computes for pull:
    // a CLI flag wins; else pull.ff (which overrides merge.ff) is forwarded to
    // `merge`; else nothing is forwarded and `merge` reads merge.ff itself.
    let ff_flag: Option<&str> = match opt_ff {
        // ```c
        // if (can_ff) { free(opt_ff); opt_ff = xstrdup("--ff-only"); ret = run_merge(); }
        // ```
        //
        // (builtin/pull.c:1164-1169.) A rebase that reaches here can fast-forward,
        // so git runs the merge with `--ff-only` and never starts the rebase.
        _ if rebasing => Some("--ff-only"),
        other => other,
    };

    // Delegate the fast-forward, --no-ff/diverged merge, dirty check,
    // worktree/index update and git-identical stdout to the ported `merge`,
    // forwarding the resolved ff policy and any diffstat preference.
    let mut merge_args: Vec<String> = Vec::new();
    if let Some(f) = ff_flag {
        merge_args.push(f.to_string());
    }
    // git's pull hands `--no-verify` to the merge only; the rebase path never
    // sees it (`builtin/pull.c` pushes it in `run_merge`).
    if no_verify {
        merge_args.push("--no-verify".into());
    }
    // `run_merge()` pushes both `OPT_PASSTHRU` slots verbatim, and the merge port
    // implements both — `--[no-]verify-signatures` / `merge.verifySignatures` and
    // `-S`/`--gpg-sign` over `crate::gitsig`.
    if let Some(opt) = verify_signatures {
        merge_args.push(opt.to_string());
    }
    // `run_merge()` pushes `opt_signoff`, then `opt_strategies` and
    // `opt_strategy_opts` verbatim, then `opt_gpg_sign` (builtin/pull.c:541-560).
    // These were refused here until the merge port grew `-s recursive/subtree`
    // and the `-X` whitespace rules; `merge` now parses all three, so pull
    // forwards them and lets `merge` decide what it does not implement — which
    // is what git does, and keeps a single refusal site instead of two.
    if signoff {
        merge_args.push("--signoff".into());
    }
    if let Some(s) = &strategy {
        merge_args.push("--strategy".into());
        merge_args.push(s.clone());
    }
    for x in &strategy_opts {
        merge_args.push("--strategy-option".into());
        merge_args.push(x.clone());
    }
    if let Some(opt) = &gpg_sign {
        merge_args.push(opt.clone());
    }
    // `run_merge()` pushes `opt_diffstat` verbatim.
    if let Some(d) = diffstat {
        merge_args.push(d.to_string());
    }
    // `argv_push_verbosity(&args)` in `run_merge()`. Without this the merge
    // printed its `Updating …`/`Fast-forward`/diffstat block even under
    // `pull --quiet`, where only the fetch had been silenced.
    argv_push_verbosity(&mut merge_args, verbosity);
    match squash {
        Some(true) => merge_args.push("--squash".into()),
        Some(false) => merge_args.push("--no-squash".into()),
        None => {}
    }
    merge_args.extend(merge_passthru.iter().cloned());
    if allow_unrelated {
        merge_args.push("--allow-unrelated-histories".into());
    }
    // `run_merge()` is `run_command()` of a `git merge` child (builtin/pull.c:
    // 521-570), and that child starts with `repo_config(the_repository,
    // git_merge_config, …)` (builtin/merge.c:1400) like any other `git merge`.
    // The in-process merge below skips the dispatcher that runs that callback, so
    // it is run here: a `merge.autoStash` or `commit.gpgSign` the child would
    // refuse ends the pull after the fetch, at the child's 128, which `cmd_pull()`
    // returns as its own status.
    if let Err(rejection) = crate::cmd_config::validate_merge(&repo) {
        return Err(rejection.into_error());
    }
    // `run_merge()` forwards the autostash choice and lets `git merge` do the
    // stashing, which is why a dirty tree is fine on the merge path.
    match autostash {
        Some(true) => merge_args.push("--autostash".into()),
        Some(false) => merge_args.push("--no-autostash".into()),
        None if autostash_wanted(&repo, None)? => merge_args.push("--autostash".into()),
        None => {}
    }
    // `run_merge()` ends with a literal `FETCH_HEAD` (builtin/pull.c): the merge
    // re-reads the file, so it sees every for-merge head — an octopus when the
    // pull asked for several — and names them the way the fetch described them.
    merge_args.push("FETCH_HEAD".into());
    super::merge(&merge_args)
}

/// `die_resolve_conflict("pull")` / `die_conclude_merge()` (advice.c), which
/// `cmd_pull()` reaches before the fetch.
///
/// An unmerged index is the first test and wins over the second, so a conflicted
/// merge in progress is reported as unresolved conflicts rather than as an
/// unfinished merge. Both exit 128.
fn refuse_unfinished_merge(repo: &gix::Repository) -> Result<Option<ExitCode>> {
    let snap = repo.config_snapshot();
    // `repo_read_index_unmerged()` reads through `do_read_index()`, which takes a missing
    // index as empty and `die()`s on one it cannot read (read-cache.c:2245, :2347), ahead
    // of both refusals — so the failure is let out, and `run_command` words it as git does.
    let unmerged = repo.index_or_empty()?.entries().iter().any(|e| e.stage_raw() != 0);
    if unmerged {
        eprintln!("error: Pulling is not possible because you have unmerged files.");
        if snap.boolean("advice.resolveConflict") != Some(false) {
            eprintln!("hint: Fix them up in the work tree, and then use 'git add/rm <file>'");
            eprintln!("hint: as appropriate to mark resolution and make a commit.");
        }
        eprintln!("fatal: Exiting because of an unresolved conflict.");
        return Ok(Some(ExitCode::from(128)));
    }
    if repo.git_dir().join("MERGE_HEAD").exists() {
        eprintln!("error: You have not concluded your merge (MERGE_HEAD exists).");
        if snap.boolean("advice.resolveConflict") != Some(false) {
            eprintln!("hint: Please, commit your changes before merging.");
        }
        eprintln!("fatal: Exiting because of unfinished merge.");
        return Ok(Some(ExitCode::from(128)));
    }
    Ok(None)
}

/// `show_advice_pull_non_ff()` (builtin/pull.c): what to do about a diverged
/// branch, printed before the refusal unless `advice.diverging` is off.
fn show_advice_pull_non_ff() {
    // `advise()`, not `advise_if_enabled()` (builtin/pull.c:840-853, advice.c:124).
    // This block is deliberately ungated: it is the whole answer to the refusal
    // it precedes, so neither `advice.diverging`, `--no-advice` nor `GIT_ADVICE=0`
    // suppresses it. `die_ff_impossible()`'s hint, three lines further down the
    // same file, *is* `advise_if_enabled(ADVICE_DIVERGING, …)` — the two are a
    // matched pair, and only one of them can be turned off.
    //
    // The framing is `vadvise()`'s, not a hand-written `hint: ` prefix: each
    // line — the prefix included — is wrapped in `color.advice.hint` (default
    // yellow) whenever `want_color_stderr(advice_use_color)` says so
    // (advice.c:41-47, :106-118). Printing the lines directly meant
    // `git -c color.advice=always pull` came out uncolored.
    crate::advice::print_hint(concat!(
        "You have divergent branches and need to specify how to reconcile them.\n",
        "You can do so by running one of the following commands sometime before\n",
        "your next pull:\n",
        "\n",
        "  git config pull.rebase false  # merge\n",
        "  git config pull.rebase true   # rebase\n",
        "  git config pull.ff only       # fast-forward only\n",
        "\n",
        "You can replace \"git config\" with \"git config --global\" to set a default\n",
        "preference for all repositories. You can also pass --rebase, --no-rebase,\n",
        "or --ff-only on the command line to override the configured default per\n",
        "invocation.\n",
    ));
}

/// `config_autostash()`: the CLI flag wins, else `pull.autoStash` — which
/// overrides `rebase.autoStash` for a pull — else `rebase.autoStash`, else off.
fn autostash_wanted(repo: &gix::Repository, cli: Option<bool>) -> Result<bool> {
    Ok(match cli {
        Some(v) => v,
        None => {
            let snap = repo.config_snapshot();
            snap.boolean("pull.autoStash")
                .or_else(|| snap.boolean("rebase.autoStash"))
                == Some(true)
        }
    })
}

/// `curr_head` as `cmd_pull()` re-reads it after the fetch (builtin/pull.c:1093).
fn curr_head_for_rebase(repo: &gix::Repository) -> Result<gix::ObjectId> {
    Ok(repo.head_id()?.detach())
}

/// `get_tracking_branch()` (builtin/pull.c:609-640): the remote-tracking ref the default
/// `refs/heads/<b>` -> `refs/remotes/<remote>/<b>` mapping gives the source of `refspec`,
/// or nothing for a source outside `refs/heads/`.
fn get_tracking_branch(remote: &str, refspec: &str) -> Option<String> {
    // `refspec_item_init_fetch()` already validated the spec; its `src` is the part
    // before the colon, without the force `+` or the negative `^`.
    let spec = refspec.strip_prefix('+').unwrap_or(refspec);
    let spec = spec.strip_prefix('^').unwrap_or(spec);
    let src = spec.split_once(':').map_or(spec, |(src, _)| src);
    let src = if src.is_empty() || src == "HEAD" {
        "HEAD"
    } else if let Some(rest) = src.strip_prefix("heads/") {
        rest
    } else if let Some(rest) = src.strip_prefix("refs/heads/") {
        rest
    } else if src.starts_with("refs/") || src.starts_with("tags/") || src.starts_with("remotes/") {
        ""
    } else {
        src
    };
    if src.is_empty() {
        return None;
    }
    if remote == "." {
        Some(format!("refs/heads/{src}"))
    } else {
        Some(format!("refs/remotes/{remote}/{src}"))
    }
}

/// `get_upstream_branch()` (builtin/pull.c:578-600): the current branch's upstream
/// remote-tracking ref, provided `remote` (or the default remote when none is given)
/// is the remote `remote_for_branch()` names for the branch.
fn get_upstream_branch(repo: &gix::Repository, branch: &str, remote: Option<&str>) -> Option<String> {
    use gix::bstr::ByteSlice;
    let short = branch.strip_prefix("refs/heads/")?;
    let configured = crate::config::multi_values(repo, &format!("branch.{short}.remote")).into_iter().last();
    let branch_remote = configured.unwrap_or_else(|| "origin".to_string());
    match remote {
        Some(name) if name != branch_remote => return None,
        // `remote_get(NULL)` is the branch's remote, which must be a valid remote.
        None if configured_remote_missing(repo, &branch_remote) => return None,
        _ => {}
    }
    let full: &gix::refs::FullNameRef = branch.try_into().ok()?;
    let tracking = repo.branch_remote_tracking_ref_name(full, gix::remote::Direction::Fetch)?.ok()?;
    Some(tracking.as_bstr().to_str_lossy().into_owned())
}

/// `!valid_remote(remote_get(NULL))`: a default remote with no URL configured.
fn configured_remote_missing(repo: &gix::Repository, name: &str) -> bool {
    name != "." && crate::config::multi_values(repo, &format!("remote.{name}.url")).is_empty()
}

/// `get_rebase_fork_point()` (builtin/pull.c:646-683): `git merge-base --fork-point
/// <remote-tracking ref> <current branch>` run with its stderr discarded, so any failure,
/// a `die()` included, is simply no fork point.
fn get_rebase_fork_point(repo: &gix::Repository, remote: Option<&str>, refspec: Option<&str>) -> Option<gix::ObjectId> {
    let branch = repo.head_name().ok().flatten()?;
    let branch = branch.as_bstr().to_string();
    let remote_branch = match refspec {
        Some(spec) => get_tracking_branch(remote?, spec)?,
        None => get_upstream_branch(repo, &branch, remote)?,
    };
    let head = repo.find_reference(branch.as_str()).ok()?.into_fully_peeled_id().ok()?.detach();
    super::rebase::get_fork_point(repo, &remote_branch, head).ok().flatten()
}

/// `get_rebase_newbase_and_upstream()` (builtin/pull.c:725-743) with its
/// `get_octopus_merge_base()` (:690-718): the commit list is built by prepending, so the
/// fold starts from the fork point, then the fetched head, then `curr_head`; the first
/// head left after `reduce_heads_replace()` is the octopus merge base.
fn get_rebase_newbase_and_upstream(
    repo: &gix::Repository,
    curr_head: gix::ObjectId,
    merge_head: gix::ObjectId,
    fork_point: Option<gix::ObjectId>,
) -> Result<(gix::ObjectId, gix::ObjectId)> {
    let commit_of = |id: gix::ObjectId| -> gix::ObjectId {
        repo.find_object(id)
            .ok()
            .and_then(|object| object.peel_to_kind(gix::objs::Kind::Commit).ok())
            .map_or(id, |commit| commit.id)
    };
    let mut fork_point = fork_point;
    if let Some(fp) = fork_point {
        let revs = [fp, commit_of(merge_head), commit_of(curr_head)];
        if let Some(bases) = super::merge_base::octopus_bases(repo, &revs)?.ok().flatten() {
            if let Ok(reduced) = super::merge_base::reduce_heads(repo, &bases)? {
                if reduced.first() == Some(&fp) {
                    fork_point = None;
                }
            }
        }
    }
    Ok((merge_head, fork_point.unwrap_or(merge_head)))
}

/// `require_clean_work_tree()` (wt-status.c), as `cmd_pull()` calls it before the
/// fetch when it is going to rebase:
///
/// ```text
/// error: cannot pull with rebase: You have unstaged changes.
/// error: Please commit or stash them.
/// ```
///
/// `Some(exit)` when the tree is dirty — git's `gently == 0`, so it exits 128 —
/// and `None` when the pull may proceed. The unmerged paths `refresh_index()`
/// announces are printed first, on stdout, as they are for the rebase.
fn require_clean_work_tree(repo: &gix::Repository, action: &str) -> Result<Option<ExitCode>> {
    // Its refresh writes the index back when that moved stat data or an entry is racily
    // clean (wt-status.c:2794-2798).
    super::status::refresh_and_update_index_if_able(repo, false)?;
    let (unstaged, staged, conflicts) = super::rebase::dirty_state(repo)?;
    for path in &conflicts {
        println!("{path}: needs merge");
    }
    if !unstaged && !staged {
        return Ok(None);
    }
    if unstaged {
        eprintln!("error: cannot {action}: You have unstaged changes.");
        if staged {
            eprintln!("error: additionally, your index contains uncommitted changes.");
        }
    } else {
        eprintln!("error: cannot {action}: Your index contains uncommitted changes.");
    }
    eprintln!("error: Please commit or stash them.");
    Ok(Some(ExitCode::from(128)))
}

/// `die_no_merge_candidates()` (builtin/pull.c): the block git prints when the
/// current branch has no upstream to pull from, exit 1.
///
/// `branch` is the current branch's short name, or `None` on a detached `HEAD`,
/// which git reports as not being on a branch at all. The remote is named only
/// when the repository has exactly one — `get_only_remote()` — and is the
/// placeholder `<remote>` otherwise.
fn no_merge_candidates(repo: &gix::Repository, branch: Option<&str>, rebasing: bool) -> ExitCode {
    let integration = if rebasing {
        "Please specify which branch you want to rebase against."
    } else {
        "Please specify which branch you want to merge with."
    };
    match branch {
        None => {
            eprintln!("You are not currently on a branch.");
            eprintln!("{integration}");
            eprintln!("See git-pull(1) for details.");
            eprintln!();
            eprintln!("    git pull <remote> <branch>");
            eprintln!();
        }
        Some(branch) => {
            // ```c
            // if (for_each_remote(get_only_remote, &remote_name) || !remote_name)
            //         remote_name = _("<remote>");
            // ```
            //
            // (builtin/pull.c:344-346.) The remote *list* is not quite the
            // configured one on the rebase path: `get_rebase_fork_point()` runs
            // first (builtin/pull.c:1083) and reaches `remote_get(NULL)` through
            // `get_upstream_branch()` (:586), which materialises the default
            // remote — the literal name `origin` — in that list whether or not
            // the repository configures it. So `pull --rebase` in a repository
            // with no remotes at all suggests `origin/<branch>` and a plain
            // `pull` in the same repository suggests `<remote>/<branch>`.
            // Verified against stock 2.55.0 both ways in a fresh repository with
            // one commit and no remote.
            let mut names: Vec<String> = repo
                .remote_names()
                .iter()
                .map(ToString::to_string)
                .collect();
            if rebasing && !names.iter().any(|n| n == "origin") {
                names.push("origin".to_string());
            }
            let remote = match names.len() {
                1 => names.remove(0),
                _ => "<remote>".to_string(),
            };
            eprintln!("There is no tracking information for the current branch.");
            eprintln!("{integration}");
            eprintln!("See git-pull(1) for details.");
            eprintln!();
            eprintln!("    git pull <remote> <branch>");
            eprintln!();
            eprintln!("If you wish to set tracking information for this branch you can do so with:");
            eprintln!();
            eprintln!("    git branch --set-upstream-to={remote}/<branch> {branch}");
            eprintln!();
        }
    }
    ExitCode::FAILURE
}

/// `pull_into_void()` (builtin/pull.c): integrate `merge_head` into an unborn
/// branch.
///
/// git treats the index as based on the empty tree and fast-forwards to the
/// fetched head, so work already added on the unborn branch is not lost and an
/// untracked file in the way still refuses, then points `HEAD` at it with an
/// `initial pull` reflog entry.
fn pull_into_void(
    repo: &gix::Repository,
    merge_head: gix::ObjectId,
    curr_head: Option<gix::ObjectId>,
    verify_signatures: bool,
    quiet: bool,
) -> Result<ExitCode> {
    use gix::bstr::BStr;

    // `if (opt_verify_signatures)` (builtin/pull.c:467). The test is on the
    // `OPT_PASSTHRU` slot being set at all, and `--no-verify-signatures` sets it
    // too — so on this one path the negation *enables* the check. That is git's
    // behaviour, not a transcription slip; the merge path never sees it because
    // there the whole string is handed to `git merge`, which reads the spelling.
    if verify_signatures {
        // `gpg.minTrustLevel` moves the floor into `check_signature()` itself,
        // so git clears its own `TRUST_MARGINAL` test when the key is set
        // (builtin/pull.c:247-249).
        let check_trust = repo.config_snapshot().string("gpg.minTrustLevel").is_none();
        if let Some(code) = super::merge::verify_merge_signature(repo, merge_head, quiet, check_trust)? {
            return Ok(code);
        }
    }

    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

    let empty_tree = gix::ObjectId::empty_tree(repo.object_hash());
    let target_tree = repo.find_object(merge_head)?.peel_to_tree()?.id;
    // `checkout_fast_forward()` reads the index file itself (`repo_read_index()`),
    // so a missing one is empty. Falling back to `HEAD`'s tree would be wrong once
    // a `<branch>:<branch>` fetch has given the unborn branch a commit: the index
    // would already list what the worktree does not have, and nothing got written.
    let index = (*repo.index_or_empty()?).clone();
    let should_interrupt = std::sync::atomic::AtomicBool::new(false);
    let labels = gix::merge::blob::builtin_driver::text::Labels {
        ancestor: Some(BStr::new(b"empty tree")),
        current: Some(BStr::new(b"HEAD")),
        other: Some(BStr::new(b"FETCH_HEAD")),
    };
    let merged = crate::merge_apply::three_way_merge_guarded(
        repo,
        empty_tree,
        empty_tree,
        target_tree,
        &index,
        labels,
        &should_interrupt,
        false,
        &crate::merge_apply::StrategyOptions::default(),
        empty_tree,
    )?;
    let applied = match merged {
        crate::merge_apply::Merged::Applied(applied) => applied,
        // `checkout_fast_forward()` refused: nothing on disk moved and `HEAD`
        // stays unborn.
        crate::merge_apply::Merged::Refused(clobber) => {
            clobber.report("merge");
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut new_index = applied.index;
    crate::index_racy::write(repo, &mut new_index)?;

    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "initial pull".into(),
            },
            // `refs_update_ref(..., "HEAD", merge_head, curr_head, ...)`
            // (builtin/pull.c:490): the old value is `HEAD` as the fetch left it —
            // still unborn, or the commit a `<branch>:<branch>` fetch wrote there.
            expected: match curr_head {
                Some(id) => PreviousValue::MustExistAndMatch(gix::refs::Target::Object(id)),
                None => PreviousValue::MustNotExist,
            },
            new: gix::refs::Target::Object(merge_head),
        },
        name: "HEAD".try_into().map_err(|e| anyhow::anyhow!("invalid ref name HEAD: {e}"))?,
        deref: true,
    })?;
    Ok(ExitCode::SUCCESS)
}

/// `argv_push_verbosity()` (builtin/pull.c:125-134): `opt_verbosity` as that
/// many `-v` or `-q`.
fn argv_push_verbosity(args: &mut Vec<String>, verbosity: i32) {
    let switch = if verbosity > 0 { "-v" } else { "-q" };
    for _ in 0..verbosity.unsigned_abs() {
        args.push(switch.to_string());
    }
}
