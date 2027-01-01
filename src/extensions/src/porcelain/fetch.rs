use anyhow::Result;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::num::NonZeroU32;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{Category, FullName, Target, TargetRef};

use gix::remote::fetch::refs::update::Mode;
use gix::remote::fetch::{RefLogMessage, Shallow, Status, Tags};

/// `git fetch [<options>] [<remote> [<refspec>...]]` — download objects and
/// update the remote-tracking refs, backed by gitoxide's blocking fetch.
///
/// Supported forms:
///   * `git fetch`                    → fetch the branch's remote, else the default remote
///   * `git fetch <remote>`           → fetch a named remote (or a bare URL)
///   * `git fetch <remote> <refspec>…`→ fetch explicit refspecs (override configured)
///   * `--all`                        → fetch every configured remote
///   * `-m`/`--multiple`              → treat all positionals as remotes and fetch each
///   * `-t`/`--tags`                  → also fetch all tags (`refs/tags/*:refs/tags/*`)
///   * `-n`/`--no-tags`               → disable automatic tag following
///   * `-p`/`--prune`                 → delete tracking refs no longer on the remote
///   * `-P`/`--prune-tags`            → add the tags refspec and (with `-p`) prune stale tags
///   * `-f`/`--force`                 → force updates (treat every refspec as `+`)
///   * `--depth <n>`/`--deepen <n>`/`--unshallow` → shallow-clone history controls
///   * `--shallow-since <time>`       → set the shallow boundary at a cutoff date
///   * `--shallow-exclude <ref>`      → exclude history reachable from a ref (repeatable)
///   * `-v`/`--verbose`, `-q`/`--quiet`, `--dry-run` (and their `--no-…` negations)
///   * `--porcelain`                  → machine-readable `<flag> <old> <new> <ref>` on stdout
///   * `--write-fetch-head`/`--no-write-fetch-head`, `-a`/`--append` → `.git/FETCH_HEAD`
///   * `--progress`/`--no-progress`   → force/suppress the `remote: ` lines and the `Receiving objects`,
///     `Resolving deltas` or `Unpacking objects` meters (see [`super::fetch_progress`])
///   * `--show-forced-updates`/`--no-show-forced-updates` → the `(forced update)` note
///   * `--prefetch`                   → rewrite every refspec into `refs/prefetch/…`
///   * `--stdin`                      → read additional refspecs from standard input
///   * `-u`/`--update-head-ok`        → allow updating the ref `HEAD` points at
///   * `-k`/`--keep`, `--no-keep`     → keep the received pack even below `fetch.unpackLimit`
///   * `--write-commit-graph`         → write the commit-graph after fetching
///   * `--recurse-submodules[=yes|no]`, `-j`/`--jobs <n>` → fetch in populated submodules
///   * `--upload-pack <path>`         → run `<path>` instead of `git-upload-pack` on the other end
///   * `-o`/`--server-option <opt>`   → protocol-v2 `server-option=<opt>` line (repeatable;
///     `--no-server-option` clears the list)
///   * `--refmap <refspec>`           → map the command-line refspecs' results with `<refspec>`
///     instead of the remote's configured ones (repeatable; `--refmap=''` stores nowhere)
///   * `--negotiation-restrict <rev>` (alias `--negotiation-tip`) → seed the `have` walk with only
///     these commits; the argument may be a rev or a glob on ref names (repeatable)
///   * `--negotiation-include <rev>`  → send these commits as `have` whatever the algorithm picks
///     (repeatable); `remote.<name>.negotiationInclude` supplies the default
///   * `--negotiate-only`             → print the common commits and fetch nothing
///   * `--atomic`                     → apply every ref update in one transaction, or none of them
///   * `--refetch`                    → send no `have` at all and refetch as a fresh clone would
///   * `--auto-maintenance`/`--auto-gc` (on by default) → `maintenance run --auto` on the way out
///
/// Config-supplied defaults (overridden by the matching flag, git precedence
/// CLI > config > built-in default):
///   * `fetch.prune`              → behave as `--prune`
///   * `fetch.pruneTags`          → behave as `--prune-tags`
///   * `fetch.all`                → behave as `--all` when no remote is named
///   * `fetch.showForcedUpdates`  → default for `--show-forced-updates`
///   * `fetch.writeCommitGraph`   → default for `--write-commit-graph`
///   * `fetch.recurseSubmodules`  → default for `--recurse-submodules`
///   * `fetch.parallel`           → default for `-j`/`--jobs`
///   * `fetch.output`             → `compact` abbreviates the `<from> -> <to>` columns
///   * `remote.<name>.uploadpack` → default for `--upload-pack`
///   * `remote.<name>.serverOption` → default set of `-o`/`--server-option` values
///   * `remote.<name>.negotiationInclude` → default set of `--negotiation-include` tips
///
/// The transfer-side object check, which has no flag at all
/// (`fetch_pack_fsck_config()`, `fetch-pack.c:1954`, and [`fsck_fetched`]):
///   * `fetch.fsckObjects`, falling back to `transfer.fsckObjects` → lint every
///     object the pack delivered before a ref moves, killing the fetch on the
///     first error with `index-pack`'s own two `fatal:` lines
///   * `fetch.fsck.<msg-id>`      → that message's severity for this fetch only;
///     it never falls back on `fsck.<msg-id>`
///   * `fetch.fsck.skipList`      → object ids whose messages are dropped
///   * `core.bigFileThreshold`    → which blobs the check sees as streamed, and
///     so whether `gitmodulesLarge` can fire
///
/// Command-line refspecs go through git's two-stage match (`get_ref_map` in
/// `builtin/fetch.c`): the refspecs on the command line select the refs, and
/// the remote's configured refspecs — or `--refmap` — then map *only those*
/// onto local tracking refs. That second stage is why `git fetch origin main`
/// still updates `refs/remotes/origin/main`; those opportunistic updates are
/// reported in the summary but contribute no `FETCH_HEAD` row, exactly as
/// git's `FETCH_HEAD_IGNORE` does.
///
/// The per-ref summary is written to stderr in `git fetch` layout (`From <url>`
/// header plus one aligned line per changed or pruned ref), or to stdout in the
/// machine-readable layout under `--porcelain`. Options that require substrate
/// gitoxide's high-level fetch does not expose are rejected rather than silently
/// ignored: `--filter` and `--set-upstream`.
///
/// When the remote is itself shallow it offers refs that reach shallow roots we don't have.
/// Adopting those roots would rewrite `.git/shallow`, so by default each such ref is left
/// alone and warned about, exactly as git's `update_shallow()` decides; `--update-shallow`
/// takes the roots the fetched refs actually need and adds them to the boundary instead.
///
/// Automatic tag following is two-pass, and both passes are visible in the
/// output: `get_ref_map()` proposes the tags whose objects the refspecs are
/// already bringing in, and `backfill_tags()` re-examines the rest once the pack
/// has landed, appending whatever it recovers behind every other row. Under
/// `--dry-run` nothing is written, so the second pass re-proposes the first
/// pass's tags as well and git prints those rows twice. See [`backfilled_tags`].
/// `--dry-run` still downloads the pack and skips only the ref writes, so the
/// second pass can still tell a backfilled tag from one whose object nobody sent.
///
/// `-4`/`--ipv4` and `-6`/`--ipv6` are git's `transport_family`: they restrict address
/// resolution for `git://` and `http(s)://` and become `ssh`'s `-4`/`-6`, and are forwarded
/// into a submodule fetch the way `add_options_to_argv()` forwards them. A `file://` remote
/// opens no socket and ignores them, as git does.
// The final `take_value!` expansion bumps the `i` cursor that no later arm reads;
// the write is needed by every other expansion, so it can't be removed.
#[allow(unused_assignments)]
/// `git fetch`'s usage block, byte-for-byte from stock git 2.55.0, printed on stdout
/// for `-h` with exit 0 — `parse-options` answers it before anything else.
pub(super) const USAGE: &str = "usage: git fetch [<options>] [<repository> [<refspec>...]]\n   or: git fetch [<options>] <group>\n   or: git fetch --multiple [<options>] [(<repository>|<group>)...]\n   or: git fetch --all [<options>]\n\n    -v, --[no-]verbose    be more verbose\n    -q, --[no-]quiet      be more quiet\n    --[no-]all            fetch from all remotes\n    --[no-]set-upstream   set upstream for git pull/fetch\n    -a, --[no-]append     append to .git/FETCH_HEAD instead of overwriting\n    --[no-]atomic         use atomic transaction to update references\n    --[no-]upload-pack <path>\n                          path to upload pack on remote end\n    -f, --[no-]force      force overwrite of local reference\n    -m, --[no-]multiple   fetch from multiple remotes\n    -t, --[no-]tags       fetch all tags and associated objects\n    -n                    do not fetch all tags (--no-tags)\n    -j, --[no-]jobs <n>   number of submodules fetched in parallel\n    --[no-]prefetch       modify the refspec to place all refs within refs/prefetch/\n    -p, --[no-]prune      prune remote-tracking branches no longer on remote\n    -P, --[no-]prune-tags prune local tags no longer on remote and clobber changed tags\n    --[no-]recurse-submodules[=<on-demand>]\n                          control recursive fetching of submodules\n    --[no-]dry-run        dry run\n    --[no-]porcelain      machine-readable output\n    --[no-]write-fetch-head\n                          write fetched references to the FETCH_HEAD file\n    -k, --[no-]keep       keep downloaded pack\n    -u, --[no-]update-head-ok\n                          allow updating of HEAD ref\n    --[no-]progress       force progress reporting\n    --[no-]depth <depth>  deepen history of shallow clone\n    --[no-]shallow-since <time>\n                          deepen history of shallow repository based on time\n    --[no-]shallow-exclude <ref>\n                          deepen history of shallow clone, excluding ref\n    --[no-]deepen <n>     deepen history of shallow clone\n    --unshallow           convert to a complete repository\n    --refetch             re-fetch without negotiating common commits\n    --[no-]update-shallow accept refs that update .git/shallow\n    --refmap <refmap>     specify fetch refmap\n    -o, --[no-]server-option <server-specific>\n                          option to transmit\n    -4, --ipv4            use IPv4 addresses only\n    -6, --ipv6            use IPv6 addresses only\n    --[no-]negotiation-restrict <revision>\n                          report that we have only objects reachable from this object\n    --[no-]negotiation-tip <revision>\n                          alias of --negotiation-restrict\n    --[no-]negotiation-include <revision>\n                          ensure this ref is always sent as a negotiation have\n    --[no-]negotiate-only do not fetch a packfile; instead, print ancestors of negotiation tips\n    --[no-]filter <args>  object filtering\n    --[no-]auto-maintenance\n                          run 'maintenance --auto' after fetching\n    --[no-]auto-gc        run 'maintenance --auto' after fetching\n    --[no-]show-forced-updates\n                          check for forced-updates on all updated branches\n    --[no-]write-commit-graph\n                          write the commit-graph after fetching\n    --[no-]stdin          accept refspecs from stdin\n\n";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]submodule-prefix`, `--[no-]recurse-submodules-default`.
/// Captured byte-for-byte from stock git 2.55.0's `git fetch --help-all`.
pub(super) const USAGE_ALL: &str = r#"usage: git fetch [<options>] [<repository> [<refspec>...]]
   or: git fetch [<options>] <group>
   or: git fetch --multiple [<options>] [(<repository>|<group>)...]
   or: git fetch --all [<options>]

    -v, --[no-]verbose    be more verbose
    -q, --[no-]quiet      be more quiet
    --[no-]all            fetch from all remotes
    --[no-]set-upstream   set upstream for git pull/fetch
    -a, --[no-]append     append to .git/FETCH_HEAD instead of overwriting
    --[no-]atomic         use atomic transaction to update references
    --[no-]upload-pack <path>
                          path to upload pack on remote end
    -f, --[no-]force      force overwrite of local reference
    -m, --[no-]multiple   fetch from multiple remotes
    -t, --[no-]tags       fetch all tags and associated objects
    -n                    do not fetch all tags (--no-tags)
    -j, --[no-]jobs <n>   number of submodules fetched in parallel
    --[no-]prefetch       modify the refspec to place all refs within refs/prefetch/
    -p, --[no-]prune      prune remote-tracking branches no longer on remote
    -P, --[no-]prune-tags prune local tags no longer on remote and clobber changed tags
    --[no-]recurse-submodules[=<on-demand>]
                          control recursive fetching of submodules
    --[no-]dry-run        dry run
    --[no-]porcelain      machine-readable output
    --[no-]write-fetch-head
                          write fetched references to the FETCH_HEAD file
    -k, --[no-]keep       keep downloaded pack
    -u, --[no-]update-head-ok
                          allow updating of HEAD ref
    --[no-]progress       force progress reporting
    --[no-]depth <depth>  deepen history of shallow clone
    --[no-]shallow-since <time>
                          deepen history of shallow repository based on time
    --[no-]shallow-exclude <ref>
                          deepen history of shallow clone, excluding ref
    --[no-]deepen <n>     deepen history of shallow clone
    --unshallow           convert to a complete repository
    --refetch             re-fetch without negotiating common commits
    --[no-]submodule-prefix <dir>
                          prepend this to submodule path output
    --[no-]recurse-submodules-default <on-demand>
                          default for recursive fetching of submodules (lower priority than config files)
    --[no-]update-shallow accept refs that update .git/shallow
    --refmap <refmap>     specify fetch refmap
    -o, --[no-]server-option <server-specific>
                          option to transmit
    -4, --ipv4            use IPv4 addresses only
    -6, --ipv6            use IPv6 addresses only
    --[no-]negotiation-restrict <revision>
                          report that we have only objects reachable from this object
    --[no-]negotiation-tip <revision>
                          alias of --negotiation-restrict
    --[no-]negotiation-include <revision>
                          ensure this ref is always sent as a negotiation have
    --[no-]negotiate-only do not fetch a packfile; instead, print ancestors of negotiation tips
    --[no-]filter <args>  object filtering
    --[no-]auto-maintenance
                          run 'maintenance --auto' after fetching
    --[no-]auto-gc        run 'maintenance --auto' after fetching
    --[no-]show-forced-updates
                          check for forced-updates on all updated branches
    --[no-]write-commit-graph
                          write the commit-graph after fetching
    --[no-]stdin          accept refspecs from stdin

"#;

/// The short half of `builtin_fetch_options[]`: `-j <n>` and `-o <option>` take a
/// value, the rest are switches.
const SHORT_OPTS: crate::parseopt::Shorts<'static> = crate::parseopt::Shorts {
    flags: "vqafmtnpPku46h",
    values: "jo",
    optargs: "",
    number: false,
};

/// `cmd_fetch()`'s `struct option builtin_fetch_options[]` (builtin/fetch.c), in
/// table order, as [`super::resolve_long_aliased`] reads it.
///
/// `--unshallow`, `--refetch`, `--refmap` and `-4`/`-6` carry `PARSE_OPT_NONEG`,
/// so none of those has a `--no-` spelling.
pub(super) const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "verbose",                     neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "quiet",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "all",                         neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "set-upstream",                neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "append",                      neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "atomic",                      neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "upload-pack",                 neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "force",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "multiple",                    neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "tags",                        neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "jobs",                        neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "prefetch",                    neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "prune",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "prune-tags",                  neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "recurse-submodules",          neg: true,  arg: super::Arg::Optional },
    super::LongOpt { name: "dry-run",                     neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "porcelain",                   neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "write-fetch-head",            neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "keep",                        neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "update-head-ok",              neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "progress",                    neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "depth",                       neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "shallow-since",               neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "shallow-exclude",             neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "deepen",                      neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "unshallow",                   neg: false, arg: super::Arg::None },
    super::LongOpt { name: "refetch",                     neg: false, arg: super::Arg::None },
    super::LongOpt { name: "submodule-prefix",            neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "recurse-submodules-default",  neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "update-shallow",              neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "refmap",                      neg: false, arg: super::Arg::Required },
    super::LongOpt { name: "server-option",               neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "ipv4",                        neg: false, arg: super::Arg::None },
    super::LongOpt { name: "ipv6",                        neg: false, arg: super::Arg::None },
    super::LongOpt { name: "negotiation-restrict",        neg: true,  arg: super::Arg::Required },
    // `OPT_ALIAS(0, "negotiation-tip", "negotiation-restrict")`: `preprocess_options()`
    // copies the source entry over the alias, keeping only the alias's own name.
    super::LongOpt { name: "negotiation-tip",            neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "negotiation-include",         neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "negotiate-only",              neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "filter",                      neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "auto-maintenance",            neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "auto-gc",                     neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "show-forced-updates",         neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "write-commit-graph",          neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "stdin",                       neg: true,  arg: super::Arg::None },
];

/// The one `OPT_ALIAS()` group in `builtin_fetch_options[]`. `is_alias()`
/// (parse-options.c:471) reads it so `--negotiation-` does not report itself as
/// ambiguous between an alias and the option it aliases.
const ALIAS_GROUPS: &[&[&str]] = &[&["negotiation-tip", "negotiation-restrict"]];

pub fn fetch(args: &[String]) -> Result<ExitCode> {
    if args.iter().any(|a| a == "-h") {
        return Ok(super::show_usage(USAGE));
    }
    // `--help-all` renders `USAGE_FULL` — `USAGE` plus the hidden
    // `--submodule-prefix` and `--recurse-submodules-default`.
    // `parse_options_step()` *breaks* on `--` and `--end-of-options` one line
    // before it tests the name (parse-options.c:1112-1122), so the search stops
    // at the terminator; and because the test is a `strcmp`, no abbreviation
    // and no `=<value>` spelling reaches it.
    if args
        .iter()
        .take_while(|a| a.as_str() != "--" && a.as_str() != "--end-of-options")
        .any(|a| a == "--help-all")
    {
        return Ok(super::show_usage(USAGE_ALL));
    }
    let mut repo = crate::setup::discover()?;

    // Remote-tracking ref updates write reflogs; without a configured identity, seed
    // a synthesized system default so the reflog write can't fail (git does the same).
    crate::ensure_reflog_identity(&mut repo);

    // --- argument parsing -------------------------------------------------
    let mut opts = FetchOpts::default();
    // `repo_config(the_repository, git_fetch_config, &config)` runs before the options are
    // parsed, so its warnings come first whatever the command line asks for.
    opts.follow_remote_head = fetch_follow_remote_head(&repo);
    // `cmd_fetch()` builds the reflog action from the command line itself — `fetch`
    // followed by every argument — unless `GIT_REFLOG_ACTION` already named one.
    opts.reflog_action = std::env::var("GIT_REFLOG_ACTION").unwrap_or_else(|_| {
        let mut msg = String::from("fetch");
        for a in args {
            msg.push(' ');
            msg.push_str(a);
        }
        msg
    });
    // Tri-state so `fetch.all` can supply the default: `Some(true/false)` is an
    // explicit `--all`/`--no-all`, `None` defers to config (git precedence:
    // CLI > config > built-in default).
    let mut all_flag: Option<bool> = None;
    let mut multiple = false;
    // git's `verbosity`, which `add_options_to_argv()` hands to every
    // `fetch_multiple()` child as that many `-v` or a `-q`.
    let mut verbosity: i32 = 0;
    let mut positionals: Vec<&str> = Vec::new();

    // Shallow-boundary selectors that combine (git's `--shallow-exclude` is a
    // repeatable OPT_STRING_LIST → `deepen_not`, `--shallow-since` → `deepen_since`,
    // and the two may be given together). Accumulated here and resolved into a
    // single `Shallow` value after parsing.
    let mut shallow_exclude: Vec<BString> = Vec::new();
    let mut shallow_since: Option<gix::date::Time> = None;
    // git keeps `--depth`, `--deepen` and `--unshallow` in three separate variables and
    // cross-checks them after parsing (builtin/fetch.c:2666-2684), so these track which
    // of the three were given rather than only the boundary they collapse to.
    let mut depth_given = false;
    let mut depth_raw: Option<String> = None;
    let mut deepen_relative: Option<i64> = None;
    let mut unshallow = false;

    // `--stdin`: git appends the refspecs read from standard input to the ones
    // named on the command line, so the read is deferred until parsing is done.
    let mut read_stdin = false;
    // Tri-states resolved against config after parsing.
    let mut show_forced_updates: Option<bool> = None;
    let mut write_commit_graph: Option<bool> = None;
    let mut recurse_submodules: Option<Recurse> = None;
    let mut jobs: Option<usize> = None;
    // `--refmap` (repeatable). Kept as raw strings because an empty one is legal and doesn't parse.
    let mut refmap: Vec<String> = Vec::new();

    // Clustered short options (`-pv`, `-j2`, `-oopt`) are split the way
    // `parse_short_opt()` reads them one character at a time; the reflog action
    // above keeps the words as typed, as git's does.
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];
    let mut i = 0;
    while i < args.len() {
        let typed = args[i].as_str();
        i += 1;

        // Respell a unique abbreviation as the name it resolves to, so `--negotiate-o`
        // reaches the same arm as `--negotiate-only`. The aliased form is needed
        // because `builtin_fetch_options[]` has an `OPT_ALIAS()`: without the group,
        // `--negotiation-` would report itself ambiguous between the alias and its
        // source.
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
        let (key, inline_val) = match (a.starts_with("--"), a.split_once('=')) {
            (true, Some((k, v))) => (k, Some(v.to_string())),
            _ => (a, None),
        };

        // Fetch the value for a value-taking option (inline `=v` or next arg).
        // Kept as a plain expression (not a closure) so the `i` cursor stays
        // freely borrowable in the other match arms.
        macro_rules! take_value {
            ($name:literal) => {
                match inline_val.clone() {
                    Some(v) => v,
                    None => match args.get(i).cloned() {
                        Some(v) => {
                            i += 1;
                            v
                        }
                        // `get_arg()`: named as typed, one line, exit 129.
                        None => return Ok(super::missing_option_value(key)),
                    },
                }
            };
        }

        match key {
            // `OPT__VERBOSITY(&verbosity)`, whose callback is
            // `parse_opt_verbosity_cb()` (parse-options-cb.c:65-85): `-v` counts up
            // from zero, `-q` counts down from zero, and either one first resets a
            // count going the other way.
            "-v" | "--verbose" => {
                opts.verbose = true;
                verbosity = if verbosity >= 0 { verbosity + 1 } else { 1 };
            }
            "-q" | "--quiet" => {
                opts.quiet = true;
                verbosity = if verbosity <= 0 { verbosity - 1 } else { -1 };
            }
            "--dry-run" => opts.dry_run = true,
            "--all" => all_flag = Some(true),
            "-m" | "--multiple" => multiple = true,
            "-t" | "--tags" => opts.tags = Some(Tags::All),
            // git: `-n` is the short form of `--no-tags`, not `--dry-run`.
            "-n" | "--no-tags" => opts.tags = Some(Tags::None),
            "-p" | "--prune" => {
                opts.prune = Some(true);
                opts.prune_from_cli = true;
            }
            "-P" | "--prune-tags" => {
                opts.prune_tags = Some(true);
                opts.prune_tags_from_cli = true;
            }
            "-f" | "--force" => opts.force = true,
            // Negations git's parse-options accepts for the `--[no-]…` booleans:
            // resetting each flag to its default (git clears the corresponding bit).
            "--no-verbose" => {
                opts.verbose = false;
                verbosity = 0;
            }
            "--no-quiet" => {
                opts.quiet = false;
                verbosity = 0;
            }
            "--no-dry-run" => opts.dry_run = false,
            "--no-all" => all_flag = Some(false),
            "--no-multiple" => multiple = false,
            "--no-prune" => {
                opts.prune = Some(false);
                opts.prune_from_cli = true;
            }
            "--no-prune-tags" => {
                opts.prune_tags = Some(false);
                opts.prune_tags_from_cli = true;
            }
            "--no-force" => opts.force = false,
            "--unshallow" => {
                opts.shallow = Some(Shallow::undo());
                unshallow = true;
            }

            // Accept the new shallow roots a shallow remote asks us to adopt instead of
            // rejecting the refs that need them - git's `--update-shallow`.
            "--update-shallow" => opts.update_shallow = true,
            "--no-update-shallow" => opts.update_shallow = false,

            // Machine-readable output: the per-ref rows go to stdout as
            // `<flag> <old-object-id> <new-object-id> <local-reference>` and the
            // `From <url>` header is not printed.
            "--porcelain" => opts.porcelain = true,
            "--no-porcelain" => opts.porcelain = false,

            // FETCH_HEAD control. `--write-fetch-head` is git's default; `-a`
            // appends to the existing file instead of truncating it.
            "--write-fetch-head" => opts.write_fetch_head = true,
            "--no-write-fetch-head" => opts.write_fetch_head = false,
            "-a" | "--append" => opts.append = true,
            "--no-append" => opts.append = false,

            // Progress meter: forced on, forced off, or (unset) shown when stderr
            // is a terminal, exactly as git decides it.
            "--progress" => opts.progress = Some(true),
            "--no-progress" => opts.progress = Some(false),

            // Whether to annotate non-fast-forward updates with `(forced update)`.
            "--show-forced-updates" => show_forced_updates = Some(true),
            "--no-show-forced-updates" => show_forced_updates = Some(false),

            // Place every fetched ref under `refs/prefetch/` instead of its
            // configured destination (git's `filter_prefetch_refspec`).
            "--prefetch" => opts.prefetch = true,
            "--no-prefetch" => opts.prefetch = false,

            // Additional refspecs from standard input, appended to the ones on
            // the command line.
            "--stdin" => read_stdin = true,
            "--no-stdin" => read_stdin = false,

            // Permit updating the ref `HEAD` resolves to in a worktree, which is
            // otherwise refused to keep the index and worktree consistent.
            "-u" | "--update-head-ok" => opts.update_head_ok = true,
            "--no-update-head-ok" => opts.update_head_ok = false,

            // `OPT_BOOL('k', "keep", &keep, ...)` (builtin/fetch.c:180). The only
            // reader is `set_option(transport, TRANS_OPT_KEEP, "yes")` when it is
            // set (builtin/fetch.c:1514, :1862). That is `args->keep_pack`, which
            // sends every pack to `index-pack --keep` however small it is
            // (fetch-pack.c:965, 989, 1007). `--no-keep` is the default.
            "-k" | "--keep" => opts.keep = true,
            "--no-keep" => opts.keep = false,

            // Post-fetch commit-graph write (git's `--write-commit-graph`).
            "--write-commit-graph" => write_commit_graph = Some(true),
            "--no-write-commit-graph" => write_commit_graph = Some(false),

            // Submodule recursion and its parallelism.
            "--recurse-submodules" => {
                // `option_fetch_parse_recurse_submodules()` → `parse_fetch_recurse()`
                // (submodule-config.c:419-439, 457-476): `git_parse_maybe_bool()`'s
                // whole grammar first (`on`, `1`, `TRUE`, ...), then `on-demand`,
                // then `die("bad %s argument: %s", opt, arg)` with the long name.
                recurse_submodules = Some(match inline_val.as_deref() {
                    None => Recurse::Yes,
                    Some(v) => match crate::optint::maybe_bool(v) {
                        Some(true) => Recurse::Yes,
                        Some(false) => Recurse::No,
                        None if v == "on-demand" => Recurse::OnDemand,
                        None => crate::git_fatal!("bad recurse-submodules argument: {v}"),
                    },
                });
            }
            "--no-recurse-submodules" => recurse_submodules = Some(Recurse::No),
            "-j" | "--jobs" => {
                let v = take_value!("--jobs");
                // `OPT_INTEGER`, through the shared parse-options grammar so the
                // unit suffixes its own rejection advertises actually work.
                // `optname()` names the spelling that was typed.
                let name = match key {
                    "-j" => crate::optint::short_opt('j'),
                    _ => crate::optint::long_opt("jobs"),
                };
                let n = match crate::optint::integer(&name, &v) {
                    Ok(n) => n,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return Ok(ExitCode::from(129));
                    }
                };
                // `0` is git's "pick a reasonable number", resolved below.
                jobs = Some(n.max(0) as usize);
            }

            "--depth" => {
                // `--depth` is an `OPT_STRING` in git; the number is judged after
                // parsing (see `depth_raw` below), which is why a bad one is a
                // `fatal:` and not parse-options' 129.
                depth_raw = Some(take_value!("--depth"));
                depth_given = true;
            }
            // Negations of the value-taking options (`parse_options` resets each
            // to its initial state: NULL for strings, 0 for integers, an emptied
            // list for string lists).
            "--no-depth" => {
                depth_raw = None;
                depth_given = false;
            }
            "--no-deepen" => {
                deepen_relative = None;
                if matches!(opts.shallow, Some(Shallow::Deepen(_))) {
                    opts.shallow = None;
                }
            }
            "--no-jobs" => jobs = Some(0),
            "--no-upload-pack" => opts.upload_pack = None,
            "--no-shallow-since" => shallow_since = None,
            "--no-shallow-exclude" => shallow_exclude.clear(),
            "--no-negotiation-restrict" | "--no-negotiation-tip" => opts.negotiation_restrict = None,
            "--no-negotiation-include" => opts.negotiation_include = None,
            "--no-negotiate-only" => opts.negotiate_only = false,
            "--deepen" => {
                let v = take_value!("--deepen");
                // `OPT_INTEGER`, so a bad value is parse-options' rejection.
                let n = match crate::optint::integer(&crate::optint::long_opt("deepen"), &v) {
                    Ok(n) => n,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return Ok(ExitCode::from(129));
                    }
                };
                opts.shallow = Some(Shallow::Deepen(n.max(0) as u32));
                deepen_relative = Some(n as i64);
            }
            // Shallow boundary at a cutoff date (git's `deepen_since`). `fetch-pack.c:439` runs
            // the value through `approxidate()`, which never fails — an unreadable date is the
            // current time, not an error.
            "--shallow-since" => {
                let v = take_value!("--shallow-since");
                shallow_since = Some(gix::date::Time::new(crate::date::approxidate(&v), 0));
            }
            // Exclude history reachable from a ref (git's repeatable `deepen_not`).
            "--shallow-exclude" => {
                let v = take_value!("--shallow-exclude");
                // `--shallow-exclude` is an `OPT_STRING_LIST`: whatever is written goes to the server
                // as `deepen-not <value>`, which is what answers for a name that is no ref.
                shallow_exclude.push(BString::from(v));
            }
            // Hidden, and set only by the parent fetch when it recurses: the path of the
            // submodule being fetched, relative to the top-level superproject, with a
            // trailing slash. It prefixes the `Fetching submodule …` announcement so a
            // nested submodule reports its full path (submodule.c:1700-1701).
            "--submodule-prefix" => opts.submodule_prefix = take_value!("--submodule-prefix"),
            "--no-submodule-prefix" => opts.submodule_prefix.clear(),

            // The program to run instead of `git-upload-pack` on the other end. git passes it verbatim to
            // whatever spawns the service, so it can be a path or (over ssh) a whole command line.
            "--upload-pack" => opts.upload_pack = Some(take_value!("--upload-pack")),

            // Protocol-v2 server options, repeatable, transmitted as `server-option=<value>` lines.
            "-o" | "--server-option" => opts.server_options.push(take_value!("--server-option").into()),
            // `OPT_STRING_LIST('o', "server-option", ...)` (builtin/fetch.c:209):
            // the negation is `string_list_clear()` in `parse_opt_string_list()`.
            "--no-server-option" => opts.server_options.clear(),

            // git's `parse_refmap_arg`: repeatable, no negation, and an empty value is the documented way to
            // say "don't store anywhere" — it appends a refspec that matches nothing rather than clearing the
            // list, which still counts as "a refmap was given".
            "--refmap" => {
                let v = take_value!("--refmap");
                refmap.push(v);
            }

            // git's `mark_tips()`: with any of these given, only the named commits seed the `have`
            // walk. `--negotiation-tip` is the older spelling of `--negotiation-restrict` and lands
            // in the same list.
            "--negotiation-restrict" | "--negotiation-tip" => {
                let v = take_value!("--negotiation-restrict");
                opts.negotiation_restrict.get_or_insert_default().push(v);
            }
            // `--negotiation-include`: sent as `have` whatever the algorithm decides.
            "--negotiation-include" => {
                let v = take_value!("--negotiation-include");
                opts.negotiation_include.get_or_insert_default().push(v);
            }
            "--negotiate-only" => opts.negotiate_only = true,

            // All-or-nothing ref updates.
            "--atomic" => opts.atomic = true,
            "--no-atomic" => opts.atomic = false,

            // git's `OPT_SET_INT` pair on one `family` slot: the last of `-4`/`-6` wins, and neither
            // has a `--no-` form.
            "-4" | "--ipv4" => {
                opts.address_family = Some(gix::protocol::transport::AddressFamily::V4);
            }
            "-6" | "--ipv6" => {
                opts.address_family = Some(gix::protocol::transport::AddressFamily::V6);
            }

            // Ask for everything, negotiating nothing.
            "--refetch" => opts.refetch = true,
            // `--refetch` is `OPT_SET_INT_F(... PARSE_OPT_NONEG)`
            // (builtin/fetch.c), so `--no-refetch` is not a spelling parse-options
            // resolves; it falls through to the `unknown option` refusal below.

            // The `git maintenance run --auto` git runs on its way out. Two spellings of one flag,
            // enabled by default.
            "--auto-maintenance" | "--auto-gc" => opts.auto_maintenance = true,
            "--no-auto-maintenance" | "--no-auto-gc" => opts.auto_maintenance = false,

            // `--filter=<spec>`: ask the remote to withhold the objects `<spec>`
            // selects. `parse_list_objects_filter()`
            // (list-objects-filter-options.c) runs from the option table, so an
            // invalid spec never reaches the network and ends on
            // `die(_("invalid filter-spec '%s'"), arg)` — git's words at 128.
            "--filter" => {
                let raw = take_value!("--filter");
                opts.filter = Some(
                    gix::protocol::fetch::filter::Filter::from_spec_or_auto(&raw)
                        .map_err(|e| crate::fatal::die(format!("{e}")))?,
                );
            }
            // `list_objects_filter_set_no_filter()`: clears whatever `--filter`
            // or `remote.<name>.partialclonefilter` asked for, leaving an
            // ordinary complete fetch.
            "--no-filter" => {
                opts.filter = None;
                opts.no_filter = true;
            }
            "--set-upstream" => opts.set_upstream = true,
            "--no-set-upstream" => opts.set_upstream = false,
            // `parse_options_step()` ends option parsing at either terminator and drops it
            // (parse-options.c:1110-1121). `fetch_multiple()`'s parallel children are
            // started as `... --end-of-options <remote>`.
            "--" | "--end-of-options" => {
                positionals.extend(args[i..].iter().map(String::as_str));
                break;
            }
            // A long name no table entry claims is `parse_options()`' own refusal —
            // the `error:` line and the block, both on stderr, exit 129 — not a gap
            // in this port. It has to be decided against the table rather than by
            // spelling, because `--unshallow`, `--refetch`, `--refmap`, `-4`/`--ipv4`
            // and `-6`/`--ipv6` carry `PARSE_OPT_NONEG` and so have no `--no-` form
            // for parse-options to resolve.
            s if s.starts_with("--")
                && matches!(
                    super::resolve_long(LONG_OPTS, &s[2..]),
                    super::Resolved::Unknown
                ) =>
            {
                // `error(_("unknown option `%s'"), ctx.argv[0] + 2)`
                // (parse-options.c:1215-1216) echoes the argument as typed,
                // `=<value>` included; `s` here has already been split at the
                // `=`, so the message goes back to the token.
                return Ok(super::unknown_option(typed, USAGE));
            }
            s if s.starts_with('-') && s.len() > 1 => return Ok(super::unknown_option(s, USAGE)),
            // A non-option argument is handed back unchanged by the resolver, so the
            // argv slice itself is pushed and the operand keeps `args`' lifetime.
            _ => positionals.push(typed),
        }
    }

    opts.verbosity = verbosity;

    // ```c
    // if (recurse_submodules_cli != RECURSE_SUBMODULES_DEFAULT)
    //         config.recurse_submodules = recurse_submodules_cli;
    // if (negotiate_only) {
    //         switch (recurse_submodules_cli) {
    //         case RECURSE_SUBMODULES_OFF:
    //         case RECURSE_SUBMODULES_DEFAULT:
    //                 config.recurse_submodules = RECURSE_SUBMODULES_OFF;
    //                 break;
    //         default:
    //                 die(_("options '%s' and '%s' cannot be used together"),
    //                     "--negotiate-only", "--recurse-submodules");
    //         }
    // }
    // if (config.recurse_submodules != RECURSE_SUBMODULES_OFF) { ... fetch_config_from_gitmodules() }
    // if (porcelain) { ... the same switch for "--porcelain" ... }
    // ```
    //
    // (builtin/fetch.c:2616-2662.) Both refusals look at the command line alone, directly
    // after `parse_options()` and ahead of every other check, so `--negotiate-only
    // --recurse-submodules` is refused before the missing tips are, and a configured
    // `fetch.recurseSubmodules` or `submodule.recurse` is silently switched off instead.
    let cli_recurses = matches!(recurse_submodules, Some(Recurse::Yes | Recurse::OnDemand));
    if opts.negotiate_only && cli_recurses {
        crate::git_fatal!("options '--negotiate-only' and '--recurse-submodules' cannot be used together");
    }
    if opts.porcelain && cli_recurses {
        crate::git_fatal!("options '--porcelain' and '--recurse-submodules' cannot be used together");
    }
    // `config.recurse_submodules` as `cmd_fetch()` leaves it: `None` is
    // `RECURSE_SUBMODULES_DEFAULT`, which `add_options_to_argv()` does not forward.
    let from_config = recurse_for_children(&repo, recurse_submodules);
    // ```c
    // if (config.recurse_submodules != RECURSE_SUBMODULES_OFF) {
    //         ...
    //         fetch_config_from_gitmodules(sfjc, rs);
    // }
    // ```
    //
    // (builtin/fetch.c:2632-2637.) The read comes before the `--porcelain` switch-off below it
    // and after `--negotiate-only`'s, and a `.gitmodules` the config parser refuses ends the
    // command there, before FETCH_HEAD is touched.
    if !opts.negotiate_only && from_config != Some(Recurse::No) {
        if let Some(work_tree) = repo.workdir() {
            if let Some(message) = crate::config::gitmodules_bad_line(work_tree) {
                return Err(crate::fatal::die(message));
            }
            // ```c
            // if (file_exists(file)) {
            //         config_source.file = file;
            // } else if (repo_get_oid(repo, GITMODULES_INDEX, &oid) >= 0 ||
            // ```
            //
            // (submodule-config.c:800-802.) Without a worktree `.gitmodules`, `:.gitmodules`
            // is looked up in the index, so the index is read here, ahead of every ref and
            // the network, and an index git cannot decode ends the fetch in
            // `do_read_index()`'s `die()`. A missing index reads as empty.
            if std::fs::symlink_metadata(work_tree.join(".gitmodules")).is_err() {
                repo.index_or_empty()?;
            }
        }
    }
    let resolved_recurse = if opts.negotiate_only || opts.porcelain { Some(Recurse::No) } else { from_config };

    // `--stdin` refspecs are appended after everything named on the command line,
    // as git's `add_refspec` on the stdin lines does.
    let stdin_specs: Vec<String> = if read_stdin {
        // `while (strbuf_getline_lf(&line, stdin) != EOF) refspec_append(&rs, line.buf)`
        // (builtin/fetch.c): lines end at LF alone - a CR stays in the refspec - and
        // are taken as written. A blank one is dropped here, as it always was: the fetch below has no
        // "fetch HEAD" refspec to hand it.
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf)?;
        let mut lines: Vec<&[u8]> = buf.split(|b| *b == b'\n').collect();
        if lines.last().is_some_and(|last| last.is_empty()) {
            lines.pop();
        }
        lines
            .into_iter()
            .filter(|l| !l.is_empty())
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .collect()
    } else {
        Vec::new()
    };

    // ```c
    // if (deepen_relative) {
    //         if (deepen_relative < 0)
    //                 die(_("negative depth in --deepen is not supported"));
    //         if (depth)
    //                 die(_("options '%s' and '%s' cannot be used together"), "--deepen", "--depth");
    //         depth = xstrfmt("%d", deepen_relative);
    // }
    // if (unshallow) {
    //         if (depth)
    //                 die(_("options '%s' and '%s' cannot be used together"), "--depth", "--unshallow");
    //         else if (!is_repository_shallow(the_repository))
    //                 die(_("--unshallow on a complete repository does not make sense"));
    //         else
    //                 depth = xstrfmt("%d", INFINITE_DEPTH);
    // }
    // ```
    //
    // (builtin/fetch.c:2666-2680.) The three selectors are one variable by the time the
    // transport sees them, which is why `--deepen` rules out a later `--depth` in either
    // order, and why `--unshallow` is refused next to *either* of them.
    if let Some(n) = deepen_relative {
        if n < 0 {
            crate::git_fatal!("negative depth in --deepen is not supported");
        }
        if depth_given {
            crate::git_fatal!("options '--deepen' and '--depth' cannot be used together");
        }
    }
    if unshallow {
        if depth_given || deepen_relative.is_some() {
            crate::git_fatal!("options '--depth' and '--unshallow' cannot be used together");
        }
        if !repo.is_shallow() {
            crate::git_fatal!("--unshallow on a complete repository does not make sense");
        }
    }
    // `--depth` is judged by `atoi()` here; the transport later takes it through
    // `strtol(value, &end, 0)` and refuses trailing junk, once it exists (`fetch_one`).
    if let Some(v) = depth_raw.as_deref() {
        if super::clone::c_atoi(v) < 1 {
            crate::git_fatal!("depth {v} is not a positive number");
        }
        let parsed = super::clone::c_strtol_full(v).and_then(|n| u32::try_from(n).ok()).and_then(NonZeroU32::new);
        opts.depth_junk = parsed.is_none().then(|| v.to_string());
        opts.shallow = Some(Shallow::DepthAtRemote(parsed.unwrap_or(NonZeroU32::MIN)));
    }
    // `--deepen=<n>` counts "from the current shallow boundary instead of from the
    // tip of each remote branch history" (git-fetch(1)), so a repository with no
    // boundary has nothing to deepen. Measured against stock 2.55.0: `git fetch
    // --deepen=1` on a complete repository fetches normally and leaves **no**
    // `.git/shallow` behind. Passing the request through instead asks the server
    // for a boundary relative to the tips, which makes a complete repository
    // shallow — the opposite of what the option is for.
    if deepen_relative.is_some() && !repo.is_shallow() {
        opts.shallow = None;
    }

    // Resolve the accumulated shallow-boundary selectors. `--shallow-exclude`
    // (repeatable) may be combined with `--shallow-since`, mirroring git's
    // `deepen_not` + `deepen_since`; a lone `--shallow-since` sets only the cutoff.
    // A `--depth` already resolved into `opts.shallow` is carried into the rev-list form
    // rather than replaced by it. `builtin/fetch.c` hands `TRANS_OPT_DEPTH`,
    // `TRANS_OPT_DEEPEN_SINCE` and `TRANS_OPT_DEEPEN_NOT` to the transport from three
    // independent variables, so the server is told about every selector that was named and
    // `upload-pack.c:send_shallow_list()` is what refuses the combination. Measured against
    // stock 2.55.0: `git fetch --depth=1 --shallow-since=1970-01-01 origin` is
    // `fatal: git upload-pack: deepen and deepen-since (or deepen-not) cannot be used
    // together` followed by `fatal: the remote end hung up unexpectedly`.
    let depth_carried = match opts.shallow {
        Some(Shallow::DepthAtRemote(n)) => Some(n),
        // `--deepen` is the same `depth` variable by the time the transport reads it
        // (builtin/fetch.c:2666-2670), so it is sent beside a rev-list selector too and the
        // server refuses the pair.
        Some(Shallow::Deepen(n)) => NonZeroU32::new(n),
        _ => None,
    };
    if !shallow_exclude.is_empty() {
        opts.shallow = Some(Shallow::Exclude {
            remote_refs: shallow_exclude,
            since_cutoff: shallow_since,
            depth: depth_carried,
        });
    } else if let Some(cutoff) = shallow_since {
        opts.shallow = Some(Shallow::Since { cutoff, depth: depth_carried });
    }

    // --- config-supplied defaults -----------------------------------------
    // git resolves each of these with CLI > config > built-in default (see
    // builtin/fetch.c `cmd_fetch`): a bare `git fetch` behaves as if the
    // corresponding flag were given when the config is set, but an explicit
    // flag always wins. `-c`/`--config` overrides land here via gix's snapshot
    // (they are injected as `GIT_CONFIG_*` before the repo is opened).
    //   * `fetch.prune`     → default for `--prune`
    //   * `fetch.pruneTags` → default for `--prune-tags`
    //   * `fetch.all`       → default for `--all` (only with no explicit remote,
    //                          matching git: a positional remote suppresses it)
    let recurse;
    {
        let snap = repo.config_snapshot();
        if opts.prune.is_none() {
            opts.prune = snap.boolean("fetch.prune");
        }
        if opts.prune_tags.is_none() {
            opts.prune_tags = snap.boolean("fetch.pruneTags");
        }
        if all_flag.is_none()
            && positionals.is_empty()
            && snap.boolean("fetch.all") == Some(true)
        {
            all_flag = Some(true);
        }
        // git's `fetch.showForcedUpdates` defaults to true.
        opts.show_forced_updates = show_forced_updates
            .or_else(|| snap.boolean("fetch.showForcedUpdates"))
            .unwrap_or(true);
        opts.write_commit_graph = write_commit_graph
            .or_else(|| snap.boolean("fetch.writeCommitGraph"))
            .unwrap_or(false);
        // `fetch.output` selects between the default `full` layout and `compact`,
        // which folds a `<from>`/`<to>` pair that contains the other into a `*`.
        opts.compact = snap
            .string("fetch.output")
            .is_some_and(|v| v == "compact");
        // `submodule.recurse`, `fetch.recurseSubmodules` and `.gitmodules` supply the
        // default, resolved above exactly as `cmd_fetch()` resolves them. git's *unset*
        // default is `on-demand` as well; see [`Recurse`] for why this build still
        // answers it with "off".
        recurse = resolved_recurse.unwrap_or(Recurse::No);
        opts.recurse = recurse;
        // `fetch.parallel` is git's default for `-j`, and is itself 1 when unset;
        // an explicit `0` on either means "pick a reasonable number", which here
        // is the machine's available parallelism.
        let parallel = jobs.or_else(|| {
            snap.integer("fetch.parallel")
                .and_then(|n: i64| usize::try_from(n).ok())
        });
        opts.jobs = match parallel {
            Some(0) => std::thread::available_parallelism().map_or(1, |n| n.get()),
            Some(n) => n,
            None => 1,
        };
    }

    // `fetch.negotiationAlgorithm` selects the negotiator gitoxide builds in
    // `receive_pack` (`gix/src/remote/connection/fetch/receive_pack.rs:140`),
    // which honors `noop`, `skipping` and `consecutive`/`default`. gitoxide
    // treats an unrecognized value leniently and silently falls back to
    // `consecutive`; git validates it up front in `prepare_repo_settings()`
    // (`repo-settings.c`) and dies, so validate it here to the same effect —
    // matching git's case-insensitive comparison, which gitoxide's own parser
    // does not do.
    // `repo_config_get_string_tmp()` (repo-settings.c:120), which dies through
    // `git_die_config()` on a valueless key.
    if let Some(algo) = crate::config::config_get_string(Some(&repo), "fetch.negotiationalgorithm") {
        if !["skipping", "noop", "consecutive", "default"]
            .iter()
            .any(|k| algo.eq_ignore_ascii_case(k))
        {
            eprintln!("fatal: unknown fetch negotiation algorithm '{algo}'");
            return Ok(ExitCode::from(128));
        }
    }

    // `fetch.bundleURI`: a bundle provider to bootstrap from before talking to
    // the remote. git reads it here, in `cmd_fetch`, and only warns when the
    // download fails — "the remote Git server is the ultimate source of truth,
    // not the bundle URI" (Documentation/technical/bundle-uri.adoc).
    //
    // `git clone --bundle-uri` writes this key when the list it fetched
    // advertised `bundle.heuristic`, which is what makes the incremental case
    // cheap: `fetch_bundle_uri` then reads `fetch.bundleCreationToken` and skips
    // every bundle the repository already has.
    // `repo_config_get_string_tmp()` (builtin/fetch.c:2695), which dies through
    // `git_die_config()` on a valueless key.
    let bundle_uri = crate::config::config_get_string(Some(&repo), "fetch.bundleuri");
    if let Some(uri) = bundle_uri.as_deref() {
        let (failed, _has_heuristic) = super::bundle::uri::fetch_bundle_uri(&repo, uri);
        if failed {
            eprintln!("warning: failed to fetch bundles from '{uri}'");
        }
        // The bundles landed as new packs and new `refs/bundles/*` tips. This
        // handle's object database was opened before they existed, so the
        // negotiation below would look up a `refs/bundles/*` tip and not find
        // it; re-open so the fetch sees exactly what is on disk.
        repo = crate::setup::discover()?;
    }

    let all = all_flag.unwrap_or(false);

    // ```c
    // if (all) {
    //         if (argc == 1)
    //                 die(_("fetch --all does not take a repository argument"));
    //         else if (argc > 1)
    //                 die(_("fetch --all does not make sense with refspecs"));
    //         (void) for_each_remote(get_one_remote_for_fetch, &list);
    //         /* do not do fetch_multiple() of one */
    //         if (list.nr == 1)
    //                 remote = remote_get(list.items[0].string);
    // } else if (argc == 0) {
    //         remote = remote_get(NULL);
    // } else if (multiple) {
    //         for (i = 0; i < argc; i++)
    //                 if (!add_remote_or_group(argv[i], &list))
    //                         die(_("no such remote or remote group: %s"), argv[i]);
    // } else {
    //         (void) add_remote_or_group(argv[0], &list);
    //         if (list.nr > 1) {
    //                 if (argc > 1)
    //                         die(_("fetching a group and specifying refspecs does not make sense"));
    //         } else {
    //                 remote = remote_get(argv[0]);
    //                 ...
    //         }
    // }
    // string_list_remove_duplicates(&list, 0);
    // ```
    //
    // (`cmd_fetch()`, builtin/fetch.c:2699-2742.) `one` is git's `remote`: `Some` when this
    // process fetches a single remote itself (`Some(None)` for the default one), `None`
    // when `list` goes to `fetch_multiple()` — including the empty list that a
    // `remote_get(NULL)` with no usable default leaves behind. `--all` skips every remote
    // `skipFetchAll` marks (`get_one_remote_for_fetch()`, :2179-2185); a named remote or
    // group is fetched whatever that flag says.
    //
    // Every branch but the `--all`-with-arguments refusal reaches `remote_get()` or
    // `for_each_remote()`, whose first call is remote.c's `read_config()`.
    if !(all && !positionals.is_empty()) {
        crate::cmd_config::read_remote_config(&repo).map_err(|r| r.into_error())?;
    }
    let mut list: Vec<String> = Vec::new();
    let one: Option<Option<String>> = if all {
        match positionals.len() {
            0 => {}
            1 => crate::git_fatal!("fetch --all does not take a repository argument"),
            _ => crate::git_fatal!("fetch --all does not make sense with refspecs"),
        }
        list = remotes_in_config_order(&repo)
            .into_iter()
            .filter(|name| !super::remote::skip_fetch_all(&repo, name))
            .collect();
        (list.len() == 1).then(|| Some(list[0].clone()))
    } else if positionals.is_empty() {
        (!default_fetch_remote_missing(&repo)).then_some(None)
    } else if multiple {
        for name in &positionals {
            if !add_remote_or_group(&repo, name, &mut list) {
                crate::git_fatal!("no such remote or remote group: {name}");
            }
        }
        None
    } else {
        add_remote_or_group(&repo, positionals[0], &mut list);
        if list.len() > 1 {
            if positionals.len() > 1 {
                crate::git_fatal!("fetching a group and specifying refspecs does not make sense");
            }
            None
        } else {
            Some(Some(positionals[0].to_string()))
        }
    };
    // `string_list_remove_duplicates(&list, 0)` (builtin/fetch.c:2742) drops all but the
    // first of each run of equal entries — the list is unsorted, so only *adjacent*
    // repeats collapse, which is what `git fetch --multiple origin origin` relies on.
    list.dedup();

    // ```c
    // strvec_pushl(&argv, "-c", "fetch.bundleURI=",
    //              "fetch", "--append", "--no-auto-gc",
    //              "--no-write-commit-graph", NULL);
    // for (i = 0; i < server_options.nr; i++)
    //         strvec_pushf(&argv, "--server-option=%s", server_options.items[i].string);
    // add_options_to_argv(&argv, config);
    // ```
    //
    // (`fetch_multiple()`, builtin/fetch.c:2302-2307, and `add_options_to_argv()`,
    // :2187-2226.) Only what the command line said is passed on: `prune`, `prune_tags` and
    // `tags` are still unset when config supplied them, and `write_fetch_head` has already
    // been cleared by `--dry-run` (:2689-2690).
    let child_argv: Vec<String> = {
        let mut argv: Vec<String> =
            ["-c", "fetch.bundleURI=", "fetch", "--append", "--no-auto-gc", "--no-write-commit-graph"]
                .map(String::from)
                .to_vec();
        for option in &opts.server_options {
            argv.push(format!("--server-option={option}"));
        }
        let mut push = |arg: &str| argv.push(arg.to_string());
        if opts.dry_run {
            push("--dry-run");
        }
        if opts.prune_from_cli {
            push(if opts.prune == Some(true) { "--prune" } else { "--no-prune" });
        }
        if opts.prune_tags_from_cli {
            push(if opts.prune_tags == Some(true) { "--prune-tags" } else { "--no-prune-tags" });
        }
        if opts.update_head_ok {
            push("--update-head-ok");
        }
        if opts.force {
            push("--force");
        }
        if opts.keep {
            push("--keep");
        }
        match resolved_recurse {
            Some(Recurse::Yes) => push("--recurse-submodules"),
            Some(Recurse::No) => push("--no-recurse-submodules"),
            Some(Recurse::OnDemand) => push("--recurse-submodules=on-demand"),
            None => {}
        }
        match opts.tags {
            Some(Tags::All) => push("--tags"),
            Some(Tags::None) => push("--no-tags"),
            _ => {}
        }
        if verbosity >= 2 {
            push("-v");
        }
        if verbosity >= 1 {
            push("-v");
        } else if verbosity < 0 {
            push("-q");
        }
        match opts.address_family {
            Some(gix::protocol::transport::AddressFamily::V4) => push("--ipv4"),
            Some(gix::protocol::transport::AddressFamily::V6) => push("--ipv6"),
            _ => {}
        }
        if !opts.write_fetch_head || opts.dry_run {
            push("--no-write-fetch-head");
        }
        if opts.porcelain {
            push("--porcelain");
        }
        argv
    };

    // Every refspec git accepts on the command line, from `--stdin` or via `--refmap` goes through
    // `refspec_append()`, which dies on a malformed one before anything is fetched.
    // Under `--all`/`--multiple` every positional is a remote name, so there are no refspecs to expand
    // or check. Otherwise `tag <name>` is git's shorthand for `refs/tags/<name>:refs/tags/<name>`.
    let mut positional_specs: Vec<String> = Vec::new();
    if !all && !multiple {
        let mut rest = positionals.iter().skip(1);
        while let Some(arg) = rest.next() {
            if *arg == "tag" {
                let name = rest
                    .next()
                    .ok_or_else(|| crate::fatal::die("you need to specify a tag name"))?;
                positional_specs.push(format!("refs/tags/{name}:refs/tags/{name}"));
            } else {
                positional_specs.push((*arg).to_string());
            }
        }
    }
    for spec in positional_specs
        .iter()
        .map(String::as_str)
        .chain(stdin_specs.iter().map(String::as_str))
        .chain(refmap.iter().map(String::as_str))
        .filter(|s| !s.is_empty())
    {
        if !refspec_globs_agree(spec) || !refspec_is_valid(spec) {
            crate::git_fatal!("invalid refspec '{spec}'");
        }
    }

    // `--refmap` is the second half of git's two-stage match, so it only means anything once the first stage
    // has command-line refspecs to select refs with. `--all`/`--multiple` read every positional as a remote,
    // leaving no refspecs at all.
    if !refmap.is_empty() {
        let has_refspecs = !positional_specs.is_empty() || (!all && !multiple && !stdin_specs.is_empty());
        opts.refmap_without_refspecs = !has_refspecs;
        opts.refmap = Some(
            refmap
                .iter()
                // git's documented `--refmap=''` stores nowhere: its refspec has an empty source, which
                // `get_fetch_map()` reads as `HEAD` (`refspec->src[0] ? refspec->src : "HEAD"`,
                // remote.c:2146), and no destination. It maps nothing unless the command line selected
                // `HEAD`, and then only into an ignored entry that is reported a second time.
                .map(|s| if s.is_empty() { "HEAD" } else { s.as_str() })
                .map(|s| {
                    gix::refspec::parse(s.into(), gix::refspec::parse::Operation::Fetch)
                        .map(|s| s.to_owned())
                })
                .collect::<Result<_, _>>()?,
        );
    }

    // git validates `--negotiate-only` before it connects: without tips it would negotiate from every
    // local ref and print a set nobody asked for, and with submodule recursion there would be no fetch
    // for the submodules to recurse into.
    if opts.negotiate_only {
        // `cmd_fetch` resolves the remote before it looks at the tips, so a run with
        // no remote to negotiate with is refused for that reason first: `if (!remote)`
        // (builtin/fetch.c:2750-2751), which is every run that selected `list` instead.
        if one.is_none() {
            eprintln!("fatal: must supply remote when using --negotiate-only");
            return Ok(ExitCode::from(128));
        }
        // The check is on the tips the transport ends up with, which `set_transport_options()` also
        // fills from `remote.<name>.negotiationRestrict`, so a configured remote can satisfy it alone.
        let configured_tips = {
            let name = repo
                .find_fetch_remote(positionals.first().map(|s| BStr::new(*s)))
                .ok()
                .and_then(|remote| remote.name().map(|n| n.as_bstr().to_string()));
            !negotiation_restrict_config(&repo, name.as_deref()).is_empty()
        };
        if opts.negotiation_restrict.is_none() && !configured_tips {
            eprintln!("fatal: --negotiate-only needs one or more --negotiation-restrict=*");
            return Ok(ExitCode::from(128));
        }
    }

    // Serialize ref mutations through the repo coordinator, as the write
    // commands do; a no-op guard if no daemon is running. Not held around
    // `fetch_multiple()`: its children take the lock for their own ref updates, and
    // a parent holding it would leave each of them waiting on this process.
    let _lock = one.is_some().then(|| crate::lock::RepoLock::acquire(repo.git_dir()));

    // The upstream of the current branch decides which FETCH_HEAD row is the
    // merge candidate (git's `FETCH_HEAD_MERGE`) when the configured refspecs
    // are used; explicit command-line refspecs mark every row for merge instead.
    let head_name = repo.head_name()?;
    let upstream = head_name.as_ref().and_then(|h| {
        let short = h.shorten().to_string();
        let remote = repo
            .config_snapshot()
            .string(&format!("branch.{short}.remote"))
            .map(|v| v.to_string())?;
        // Every `branch.<name>.merge`, in order: `add_merge_config()` marks the
        // first ref-map entry each one names (builtin/fetch.c:212-248).
        let merges = crate::config::multi_values(&repo, &format!("branch.{short}.merge"));
        (!merges.is_empty()).then_some((remote, merges))
    });

    // Listing refs and negotiating report into a progress tree nothing draws: git
    // prints nothing for them. The pack itself is reported through
    // `fetch_progress::Meters` in `fetch_one()`.
    let root = prodash::tree::Root::new();
    let mut op = root.add_child("fetch");

    // --- dispatch by mode -------------------------------------------------
    let mut failure = false;
    let mut fatal = false;
    let mut refused = false;
    let mut status: Option<u8> = None;
    let mut fetch_head = FetchHead {
        path: repo.git_dir().join("FETCH_HEAD"),
        enabled: opts.write_fetch_head && !opts.dry_run,
        truncate: !opts.append,
    };
    // `ref_tips_before_fetch` / `ref_tips_after_fetch` (submodule.c) are file-scope
    // arrays in git, shared by every remote a single `git fetch` touches; the same
    // accumulator is threaded through the fan-out here for the same reason.
    let mut tips = SubmoduleTips::default();

    let result = (|| -> Result<()> {
        if let Some(name) = &one {
            let name = name.as_deref().map(BStr::new);
            let mut refspecs: Vec<&str> = positional_specs.iter().map(String::as_str).collect();
            refspecs.extend(stdin_specs.iter().map(String::as_str));
            // `prune_tags_ok = (argc == 1);` (builtin/fetch.c:2778): a refspec
            // named after the remote on the command line turns `--prune-tags` off.
            let prune_tags_ok = positional_specs.is_empty();
            match disconnect(fetch_one(
                &repo,
                name,
                &refspecs,
                prune_tags_ok,
                &opts,
                upstream.as_ref(),
                &mut fetch_head,
                &mut op,
                &mut tips,
            )?)? {
                Verdict::Ok => {}
                Verdict::Rejected => failure = true,
                Verdict::Fatal => fatal = true,
                Verdict::Refused => refused = true,
                Verdict::Failed(code) => status = Some(code),
            }
        } else {
            // ```c
            // if (filter_options.choice)
            //         die(_("--filter can only be used with the remote "
            //               "configured in extensions.partialclone"));
            // if (atomic_fetch)
            //         die(_("--atomic can only be used when fetching "
            //               "from one remote"));
            // if (stdin_refspecs)
            //         die(_("--stdin can only be used when fetching "
            //               "from one remote"));
            // if (max_children < 0)
            //         max_children = config.parallel;
            // result = fetch_multiple(&list, max_children, &config);
            // ```
            //
            // (`cmd_fetch()`, builtin/fetch.c:2786-2807.) With an empty `list` — no
            // usable default remote — the loop runs zero times and the command succeeds
            // without a word, after the refusals and the FETCH_HEAD truncation.
            if opts.filter.is_some() {
                crate::git_fatal!(
                    "--filter can only be used with the remote configured in extensions.partialclone"
                );
            }
            if opts.atomic {
                crate::git_fatal!("--atomic can only be used when fetching from one remote");
            }
            if read_stdin {
                crate::git_fatal!("--stdin can only be used when fetching from one remote");
            }
            // `if (!append && write_fetch_head) truncate_fetch_head()` (:2292-2296).
            fetch_head.truncate_now()?;
            if fetch_multiple(&list, opts.jobs, &child_argv, verbosity >= 0 && !opts.porcelain) {
                failure = true;
            }
        }
        Ok(())
    })();

    result?;

    // `transfer.credentialsInUrl=die` is git's `fatal:` exit, taken before any
    // post-fetch work runs.
    if fatal {
        return Ok(ExitCode::from(128));
    }
    if refused {
        return Ok(ExitCode::from(255));
    }
    if let Some(code) = status {
        return Ok(ExitCode::from(code));
    }

    // `--write-commit-graph` / `fetch.writeCommitGraph`: rebuild the commit-graph
    // over everything now reachable, which is what git does at the end of a
    // fetch (`cmd_fetch()`, builtin/fetch.c:2323-2331):
    //
    // ```c
    // int commit_graph_flags = COMMIT_GRAPH_WRITE_SPLIT;
    // ...
    // write_commit_graph_reachable(the_repository->objects->odb,
    //                              commit_graph_flags, NULL);
    // ```
    //
    // `COMMIT_GRAPH_WRITE_SPLIT` is unconditional there, so the result is a
    // chain under `objects/info/commit-graphs/` and never the single
    // `objects/info/commit-graph` file — `--split` is what the CLI spells that.
    if opts.write_commit_graph && !opts.dry_run {
        let code = super::commit_graph(&[
            "write".to_string(),
            "--reachable".to_string(),
            "--split".to_string(),
            "--no-progress".to_string(),
        ])?;
        if code != ExitCode::SUCCESS {
            failure = true;
        }
    }

    // `--recurse-submodules[=yes]` / `fetch.recurseSubmodules=yes`: run the same
    // fetch inside every populated submodule, up to `--jobs` at a time.
    // `on-demand` runs the same recursion over the subset the fetch actually
    // brought new commits for — the set `fetch_task_create()` gates on, and
    // empty (so: no recursion at all) whenever nothing changed or the
    // superproject configures no submodule.
    //
    // Only after a single-remote fetch: `if (!result && remote && ...)`
    // (builtin/fetch.c:2819). Each `fetch_multiple()` child already recursed for its own remote.
    if one.is_some() && recurse != Recurse::No && !opts.dry_run {
        let selected = match recurse {
            Recurse::OnDemand => Some(changed_submodule_names(&repo, &tips)?),
            _ => None,
        };
        if fetch_submodules(&repo, &opts, selected.as_ref())? {
            failure = true;
        }
    }

    // `--auto-maintenance`/`--auto-gc`, the last thing `cmd_fetch()` does. `run_auto_maintenance()`
    // decides for itself whether anything is due, from `maintenance.auto`/`gc.auto`.
    //
    // ```c
    // if (refetch) {
    //         int opt_val;
    //         if (repo_config_get_int(the_repository, "gc.autopacklimit", &opt_val))
    //                 opt_val = -1;
    //         if (opt_val != 0)
    //                 git_config_push_parameter("gc.autoPackLimit=1");
    //         if (repo_config_get_int(the_repository, "maintenance.incremental-repack.auto", &opt_val))
    //                 opt_val = -1;
    //         if (opt_val != 0)
    //                 git_config_push_parameter("maintenance.incremental-repack.auto=-1");
    // }
    // ```
    //
    // (builtin/fetch.c:2869-2885.) A refetch leaves every object duplicated in a second pack, so
    // the maintenance child is told to consolidate unless the repository switched that task off
    // with a `0`. The hints travel in `GIT_CONFIG_PARAMETERS`, which the child reads at startup;
    // a value that does not parse as an integer is `git_config_int()`'s `die()`.
    //
    // `--dry-run` gates neither half: `cmd_fetch()` only clears `write_fetch_head` for it
    // (:2688-2690), and `git fetch --dry-run --refetch` starts `maintenance run --auto` and dies
    // on a bad `gc.autoPackLimit` like any other refetch. `--negotiate-only` is what skips
    // them, through `if (negotiate_only) goto cleanup;` (:2850-2851).
    if opts.auto_maintenance && !opts.negotiate_only {
        if opts.refetch {
            for (key, hint) in [
                ("gc.autopacklimit", "gc.autoPackLimit=1"),
                ("maintenance.incremental-repack.auto", "maintenance.incremental-repack.auto=-1"),
            ] {
                let configured = crate::cmd_config::repo_config_get_int(&repo, key)
                    .map_err(|rejection| rejection.into_error())?;
                if configured.unwrap_or(-1) != 0 {
                    crate::git_config_push_parameter(hint);
                }
            }
        }
        super::maintenance::run_auto_maintenance(&repo, opts.quiet)?;
    }

    if failure {
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

/// The remote tag refs automatic tag following would leave for git's *second*
/// pass — the `backfill_tags()` round `do_fetch()` runs once the pack is in.
///
/// `find_non_local_tags()` is called twice with different object databases under
/// it, and the split is observable in both the summary and `FETCH_HEAD`. The
/// first call happens inside `get_ref_map()` (builtin/fetch.c:589-591), before
/// anything is fetched, and drops every tag whose object is neither already
/// local nor among the oids the refspecs are about to bring in:
///
/// ```c
/// if (ends_with(ref->name, "^{}")) {
///         if (item &&
///             !odb_has_object(the_repository->objects, &ref->old_oid, 0) &&
///             !oidset_contains(&fetch_oids, &ref->old_oid) &&
///             !odb_has_object(the_repository->objects, &item->oid, 0) &&
///             !oidset_contains(&fetch_oids, &item->oid))
///                 clear_item(item);
///         item = NULL;
///         continue;
/// }
///
/// if (item &&
///     !odb_has_object(the_repository->objects, &item->oid, 0) &&
///     !oidset_contains(&fetch_oids, &item->oid))
///         clear_item(item);
/// ```
///
/// (builtin/fetch.c:365-385.) A peeled advertisement line rescues its tag when
/// *either* the tag object or the commit it points at is in reach; a tag with no
/// peel line — a lightweight one — is judged on its own object alone.
/// `fetch_oids` is `create_fetch_oidset()` over the ref map built so far
/// (:250-257, :341), which is the refspec matches and nothing else.
///
/// The survivors are fetched with the branches. The rest are re-examined by the
/// second call (:2040) against the database as it stands *after* that fetch, so
/// a tag pointing at an ancestor of a fetched tip comes back — appended to the
/// very end of the list, behind even the opportunistic tracking-ref updates —
/// and a tag pointing at an object nobody sent is gone for good.
///
/// So the names returned here are the ones whose row belongs at the end, and the
/// classification has to be made *before* the fetch: afterwards every reachable
/// object is local and the two passes are indistinguishable.
fn backfilled_tags(repo: &gix::Repository, map: &gix::remote::fetch::RefMap) -> TagPasses {
    use gix::objs::Exists;

    let mut passes = TagPasses::default();
    let Some(tag_spec) = Tags::Included.to_refspec() else {
        return passes;
    };
    // Only the tag-following spec gitoxide supplies itself: a command-line or
    // configured `refs/tags/*:refs/tags/*` spells the same refspec, but its
    // matches are ref-map entries, so their oids are in `fetch_oids` and they are
    // not proposed again (`create_fetch_oidset()`, builtin/fetch.c:250-257).
    let is_implicit_tag = |m: &gix::protocol::fetch::refmap::Mapping| {
        m.spec_index.implicit_index().is_some()
            && m.spec_index
                .get(&map.refspecs, &map.extra_refspecs)
                .is_some_and(|spec| spec.to_ref() == tag_spec)
    };

    let fetch_oids: std::collections::HashSet<gix::ObjectId> = map
        .mappings
        .iter()
        .filter(|m| !is_implicit_tag(m))
        .filter_map(|m| m.remote.as_id().map(ToOwned::to_owned))
        .collect();
    let in_reach = |id: Option<&gix::hash::oid>| {
        id.is_some_and(|id| fetch_oids.contains(id) || gix::odb::store::without_fetch(|| repo.objects.exists(id)))
    };

    // The walk is over the advertisement, as git's is (`for (ref = refs; …)`,
    // :353), not over the tag-following mappings: a tag the ref map lost to
    // `ref_remove_duplicates()` — a command-line refspec that already maps it
    // onto itself — was still proposed, and `--dry-run` proposes it again.
    for r in &map.remote_refs {
        // `r.unpack()` yields `(name, target, peeled)`; `peeled` is `Some` only
        // for an advertisement line that carried a `^{}` companion, which is
        // exactly git's "the peeled ref always follows the matching base ref".
        let (name, target, peeled) = r.unpack();
        if !name.starts_with(b"refs/tags/") {
            continue;
        }
        // ```c
        // /* skip duplicates and refs that we already have */
        // if (refname_hash_exists(&remote_refs, ref->name) ||
        //     refname_hash_exists(&existing_refs, ref->name))
        //         continue;
        // ```
        //
        // (builtin/fetch.c:388-391.) A tag this repository already has is
        // proposed by neither pass, whatever its value.
        if passes.first.contains(name)
            || passes.deferred.contains(name)
            || repo.try_find_reference(name).ok().flatten().is_some()
        {
            continue;
        }
        match in_reach(target) || in_reach(peeled) {
            true => passes.first.insert(name.to_owned()),
            false => passes.deferred.insert(name.to_owned()),
        };
    }
    passes
}

/// Whether `m` comes from the `refs/tags/*:refs/tags/*` spec gitoxide supplies for automatic tag
/// following, rather than from a refspec anybody wrote.
fn is_tag_following(
    refspecs: &[gix::refspec::RefSpec],
    extra_refspecs: &[gix::refspec::RefSpec],
    m: &gix::protocol::fetch::refmap::Mapping,
) -> bool {
    m.spec_index.implicit_index().is_some()
        && m.spec_index
            .get(refspecs, extra_refspecs)
            .is_some_and(|spec| Some(spec.to_ref()) == Tags::Included.to_refspec())
}

/// `ref_remove_duplicates()` (remote.c:915-947) over the ref map `get_ref_map()` built
/// (builtin/fetch.c:629): `Err` is the `die()` of `handle_duplicate()` as the message after
/// `fatal: `, `Ok` the `warning()`s it printed on the way, in list order.
///
/// The list git dedupes is the refspec matches (`get_fetch_map()` per refspec, :526-530 or
/// :572-590, with `add_merge_config()`'s entries after them), then the tags (`TAG_REFSPEC` under
/// `--tags`, :600-607, or what the first `find_non_local_tags()` call yields, :608-609), then the
/// opportunistic `FETCH_HEAD_IGNORE` entries (:612-617). Entries are folded by destination: a second
/// claim to one under the same name is dropped, under another it is fatal unless the second is an
/// opportunistic entry, which is then dropped with a warning (`handle_duplicate()`, remote.c:887-913).
///
/// The vendored ref map holds every remote tag under automatic tag following, so only the ones
/// [`backfilled_tags`] says the first call proposes take part here: `git fetch origin
/// main:refs/tags/t1` over a local `t1` fetches into the tag (and is refused as clobbering it),
/// where checking the whole map died `Cannot fetch both`. Conflicts within the refspec matches
/// were already refused by the ref map itself in the same words, as were two opportunistic
/// entries (`tracks both`); the opportunistic entries a refspec match displaced were dropped
/// there, and are matched again here only for their warning.
fn ref_remove_duplicates(
    repo: &gix::Repository,
    map: &gix::remote::fetch::RefMap,
    follows_tags: bool,
) -> std::result::Result<Vec<String>, String> {
    let is_followed_tag = |m: &gix::protocol::fetch::refmap::Mapping| {
        follows_tags && is_tag_following(&map.refspecs, &map.extra_refspecs, m)
    };
    let first_pass = match follows_tags {
        true => backfilled_tags(repo, map).first,
        false => Default::default(),
    };
    let name_of = |m: &gix::protocol::fetch::refmap::Mapping| match &m.remote {
        gix::protocol::fetch::refmap::Source::Ref(r) => r.unpack().0.to_string(),
        gix::protocol::fetch::refmap::Source::ObjectId(id) => id.to_hex().to_string(),
    };

    // `string_list_insert(&refs, ref->peer_ref->name)`: the first entry to claim a destination.
    let mut claimed: Vec<(BString, String)> = Vec::new();
    for m in map.mappings.iter().filter(|m| !map.is_opportunistic(m)) {
        let Some(dst) = m.local.as_ref() else { continue };
        if is_followed_tag(m) {
            let followed = match &m.remote {
                gix::protocol::fetch::refmap::Source::Ref(r) => first_pass.contains(r.unpack().0),
                gix::protocol::fetch::refmap::Source::ObjectId(_) => false,
            };
            if !followed {
                continue;
            }
        }
        let name = name_of(m);
        match claimed.iter().find(|(d, _)| d == dst) {
            Some((_, first)) if *first != name => {
                return Err(format!("Cannot fetch both {first} and {name} to {dst}"));
            }
            Some(_) => {}
            None => claimed.push((dst.clone(), name)),
        }
    }

    // The opportunistic tail, matched again over the remote refs the refspecs selected, in the
    // order `get_fetch_map(ref_map, &fetch_refspec->items[i], &oref_tail, 1)` walks them
    // (builtin/fetch.c:560-561).
    let mut warnings = Vec::new();
    let Some(offset) = map.opportunistic_specs_offset else {
        return Ok(warnings);
    };
    let mut selected: Vec<&gix::protocol::handshake::Ref> = Vec::new();
    for m in &map.mappings {
        if let (gix::protocol::fetch::refmap::SpecIndex::ExplicitInRemote(_), gix::protocol::fetch::refmap::Source::Ref(r)) =
            (&m.spec_index, &m.remote)
        {
            if !selected.iter().any(|s| s.unpack().0 == r.unpack().0) {
                selected.push(r);
            }
        }
    }
    let group = gix::refspec::MatchGroup::from_fetch_specs(map.extra_refspecs[offset..].iter().map(|s| s.to_ref()));
    let null = map.object_hash.null();
    let outcome = group.match_lhs(selected.iter().map(|r| {
        let (full_ref_name, target, object) = r.unpack();
        gix::refspec::match_group::Item {
            full_ref_name,
            target: target.unwrap_or(&null),
            object,
        }
    }));
    for m in outcome.mappings {
        let Some(dst) = m.rhs.as_ref() else { continue };
        let name = m.lhs.to_string();
        if let Some((_, first)) = claimed.iter().find(|(d, _)| d.as_bstr() == dst.as_ref()) {
            if *first != name {
                warnings.push(format!("{dst} usually tracks {name}, not {first}"));
            }
        }
    }
    Ok(warnings)
}

/// The tags a non-atomic `--prune` deleted that `backfill_tags()` brings back, as tag-following
/// entries of their own.
///
/// `prune_refs()` runs between the two `find_non_local_tags()` calls (builtin/fetch.c:2020-2040,
/// :2078). The first, inside `get_ref_map()`, skipped such a tag because it was still here; the
/// second looks again after the prune:
///
/// ```c
/// refs_for_each_ref(get_main_ref_store(the_repository), add_one_refname,
///                   &existing_refs);
/// if (transaction)
///         ref_transaction_for_each_queued_update(transaction,
///                                                add_already_queued_tags,
///                                                &existing_refs);
/// ```
///
/// (builtin/fetch.c:361-371.) So a tag the remote still advertises under its full name — the
/// prune went by a refspec whose source named it some other way, like `t1:refs/tags/t1` — is
/// proposed again unless the first pass queued an update of it, and kept if its object, or the
/// one its peel line names, is now local (:373-411). An explicit mapping of the same tag that
/// found it up to date queued nothing (:906-911), which is why one fetch prints both the
/// `[deleted]` row and `* [new tag]`, and `FETCH_HEAD` holds the tag twice. gitoxide's single
/// ref map merged the tag-following entry into the explicit one, so it is rebuilt here.
fn pruned_tags_refollowed(
    repo: &gix::Repository,
    ref_map: &gix::remote::fetch::RefMap,
    update_refs: &gix::remote::fetch::refs::update::Outcome,
    pruned_tags: &[FullName],
) -> Vec<gix::protocol::fetch::refmap::Mapping> {
    use gix::objs::Exists;
    use gix::protocol::fetch::refmap::{Mapping, Source, SpecIndex};

    if pruned_tags.is_empty() {
        return Vec::new();
    }
    let Some(tag_spec) = Tags::Included.to_refspec() else {
        return Vec::new();
    };
    let Some(tag_index) = ref_map.extra_refspecs.iter().position(|spec| spec.to_ref() == tag_spec) else {
        return Vec::new();
    };
    // `add_already_queued_tags()`: the refs `update_local_ref()` queued, which are the ones it
    // creates or moves.
    let queued: HashSet<&BStr> = update_refs
        .iter_mapping_updates(&ref_map.mappings, &ref_map.refspecs, &ref_map.extra_refspecs)
        .filter(|(update, ..)| matches!(update.mode, Mode::New | Mode::FastForward | Mode::Forced))
        .filter_map(|(.., edit)| edit.map(|edit| edit.name.as_bstr()))
        .collect();
    let in_odb = |id: Option<&gix::hash::oid>| {
        id.is_some_and(|id| gix::odb::store::without_fetch(|| repo.objects.exists(id)))
    };

    let mut seen: HashSet<BString> = HashSet::new();
    let mut refollowed = Vec::new();
    for r in &ref_map.remote_refs {
        let (name, target, peeled) = r.unpack();
        // `skip duplicates and refs that we already have` (:388-391).
        if !name.starts_with(b"refs/tags/") || !seen.insert(name.to_owned()) {
            continue;
        }
        if !pruned_tags.iter().any(|tag| tag.as_bstr() == name)
            || queued.contains(name)
            || repo.try_find_reference(name).ok().flatten().is_some()
        {
            continue;
        }
        if !(in_odb(target) || in_odb(peeled)) {
            continue;
        }
        refollowed.push(Mapping {
            remote: Source::Ref(r.clone()),
            local: Some(name.to_owned()),
            spec_index: SpecIndex::Implicit(tag_index),
        });
    }
    refollowed
}

/// How automatic tag following split the remote's tags across git's two
/// `find_non_local_tags()` calls — see [`backfilled_tags`].
#[derive(Default)]
struct TagPasses {
    /// Proposed by the first call and fetched with the branches.
    first: std::collections::HashSet<gix::bstr::BString>,
    /// Dropped by the first call; the `backfill_tags()` round decides their fate
    /// and reports whatever it keeps after everything else.
    deferred: std::collections::HashSet<gix::bstr::BString>,
}

/// The source of the first refspec that had to match a remote ref and did not, as
/// `get_fetch_map()` reports it.
///
/// Only exact sources qualify: a pattern is allowed to match nothing, an object ID is not looked up
/// among the refs at all, and the opportunistic second-stage refspecs are the ones git passes
/// `missing_ok = 1`. An empty source is git's shorthand for `HEAD`.
fn missing_remote_ref(map: &gix::remote::fetch::RefMap) -> Option<String> {
    // The advertisement is walked once per refspec below; materialising the names
    // once keeps a remote with many refs from being re-rendered for each one.
    let advertised: Vec<String> =
        map.remote_refs.iter().map(|r| r.unpack().0.to_string()).collect();
    map.refspecs.iter().find_map(|spec| {
        let src = match spec.to_ref().instruction() {
            gix::refspec::Instruction::Fetch(
                gix::refspec::instruction::Fetch::Only { src }
                | gix::refspec::instruction::Fetch::AndUpdate { src, .. },
            ) => src,
            _ => return None,
        };
        if src.find_byteset(b"*?[]\\").is_some() || gix::ObjectId::from_hex(src).is_ok() {
            return None;
        }
        let name = match src.is_empty() {
            true => "HEAD".to_string(),
            false => src.to_string(),
        };
        // ```c
        // ref_map = get_remote_ref(remote_refs, name);
        // if (!missing_ok && !ref_map)
        //         die(_("couldn't find remote ref %s"), name);
        // ```
        //
        // (`get_fetch_map()`, remote.c.) The question is asked of the
        // *advertisement*, once per refspec, and `ref_remove_duplicates()` only
        // runs afterwards. Asking whether the refspec produced a surviving
        // mapping instead answers a different question: two refspecs naming one
        // remote ref and one destination — `main:refs/heads/x` beside
        // `refs/heads/main:refs/heads/x`, or the same `remote.<name>.fetch`
        // entry reaching the snapshot twice — deduplicate down to one mapping,
        // and the refspec whose mapping lost the tie is not a refspec that
        // matched nothing.
        let found =
            advertised.iter().any(|full| crate::refname::refname_match(&name, full) != 0);
        (!found).then_some(name)
    })
}

/// What one remote's fetch produced, beyond the objects themselves.
#[derive(PartialEq, Eq)]
pub(super) enum Verdict {
    /// Everything the refspecs asked for was applied.
    Ok,
    /// At least one ref update was rejected; the command exits non-zero.
    Rejected,
    /// `transfer.credentialsInUrl=die` matched, which git reports as a `fatal:`
    /// and exit 128 before any network traffic.
    Fatal,
    /// `--negotiate-only` against a server that cannot do it: `transport_fetch_refs()`
    /// answered -1, which is the exit status.
    Refused,
    /// `do_fetch()` returned the `enum ref_transaction_error` of the `--atomic` transaction
    /// the store refused (builtin/fetch.c:2101-2110), which `cmd_fetch()` returns as the exit
    /// status: 254 for a name conflict.
    Failed(u8),
}

/// git's `transfer.credentialsInUrl`, applied before a connection is opened.
///
/// A fetch URL that carries a plaintext password is accepted silently under the
/// default `allow`, reported as `warning: URL '<url>' uses plaintext
/// credentials` under `warn`, and refused with the same sentence as a `fatal:`
/// under `die`. The password is replaced with `<redacted>` in the message, as
/// git's `transport_anonymize_url` does.
///
/// git emits the warning once per transport it constructs for the URL (three
/// times for a fetch, twice for `ls-remote`); this build reports it once.
pub(super) fn credentials_in_url(repo: &gix::Repository, url: Option<&gix::url::Url>) -> Verdict {
    let Some(url) = url.filter(|u| u.password().is_some()) else {
        return Verdict::Ok;
    };
    let policy = repo
        .config_snapshot()
        .string("transfer.credentialsInUrl")
        .map(|v| v.to_string());
    // gix percent-encodes whatever the password field holds, so the placeholder
    // is a plain token during serialization and swapped for git's literal
    // `<redacted>` afterwards.
    const TOKEN: &str = "zvcsRedactedPasswordPlaceholder";
    let mut redacted = url.clone();
    redacted.set_password(Some(TOKEN.into()));
    let redacted = redacted.to_bstring().to_string().replace(TOKEN, "<redacted>");
    match policy.as_deref() {
        Some("die") => {
            eprintln!("fatal: URL '{redacted}' uses plaintext credentials");
            Verdict::Fatal
        }
        Some("warn") => {
            eprintln!("warning: URL '{redacted}' uses plaintext credentials");
            Verdict::Ok
        }
        _ => Verdict::Ok,
    }
}

/// `for_each_remote()` (remote.c:865-876) over `remote_state->remotes`, which
/// `make_remote()` fills in the order the configuration first sets a
/// `remote.<name>.<key>` for each name (`handle_config()`, remote.c:431-505). A section
/// header with no key under it creates no remote, and neither does a name that begins
/// with `/`, which `handle_config()` only warns about.
pub(crate) fn remotes_in_config_order(repo: &gix::Repository) -> Vec<String> {
    let snapshot = repo.config_snapshot();
    let mut names: Vec<String> = Vec::new();
    for section in snapshot.plumbing().sections() {
        let header = section.header();
        if !header.name().eq_ignore_ascii_case(b"remote") {
            continue;
        }
        let Some(sub) = header.subsection_name() else { continue };
        if sub.starts_with(b"/") || section.body().value_names().next().is_none() {
            continue;
        }
        let name = sub.to_str_lossy().into_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// `add_remote_or_group()` (remote.c:2149-2163): the members of `remotes.<name>`
/// when that group lists any, else `<name>` itself when it is a configured remote.
///
/// `get_remote_group()` (remote.c:2128-2147) compares the *normalized* key —
/// `remotes.` plus the rest, value name lowercased — with `strcmp`, so a group
/// is found only under the spelling `git config` stores, and every value's
/// words (split on space, tab and newline) are appended in configuration order.
pub(crate) fn add_remote_or_group(repo: &gix::Repository, name: &str, list: &mut Vec<String>) -> bool {
    let prev = list.len();
    let snapshot = repo.config_snapshot();
    for section in snapshot.plumbing().sections() {
        let header = section.header();
        if !header.name().eq_ignore_ascii_case(b"remotes") {
            continue;
        }
        let body = section.body();
        let mut seen: Vec<String> = Vec::new();
        for value_name in body.value_names() {
            let lower = value_name.to_ascii_lowercase();
            let key = match header.subsection_name() {
                Some(sub) => format!("{sub}.{lower}"),
                None => lower.clone(),
            };
            let nth = seen.iter().filter(|s| **s == lower).count();
            seen.push(lower.clone());
            if key != name {
                continue;
            }
            let Some(value) = body.values(lower.as_str()).get(nth).cloned() else { continue };
            for word in value.split(|b| matches!(b, b' ' | b'\t' | b'\n')).filter(|w| !w.is_empty()) {
                list.push(word.to_str_lossy().into_owned());
            }
        }
    }
    if list.len() == prev {
        // `remote_get(name)` (remote.c:2216) reads a `remotes/` or `branches/` definition, and
        // with it prints the deprecation warning, in the process that builds the list: the
        // `fetch --multiple` parent warns before each child it spawns warns again
        // (builtin/fetch.c:2762-2767).
        let _ = super::remote::legacy(repo, name);
        if !remote_is_configured(repo, name) {
            return false;
        }
        list.push(name.to_string());
    }
    true
}

/// `remote_is_configured(remote_get(name), 0)` (remote.c:856-863): the remote has an
/// `origin` — configuration, or (`remotes_remote_get_1()`, for a name
/// `valid_remote_nick()` accepts) a readable `$GIT_DIR/remotes/<name>` or
/// `$GIT_DIR/branches/<name>` file.
pub(crate) fn remote_is_configured(repo: &gix::Repository, name: &str) -> bool {
    if remotes_in_config_order(repo).iter().any(|n| n == name) {
        return true;
    }
    let nick = !name.is_empty() && name != "." && name != ".." && !name.contains('/');
    nick && ["remotes", "branches"]
        .iter()
        .any(|dir| std::fs::File::open(repo.git_dir().join(dir).join(name)).is_ok())
}

/// `config.recurse_submodules` as `cmd_fetch()` leaves it for `add_options_to_argv()`:
/// `submodule.recurse` and `fetch.recurseSubmodules` in the order the configuration sets
/// them (`git_fetch_config()`, builtin/fetch.c:138-153), then the command line
/// (:2616-2617), then `.gitmodules`' `fetch.recurseSubmodules` while nothing else has
/// spoken (:2637-2644, `gitmodules_fetch_config()`, submodule-config.c:1000-1018).
/// `None` is `RECURSE_SUBMODULES_DEFAULT`, for which no option is passed.
fn recurse_for_children(repo: &gix::Repository, cli: Option<Recurse>) -> Option<Recurse> {
    /// `git_parse_maybe_bool()`: a valueless key is true.
    fn maybe_bool(value: Option<&BStr>) -> Option<bool> {
        let Some(value) = value else { return Some(true) };
        match value.to_str_lossy().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" | "" => Some(false),
            other => other.parse::<i64>().ok().map(|n| n != 0),
        }
    }
    /// `parse_fetch_recurse_submodules_arg()` (submodule-config.c).
    fn fetch_arg(value: Option<&BStr>) -> Option<Recurse> {
        match maybe_bool(value) {
            Some(true) => Some(Recurse::Yes),
            Some(false) => Some(Recurse::No),
            None if value.is_some_and(|v| v == "on-demand") => Some(Recurse::OnDemand),
            None => None,
        }
    }
    /// Walk `file` in order, feeding every `<section>.<key>` occurrence to `parse`.
    fn walk(
        file: &gix::config::File,
        wanted: &[(&[u8], &str)],
        mut apply: impl FnMut(usize, Option<&BStr>),
    ) {
        for section in file.sections() {
            let header = section.header();
            if header.subsection_name().is_some() {
                continue;
            }
            let body = section.body();
            let mut seen: Vec<String> = Vec::new();
            for value_name in body.value_names() {
                let lower = value_name.to_ascii_lowercase();
                let nth = seen.iter().filter(|s| **s == lower).count();
                seen.push(lower.clone());
                for (which, (section_name, key)) in wanted.iter().enumerate() {
                    if header.name().eq_ignore_ascii_case(section_name) && lower == *key {
                        let values = body.values(lower.as_str());
                        apply(which, values.get(nth).map(|v| v.as_bstr()));
                    }
                }
            }
        }
    }

    let snapshot = repo.config_snapshot();
    let mut configured = None;
    walk(
        snapshot.plumbing(),
        &[(b"submodule", "recurse"), (b"fetch", "recursesubmodules")],
        |which, value| {
            let parsed = match which {
                0 => maybe_bool(value).map(|on| if on { Recurse::Yes } else { Recurse::No }),
                _ => fetch_arg(value),
            };
            if parsed.is_some() {
                configured = parsed;
            }
        },
    );
    if let Some(resolved) = cli.or(configured) {
        return Some(resolved);
    }
    let modules = repo.modules().ok().flatten()?;
    let mut from_gitmodules = None;
    walk(modules.config(), &[(b"fetch", "recursesubmodules")], |_, value| {
        if let Some(parsed) = fetch_arg(value) {
            from_gitmodules = Some(parsed);
        }
    });
    from_gitmodules
}

/// `fetch_multiple()` (builtin/fetch.c:2286-2345) past its FETCH_HEAD truncation, which
/// the caller has done: a `git fetch` child per remote, one after another when
/// `max_children == 1` or there is a single remote, otherwise through
/// `run_processes_parallel()`. `true` when any child failed — git's `!!result`.
fn fetch_multiple(list: &[String], max_children: usize, argv: &[String], announce: bool) -> bool {
    if max_children != 1 && list.len() != 1 {
        let mut argv = argv.to_vec();
        argv.push("--end-of-options".to_string());
        return fetch_parallel(list, max_children, &argv, announce);
    }
    let mut failed = false;
    for name in list {
        let mut cmd = argv.to_vec();
        cmd.push(name.clone());
        if announce {
            println!("Fetching {name}");
        }
        if run_git_cmd(&cmd) != 0 {
            eprintln!("error: could not fetch {name}");
            failed = true;
        }
    }
    failed
}

/// `run_command()` on a `child_process` with `git_cmd = 1` (run-command.c): flush,
/// start this binary as `git <args>` with the inherited stdio, and answer what
/// `finish_command()` answers — `-1` when it could not be started.
pub(super) fn run_git_cmd(args: &[String]) -> i32 {
    crate::cstdio::before_spawn();
    let status = crate::hosted::git_exe()
        .and_then(|exe| std::process::Command::new(exe).args(args).status());
    match status {
        Ok(status) => wait_status_code(&args[0], status),
        Err(e) => {
            eprintln!("error: cannot exec '{}': {}", args[0], crate::external::strerror(&e));
            -1
        }
    }
}

/// `wait_or_whine()` (run-command.c:558-596): the exit code, or `128 + signal` with an
/// `error:` line unless the signal is SIGINT, SIGQUIT or SIGPIPE. `argv0` is
/// `cmd->args.v[0]`, the first word the caller pushed.
pub(super) fn wait_status_code(argv0: &str, status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    let sig = std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0);
    if sig != libc::SIGINT && sig != libc::SIGQUIT && sig != libc::SIGPIPE {
        eprintln!("error: {argv0} died of signal {sig}");
    }
    128 + sig
}

/// `start_command()` for a `run_processes_parallel()` child: `git_cmd = 1`,
/// `no_stdin = 1`, and `err = -1` with `stdout_to_stderr = 1` (`pp_start_one()`,
/// run-command.c) — one pipe the parent reads, carrying both of the child's streams.
fn spawn_grouped(args: &[String]) -> std::io::Result<(std::process::Child, std::fs::File)> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid two-element buffer for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `pipe(2)` succeeded, so both descriptors are open and owned here alone.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // A sibling started later must not inherit this child's write end, or the
    // reader would never see end-of-file.
    for fd in fds {
        // SAFETY: `fd` is one of the descriptors opened just above.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let exe = crate::hosted::git_exe()?;
    crate::cstdio::before_spawn();
    let child = std::process::Command::new(exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(write.try_clone()?))
        .stderr(std::process::Stdio::from(write))
        .spawn()?;
    Ok((child, std::fs::File::from(read)))
}

/// `run_processes_parallel()` (run-command.c) driving `fetch_next_remote()`,
/// `fetch_failed_to_start()` and `fetch_finished()` (builtin/fetch.c:2237-2284).
///
/// Output is grouped: the child that owns the output is copied to stderr as it arrives
/// (`pp_output()`), every other child's is held, and when the owner finishes its output,
/// then everything held for children that finished meanwhile, is written and ownership
/// moves round-robin to the next working slot (`pp_collect_finished()`). Up to four
/// children start per turn of the loop (`spawn_cap`), and each turn polls for 100ms.
fn fetch_parallel(list: &[String], processes: usize, argv: &[String], announce: bool) -> bool {
    use std::os::fd::AsRawFd;

    #[derive(PartialEq, Eq)]
    enum State {
        Free,
        Working,
        WaitCleanup,
    }
    struct Slot {
        state: State,
        child: Option<std::process::Child>,
        err: Option<std::fs::File>,
        buf: Vec<u8>,
        remote: usize,
    }
    let write_stderr = |bytes: &[u8]| {
        let _ = std::io::stderr().write_all(bytes);
    };

    let mut slots: Vec<Slot> = (0..processes)
        .map(|_| Slot { state: State::Free, child: None, err: None, buf: Vec::new(), remote: 0 })
        .collect();
    let (mut next, mut running, mut owner) = (0usize, 0usize, 0usize);
    let mut buffered: Vec<u8> = Vec::new();
    let mut failed = false;

    loop {
        for _ in 0..4 {
            if running >= processes {
                break;
            }
            // `fetch_next_remote()`: no remote left ends the spawning for this turn.
            let Some(name) = list.get(next) else { break };
            let i = slots.iter().position(|s| s.state == State::Free).expect("a free slot while below the cap");
            next += 1;
            let mut cmd = argv.to_vec();
            cmd.push(name.clone());
            if announce {
                println!("Fetching {name}");
            }
            match spawn_grouped(&cmd) {
                Ok((child, err)) => {
                    slots[i] = Slot {
                        state: State::Working,
                        child: Some(child),
                        err: Some(err),
                        buf: Vec::new(),
                        remote: next - 1,
                    };
                    running += 1;
                }
                Err(e) => {
                    eprintln!("error: cannot exec '{}': {}", cmd[0], crate::external::strerror(&e));
                    // `fetch_failed_to_start()`: `state->result = error(...)`, and 0 so
                    // the next remote is tried.
                    eprintln!("error: could not fetch {name}");
                    failed = true;
                }
            }
        }
        if running == 0 {
            break;
        }

        // `pp_buffer_io()`
        let mut pfds: Vec<libc::pollfd> = slots
            .iter()
            .map(|s| libc::pollfd {
                fd: match (&s.state, &s.err) {
                    (State::Working, Some(f)) => f.as_raw_fd(),
                    _ => -1,
                },
                events: libc::POLLIN | libc::POLLHUP,
                revents: 0,
            })
            .collect();
        loop {
            // SAFETY: `pfds` is a live buffer of `pfds.len()` pollfd records.
            if unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 100) } >= 0 {
                break;
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                eprintln!("fatal: poll: {}", crate::external::strerror(&e));
                crate::hosted::exit(128);
            }
        }
        for (slot, pfd) in slots.iter_mut().zip(&pfds) {
            if slot.state != State::Working || pfd.revents & (libc::POLLIN | libc::POLLHUP) == 0 {
                continue;
            }
            let mut chunk = [0u8; 8192];
            let Some(err) = slot.err.as_mut() else { continue };
            match err.read(&mut chunk) {
                Ok(0) => {
                    slot.err = None;
                    slot.state = State::WaitCleanup;
                }
                Ok(n) => slot.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
                Err(e) => {
                    eprintln!("fatal: read: {}", crate::external::strerror(&e));
                    crate::hosted::exit(128);
                }
            }
        }

        // `pp_output()`
        if slots[owner].state == State::Working && !slots[owner].buf.is_empty() {
            write_stderr(&slots[owner].buf);
            slots[owner].buf.clear();
        }

        // `pp_collect_finished()`
        while running > 0 {
            let Some(i) = slots.iter().position(|s| s.state == State::WaitCleanup) else { break };
            let code = match slots[i].child.take().map(|mut child| child.wait()) {
                Some(Ok(status)) => wait_status_code(&argv[0], status),
                _ => -1,
            };
            if code != 0 {
                let name = &list[slots[i].remote];
                slots[i]
                    .buf
                    .extend_from_slice(format!("could not fetch '{name}' (exit code: {code})\n").as_bytes());
                failed = true;
            }
            running -= 1;
            slots[i].state = State::Free;
            if i != owner {
                buffered.append(&mut slots[i].buf);
            } else {
                write_stderr(&slots[i].buf);
                slots[i].buf.clear();
                write_stderr(&buffered);
                buffered.clear();
                let n = processes;
                let step = (0..n).find(|k| slots[(owner + k) % n].state == State::Working).unwrap_or(n);
                owner = (owner + step) % n;
            }
        }
    }
    // `pp_cleanup()`
    write_stderr(&buffered);
    failed
}

/// `--recurse-submodules`' tri-state.
///
/// ```c
/// switch (get_fetch_recurse_config(task->sub, spf))
/// {
/// case RECURSE_SUBMODULES_ON_DEMAND:
///         if (!task->sub ||
///                 !string_list_lookup(&spf->changed_submodule_names,
///                                     task->sub->name))
///                 goto cleanup;
///         task->default_argv = "on-demand";
///         break;
/// case RECURSE_SUBMODULES_ON:
///         task->default_argv = "yes";
///         break;
/// case RECURSE_SUBMODULES_OFF:
///         goto cleanup;
/// }
/// ```
///
/// (`fetch_task_create()`, submodule.c.) `on-demand` is `yes` with one extra
/// gate: the submodule must appear in `changed_submodule_names`, the set
/// [`changed_submodule_names`] computes from the commits this fetch brought in.
///
/// **Deviation, deliberate and narrow.** git's *unset* default is
/// `RECURSE_SUBMODULES_DEFAULT`, which `get_fetch_recurse_config()` resolves to
/// `on-demand`, so a bare `git fetch` recurses on demand too. This build still
/// resolves the unset default to [`Recurse::No`] — only an explicit
/// `--recurse-submodules=on-demand` or `fetch.recurseSubmodules=on-demand`
/// selects the mode — because turning it on by default would change what every
/// fetch in a superproject does, and the gate below has only been measured
/// where it was asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recurse {
    Yes,
    No,
    OnDemand,
}

/// Parsed command-line options shared across every remote a single invocation
/// touches (`--all`/`--multiple` fan out but carry the same flags).
struct FetchOpts {
    /// `fetch.followRemoteHEAD` (`fetch_config.follow_remote_head`, git 2.56): the
    /// fallback for a remote whose own `remote.<name>.followRemoteHEAD` is unset.
    follow_remote_head: Option<FollowRemoteHead>,
    /// `GIT_REFLOG_ACTION`, or the whole command line as git composes it: `fetch` plus
    /// every argument, which is the prefix each stored ref's reflog line carries.
    reflog_action: String,
    /// `--set-upstream`: after the fetch, point `branch.<current>.remote`/`.merge` at the
    /// one branch that was fetched to `FETCH_HEAD`.
    set_upstream: bool,
    /// `--submodule-prefix`: what the recursing parent prepends to this fetch's own
    /// submodule announcements. Empty in the top-level superproject.
    submodule_prefix: String,
    /// The resolved `--recurse-submodules` mode. `fetch_one` reads it for one
    /// reason only: `check_for_new_submodule_commits()` is gated on
    /// `recurse_submodules != RECURSE_SUBMODULES_OFF`, so the ref tips
    /// [`changed_submodule_names`] needs are collected during the fetch and
    /// only when the mode can use them.
    recurse: Recurse,
    dry_run: bool,
    verbose: bool,
    quiet: bool,
    /// `verbosity` as `OPT__VERBOSITY()` counted it, which `transport_set_verbosity()` hands the transport
    /// (builtin/fetch.c:1599).
    verbosity: i32,
    force: bool,
    // `None` = neither the flag nor the config set it (git's "unspecified");
    // resolved to a concrete value from `fetch.prune`/`fetch.pruneTags` before
    // dispatch, so `Some(true)` here means "prune" regardless of origin.
    prune: Option<bool>,
    prune_tags: Option<bool>,
    /// Whether `prune`/`prune_tags` above came from the command line rather than from
    /// `fetch.prune`/`fetch.pruneTags`.
    ///
    /// git keeps the distinction because `remote.<name>.prune`/`remote.<name>.pruneTags` sit
    /// *between* the two (`do_fetch()`: command line, then `remote->prune`, then
    /// `config->prune`), and the remote is only known once a fetch is under way.
    prune_from_cli: bool,
    prune_tags_from_cli: bool,
    tags: Option<Tags>,
    shallow: Option<Shallow>,
    /// `--update-shallow`: let a shallow remote add roots to `.git/shallow` rather than
    /// rejecting the refs that would need them.
    update_shallow: bool,
    /// `--porcelain`: rows go to stdout in the machine-readable layout.
    porcelain: bool,
    /// `--write-fetch-head` (git's default) / `--no-write-fetch-head`.
    write_fetch_head: bool,
    /// `-a`/`--append`: add to the existing FETCH_HEAD instead of truncating it.
    append: bool,
    /// `--progress` forced on / `--no-progress` forced off / unset = auto.
    progress: Option<bool>,
    /// `-k`/`--keep`.
    keep: bool,
    /// Resolved `--show-forced-updates` / `fetch.showForcedUpdates`.
    show_forced_updates: bool,
    /// `--prefetch`: every destination moves under `refs/prefetch/`.
    prefetch: bool,
    /// `-u`/`--update-head-ok`.
    update_head_ok: bool,
    /// Resolved `--write-commit-graph` / `fetch.writeCommitGraph`.
    write_commit_graph: bool,
    /// `fetch.output=compact`.
    compact: bool,
    /// Resolved `-j`/`--jobs` / `fetch.parallel`, always at least 1.
    jobs: usize,
    /// `--depth` value the transport refuses (`transport: invalid depth option`).
    depth_junk: Option<String>,
    /// `--upload-pack <path>`; `remote.<name>.uploadpack` supplies the per-remote default.
    upload_pack: Option<String>,
    /// `-o`/`--server-option`, repeatable; `remote.<name>.serverOption` supplies the default.
    server_options: Vec<BString>,
    /// The refspecs `--refmap` supplied, already parsed. `None` means no `--refmap` was given at all,
    /// which is what decides whether the configured refspecs act as the opportunistic ones.
    refmap: Option<Vec<gix::refspec::RefSpec>>,
    /// `--refmap` was given without a command-line refspec; `get_ref_map()` refuses that, but only once
    /// the remote has been reached (`refmap.nr` is read after `transport_get_remote_refs()`).
    refmap_without_refspecs: bool,
    /// `--negotiation-restrict`/`--negotiation-tip`, still unresolved. `None` means the flag was never
    /// given, which is what tells the negotiator to start from every local ref instead.
    negotiation_restrict: Option<Vec<String>>,
    /// `--negotiation-include`, still unresolved. `None` defers to `remote.<name>.negotiationInclude`,
    /// which is per-remote and therefore only known once a remote has been picked.
    negotiation_include: Option<Vec<String>>,
    /// `--negotiate-only`: print the common commits the remote acknowledged and fetch nothing.
    negotiate_only: bool,
    /// `--atomic`: apply the ref updates as one transaction, or none of them.
    atomic: bool,
    /// `--refetch`: ask for everything, sending no `have` at all.
    refetch: bool,
    /// `--filter=<spec>`: the object filter this fetch asks the remote to apply,
    /// parsed up front so an invalid spec is refused before a connection is
    /// made, the way `cmd_fetch`'s option table does it.
    filter: Option<gix::protocol::fetch::filter::Filter>,
    /// Whether `--no-filter` was given. `fetch_one_setup_partial()` checks it
    /// before anything else, so it overrides the filter a partial clone would
    /// otherwise inherit from `remote.<name>.partialclonefilter`.
    no_filter: bool,
    /// `--auto-maintenance`/`--auto-gc`, on by default: run `maintenance run --auto` on the way out.
    auto_maintenance: bool,
    /// `-4`/`--ipv4` and `-6`/`--ipv6`, git's `transport_family`. `None` is `TRANSPORT_FAMILY_ALL`.
    address_family: Option<gix::protocol::transport::AddressFamily>,
}

impl Default for FetchOpts {
    fn default() -> Self {
        FetchOpts {
            follow_remote_head: None,
            reflog_action: "fetch".to_string(),
            dry_run: false,
            verbose: false,
            quiet: false,
            verbosity: 0,
            force: false,
            prune: None,
            prune_tags: None,
            prune_from_cli: false,
            prune_tags_from_cli: false,
            tags: None,
            shallow: None,
            update_shallow: false,
            porcelain: false,
            // git writes FETCH_HEAD unless `--no-write-fetch-head` is given.
            write_fetch_head: true,
            append: false,
            progress: None,
            keep: false,
            show_forced_updates: true,
            prefetch: false,
            update_head_ok: false,
            write_commit_graph: false,
            compact: false,
            jobs: 1,
            upload_pack: None,
            depth_junk: None,
            server_options: Vec::new(),
            refmap: None,
            refmap_without_refspecs: false,
            negotiation_restrict: None,
            negotiation_include: None,
            negotiate_only: false,
            atomic: false,
            refetch: false,
            filter: None,
            no_filter: false,
            set_upstream: false,
            submodule_prefix: String::new(),
            recurse: Recurse::No,
            // "This is enabled by default."
            auto_maintenance: true,
            address_family: None,
        }
    }
}

/// One line of the git-style per-ref summary.
struct Line {
    flag: char,
    summary: String,
    from: String,
    to: String,
    reason: &'static str,
    /// git's `enum fetch_head_status` as an ordering key: `FETCH_HEAD_MERGE` (0),
    /// `FETCH_HEAD_NOT_FOR_MERGE` (1), `FETCH_HEAD_IGNORE` (2). `store_updated_refs()`
    /// walks the ref map once per value in enum order and both writes `FETCH_HEAD` and
    /// collects the summary rows inside that loop, so the key orders the summary too.
    status: u8,
    /// Set for a row automatic tag following only recovered on git's second pass.
    /// `backfill_tags()` calls `store_updated_refs()` a *second* time
    /// (builtin/fetch.c:2050), and that call runs its own status-major double
    /// loop and appends to the same display array, so every backfilled row lands
    /// behind every first-pass row — including the `FETCH_HEAD_IGNORE` ones the
    /// status key would otherwise sort last. It is the outer sort key.
    backfill: bool,
    /// Value the ref held before the fetch, for `--porcelain`'s second column.
    old: gix::ObjectId,
    /// Value it holds afterwards, for `--porcelain`'s third column.
    new: gix::ObjectId,
    /// Full local ref name for `--porcelain`'s fourth column (`FETCH_HEAD` for
    /// the rows that have no tracking ref).
    full: String,
}

/// The `.git/FETCH_HEAD` sink for one `git fetch` invocation.
///
/// git opens the file once per command and appends for every remote after the
/// first, so `--all`/`--multiple` accumulate rather than overwrite; `-a` starts
/// in append mode from the outset. Under `--dry-run` or `--no-write-fetch-head`
/// nothing is opened at all.
struct FetchHead {
    path: std::path::PathBuf,
    enabled: bool,
    truncate: bool,
}

impl FetchHead {
    /// git's `truncate_fetch_head()`, called from the two places that begin a
    /// fetch:
    ///
    /// ```c
    /// /* if not appending, truncate FETCH_HEAD */
    /// if (!append && write_fetch_head) {
    ///         retcode = truncate_fetch_head();
    ///         if (retcode)
    ///                 goto cleanup;
    /// }
    /// ```
    ///
    /// (`do_fetch()`, builtin/fetch.c:1912-1917, and the same guard at the head of
    /// `fetch_multiple()`, builtin/fetch.c:2292-2296.) It runs *before* the refs are
    /// advertised, so a fetch that then fails — an unreachable remote, a refspec
    /// naming nothing — still leaves `FETCH_HEAD` behind as an empty file rather
    /// than with the previous fetch's rows in it. Writing the rows lazily would
    /// keep the stale content in exactly those cases.
    fn truncate_now(&mut self) -> Result<()> {
        if !self.enabled || !self.truncate {
            return Ok(());
        }
        std::fs::File::create(&self.path)?;
        self.truncate = false;
        Ok(())
    }

    /// Write one remote's rows, merge candidates first, exactly as git's two
    /// passes over `store_updated_refs` do.
    fn write(&mut self, rows: &[(String, bool)]) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(self.truncate)
            .append(!self.truncate)
            .open(&self.path)?;
        self.truncate = false;
        for for_merge in [true, false] {
            for (note, _) in rows.iter().filter(|(_, m)| *m == for_merge) {
                writeln!(f, "{note}")?;
            }
        }
        Ok(())
    }
}

/// Prepend `+` (force) to a refspec string unless it is already forced or a
/// negative/exclude spec (`^`).
fn forced(spec: BString) -> BString {
    match spec.first() {
        Some(b'+') | Some(b'^') => spec,
        _ => {
            let mut out = BString::from("+");
            out.extend_from_slice(&spec);
            out
        }
    }
}

/// git's `filter_prefetch_refspec`: move every destination under
/// `refs/prefetch/`, drop the specs that target `refs/tags/` or have no
/// destination at all, and force the rest.
///
/// A destination that already starts with `refs/` keeps the remainder
/// (`refs/remotes/origin/*` → `refs/prefetch/remotes/origin/*`); anything else is
/// appended whole.
fn prefetch_spec(spec: &BStr) -> Option<BString> {
    let s = spec.to_str().ok()?;
    let s = s.strip_prefix('+').unwrap_or(s);
    if s.starts_with('^') {
        return Some(spec.to_owned());
    }
    let (src, dst) = s.split_once(':')?;
    if dst.is_empty() || dst.starts_with("refs/tags/") {
        return None;
    }
    let tail = dst.strip_prefix("refs/").unwrap_or(dst);
    Some(BString::from(format!("+{src}:refs/prefetch/{tail}")))
}

/// git's minimum width for the `<from>` column (`refcol_width` in
/// `builtin/fetch.c`, which starts at 10 and only grows).
const REFCOL_WIDTH: usize = 10;

/// The URL as `git fetch` shows it in the `From …` header and in every
/// FETCH_HEAD row: trailing slashes are dropped, and a trailing `.git` with it
/// (`store_updated_refs` computes `url_len` exactly this way).
fn display_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let trimmed = match trimmed.strip_suffix(".git") {
        // git requires more than four characters before the suffix, so a bare
        // `.git` (or `x.git`) keeps its name.
        Some(head) if head.len() > 1 => head,
        _ => trimmed,
    };
    strip_userinfo(trimmed)
}

/// Drop the `user@` / `user:password@` from a URL's authority, which is what
/// makes `git fetch` over ssh say `From github.com:owner/repo` rather than
/// `From git@github.com:owner/repo`.
///
/// Measured against stock git 2.55.0 rather than inferred, because the scp-like
/// spelling and the URL spelling delimit the authority differently:
///
/// ```text
/// git@github.com:owner/repo.git        -> github.com:owner/repo
/// ssh://git@github.com/owner/repo.git  -> ssh://github.com/owner/repo
/// https://github.com/owner/repo.git    -> https://github.com/owner/repo
/// ```
///
/// The scheme survives; only the userinfo goes. The authority ends at the first
/// `/` in the URL form and at the first `:` in the scp-like one, so the `@` is
/// only honoured before that — otherwise a path that happens to contain `@`
/// (`host:mail@archive`) would lose its leading component.
fn strip_userinfo(url: &str) -> String {
    let (scheme, rest) = match url.find("://") {
        Some(i) => url.split_at(i + 3),
        None => ("", url),
    };
    let authority_end = if scheme.is_empty() {
        rest.find(':').unwrap_or(rest.len())
    } else {
        rest.find('/').unwrap_or(rest.len())
    };
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{scheme}{}", &rest[at + 1..]),
        None => format!("{scheme}{rest}"),
    }
}

/// The number of hex characters `git fetch` abbreviates object ids to in its
/// summary, which also fixes the summary column width
/// (`TRANSPORT_SUMMARY_WIDTH` is `2 * DEFAULT_ABBREV + 3`).
///
/// `core.abbrev` overrides git's built-in 7; `auto` and out-of-range values fall
/// back to it. git additionally lengthens an abbreviation that would be
/// ambiguous in the local object database, which this port does not do.
fn abbrev_len(repo: &gix::Repository) -> usize {
    const FALLBACK: usize = 7;
    let max = repo.object_hash().len_in_hex();
    repo.config_snapshot()
        .string("core.abbrev")
        .map(|v| v.to_string())
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| (4..=max).contains(n))
        .unwrap_or(FALLBACK)
}

/// git's compact `fetch.output` (`print_compact()`, builtin/fetch.c:807-827):
/// identical names show the local side as `*`; otherwise the local name is
/// replaced by `*` inside the remote one, or failing that the remote name inside
/// the local one, once and only on whole `/`-separated components.
fn compact(from: &str, to: &str) -> (String, String) {
    if from == to {
        return (from.to_string(), "*".to_string());
    }
    if let Some(r) = find_and_replace(from, to) {
        (r, to.to_string())
    } else if let Some(l) = find_and_replace(to, from) {
        (from.to_string(), l)
    } else {
        (from.to_string(), to.to_string())
    }
}

/// `find_and_replace()` (builtin/fetch.c:780-805): the needle at the end of the
/// haystack, else its first occurrence, becomes `*` when it starts the haystack
/// or follows a `/` and ends it or precedes a `/`, so `HEAD` is not found in
/// `FETCH_HEAD`.
fn find_and_replace(haystack: &str, needle: &str) -> Option<String> {
    let at = if haystack.ends_with(needle) {
        haystack.len() - needle.len()
    } else {
        haystack.find(needle)?
    };
    if at > 0 && haystack.as_bytes()[at - 1] != b'/' {
        return None;
    }
    let end = at + needle.len();
    if end < haystack.len() && haystack.as_bytes()[end] != b'/' {
        return None;
    }
    Some(format!("{}*{}", &haystack[..at], &haystack[end..]))
}

/// The `<kind> '<what>' of <url>` tail of a FETCH_HEAD row, from the full remote
/// ref name (git's `store_updated_refs`).
fn fetch_head_note(id: gix::ObjectId, for_merge: bool, remote_ref: &str, url: &str) -> String {
    let (kind, what) = match remote_ref {
        "HEAD" => ("", ""),
        r if r.starts_with("refs/heads/") => ("branch", &r["refs/heads/".len()..]),
        r if r.starts_with("refs/tags/") => ("tag", &r["refs/tags/".len()..]),
        r if r.starts_with("refs/remotes/") => ("remote-tracking branch", &r["refs/remotes/".len()..]),
        r => ("", r),
    };
    let mut note = format!(
        "{}\t{}\t",
        id.to_hex(),
        if for_merge { "" } else { "not-for-merge" }
    );
    if !what.is_empty() {
        if !kind.is_empty() {
            note.push_str(kind);
            note.push(' ');
        }
        note.push_str(&format!("'{what}' of "));
    }
    note.push_str(url);
    note
}

/// git's glob rules for a *fetch* refspec (`parse_refspec()` in `refspec.c`).
///
/// A `*` on one side must be matched by a `*` on the other, and a pattern source with no destination at all
/// is refused — `refs/heads/*` alone would name a set of refs with nowhere to put them. Negative (`^`) specs
/// carry only a left-hand side and are exempt from the second rule.
pub(super) fn refspec_globs_agree(spec: &str) -> bool {
    let (negative, body) = match spec.strip_prefix('^') {
        Some(rest) => (true, rest),
        None => (false, spec.strip_prefix('+').unwrap_or(spec)),
    };
    // git splits on the *last* colon.
    let (src, dst) = match body.rfind(':') {
        Some(at) => (&body[..at], Some(&body[at + 1..])),
        None => (body, None),
    };
    let dst_is_glob = dst.is_some_and(|d| d.contains('*'));
    if !src.is_empty() && src.contains('*') {
        if dst.is_some() && !dst_is_glob {
            return false;
        }
        if dst.is_none() && !negative {
            return false;
        }
    } else if dst_is_glob {
        return false;
    }
    true
}

/// git's wording for two remote refs mapped onto one local ref, when the vendored
/// ref-map validation reports that collision.
///
/// `store_updated_refs()` (`builtin/fetch.c`) keeps a hash of the local names it
/// is about to write and dies on the second claim to one:
///
/// ```c
/// die(_("Cannot fetch both %s and %s to %s"),
///     old->name, rm->name, rm->peer_ref->name);
/// ```
///
/// The vendored parser finds the same collision but describes it as a refspec
/// mapping issue and names the specs rather than the refs, so the error is
/// re-rendered here — the two colliding sources in the order the validator
/// recorded them, and the destination they both wanted.
///
/// Returns `None` when `err` is about something else.
fn refspec_collision(validate: &gix::refspec::match_group::validate::Error) -> Option<String> {
    let gix::refspec::match_group::validate::Issue::Conflict {
        destination_full_ref_name,
        sources,
        ..
    } = validate.issues.first()?;
    let first = sources.first()?;
    let second = sources.get(1)?;
    Some(format!("Cannot fetch both {first} and {second} to {destination_full_ref_name}"))
}

/// The protocol version this repository's configuration selects.
///
/// `protocol.version` with git's default of 2 when the key is unset, and 2 again
/// for a value outside the three git knows — the commands that care validate the
/// value themselves and refuse before they reach this.
fn protocol_version(repo: &gix::Repository) -> u8 {
    // `get_protocol_version_config()` (protocol.c:27): `repo_config_get_string_tmp()`,
    // which dies through `git_die_config()` on a valueless key.
    crate::config::config_get_string(Some(repo), "protocol.version")
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|v| matches!(v, 0 | 1 | 2))
        .unwrap_or(2)
}

/// Whether a negative refspec is one git accepts and this port can safely drop.
///
/// `parse_refspec()` (refspec.c) validates a negative spec's source with
/// `check_refname_format(src, REFNAME_ALLOW_ONELEVEL | …)`, so `^main` is a legal
/// refspec — but `omit_name_by_refspec()` then compares it to the *advertised*
/// names, which are `HEAD` or `refs/…` and nothing else. A source that is neither
/// therefore excludes nothing, and dropping the spec is indistinguishable from
/// keeping it. Sources that begin with `refs/` (or are `HEAD`) really can match,
/// so they are kept and parsed as usual.
///
/// Returns `false` for anything that is not a negative refspec, so the caller can
/// use it as a plain filter.
fn negative_spec_is_inert(spec: &str) -> bool {
    let Some(src) = spec.strip_prefix('^') else {
        return false;
    };
    !src.is_empty()
        && !src.contains(':')
        && !src.starts_with("refs/")
        && src != "HEAD"
        && gix::refspec::parse(
            format!("^refs/{src}").as_str().into(),
            gix::refspec::parse::Operation::Fetch,
        )
        .is_ok()
}

/// Whether the vendored parser accepts `spec`, with git's one documented
/// exception folded back in.
///
/// `refspec_item_init_or_die()` ends on `die("invalid refspec '%s'", refspec)` for
/// everything it cannot parse — a second `*` on either side, a negative spec with
/// a destination, an empty source next to an empty destination. This port reports
/// the same sentence at the same exit code rather than surfacing the parser's own
/// wording, which names the internal rule rather than the argument.
///
/// The exception is [`negative_spec_is_inert`]: git's negative sources may be
/// one-level names and the vendored parser's may not, so those are checked with a
/// `refs/` prefix bolted on and accepted here.
pub(super) fn refspec_is_valid(spec: &str) -> bool {
    negative_spec_is_inert(spec)
        || gix::refspec::parse(spec.into(), gix::refspec::parse::Operation::Fetch).is_ok()
}

/// `remote.<name>.vcs` — the foreign-SCM helper a remote is reached through.
///
/// `remote_get_1()` records it as `remote->foreign_vcs` (remote.c:571-573), and
/// `transport_get()` (transport.c:1239, :1251-1253) then hands the *whole*
/// connection to `git-remote-<vcs>` instead of looking at the URL's scheme:
///
/// ```c
/// helper = remote->foreign_vcs;
/// …
/// if (helper) {
///         transport_helper_init(ret, helper);
/// ```
///
/// The helper speaks the remote-helper protocol (`capabilities`, `list`,
/// `import`/`export`) over its own stdio, and this port has no
/// `transport-helper.c` — its `remote-ext`/`remote-fd`/`remote-http` verbs are
/// individual helpers, not the machinery that drives one. So the setting is
/// read and the command *refuses*, rather than ignoring it and connecting to
/// the URL directly with the git protocol: for a `[remote "hg"] vcs = hg`
/// remote that URL is not a git repository at all, and the git-protocol attempt
/// would fail somewhere further along with a diagnostic about the wrong thing.
///
/// Returns the configured helper name, or `None` when the key is unset.
///
/// An **empty** value counts as set: `git_config_string()` stores `""`, so
/// `transport_get()`'s `if (helper)` is still true and stock reaches for
/// `git-remote-` — `git: 'remote-' is not a git command.` followed by
/// `fatal: remote helper '' aborted session`, exit 128. Treating it as unset
/// here would connect over the git protocol instead, which is the silent wrong
/// thing this gate exists to prevent.
pub(super) fn foreign_vcs(repo: &gix::Repository, remote_name: Option<&str>) -> Option<String> {
    let name = remote_name?;
    repo.config_snapshot()
        .plumbing()
        .string_by("remote", Some(gix::bstr::BStr::new(name.as_bytes())), "vcs")
        .map(|v| v.to_string())
}

/// [`foreign_vcs`] as a gate: `Some(code)` is the exit status the caller must
/// return, after the refusal has been reported.
pub(super) fn reject_foreign_vcs(
    repo: &gix::Repository,
    remote_name: Option<&str>,
) -> Option<ExitCode> {
    let vcs = foreign_vcs(repo, remote_name)?;
    let name = remote_name.unwrap_or_default();
    eprintln!(
        "fatal: remote.{name}.vcs={vcs} needs the git-remote-{vcs} helper protocol, \
         which is not ported"
    );
    Some(ExitCode::from(128))
}

/// The program to run instead of `git-upload-pack` on the other end.
///
/// `--upload-pack` wins over `remote.<name>.uploadpack`, which git reads in `get_upload_pack()`.
pub(super) fn upload_pack_program(
    repo: &gix::Repository,
    remote_name: Option<&str>,
    opts_upload_pack: Option<&str>,
) -> Option<BString> {
    if let Some(program) = opts_upload_pack {
        return Some(program.into());
    }
    let name = remote_name?;
    repo.config_snapshot()
        .string(&format!("remote.{name}.uploadpack"))
        .map(|v| v.to_owned())
}

/// The program the other end runs for `service`, with this binary supplied as
/// the default when the other end is *this* machine.
///
/// `explicit` is what the command line and `remote.<name>.uploadpack` /
/// `receivepack` already settled between them (`get_upload_pack()` /
/// `get_receive_pack()`), and it always wins: a caller that named a program
/// gets that program.
///
/// What this adds is the case where neither named one and the URL is local.
/// git still spawns the bare name `git-upload-pack` there, but only after
/// `setup_path()` (`exec-cmd.c`, called from `git.c:main()`) has prepended its
/// own exec-path to `PATH`, so the service is always the same installation as
/// the parent process. zvcs has no directory of `git-*` programs to prepend —
/// one binary serves every helper — so the equivalent is to name that binary
/// outright. Without this a local clone or fetch hands pack generation to
/// whichever `git-upload-pack` happens to come first on `PATH`, which can be a
/// different git, or a different *build* of zvcs, and the pack that lands is
/// then not the one this process would have written.
///
/// Remote URLs are deliberately left alone. Over ssh, `git://` or http the
/// value names a program on the far machine, where a path out of this
/// process's filesystem means nothing — so those keep the bare service name
/// and the far end resolves it.
pub(super) fn local_service_program(
    url: Option<&gix::Url>,
    explicit: Option<BString>,
    service: &str,
) -> Option<BString> {
    if explicit.is_some() {
        return explicit;
    }
    // `Scheme::File` is what gix classifies both `file://` URLs and bare
    // filesystem paths as, which is the same set git treats as local.
    if url?.scheme != gix::url::Scheme::File {
        return None;
    }
    let exe = crate::hosted::git_exe().ok()?;
    let exe = gix::path::into_bstr(exe).into_owned();

    // The local transport hands an override to a shell (`conn->use_shell = 1`
    // in `git_connect()`, and `command_may_be_shell_script()` here), so the
    // path has to survive word splitting. Single-quote it, closing and
    // reopening around any embedded quote, which is the only byte that can end
    // the literal.
    let mut out = BString::from("'");
    for &byte in exe.iter() {
        if byte == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(byte);
        }
    }
    out.extend_from_slice(b"' ");
    out.extend_from_slice(service.as_bytes());
    Some(out)
}

/// The protocol-v2 server options to transmit.
///
/// Resolve one `--negotiation-restrict`/`--negotiation-tip`/`--negotiation-include` argument into the
/// commits it names, appending them to `out`.
///
/// This is git's `get_negotiation_tips()`. An argument carrying glob specials is matched against ref
/// names — with `refs/` prepended when it doesn't start there already, as `for_each_glob_ref_in()`
/// does — and warns when it matches nothing. Anything else is resolved as a revision; a full object
/// id that isn't in the database is fatal, while a name that simply doesn't resolve contributes no
/// tip and no diagnostic.
fn resolve_negotiation_tip(
    repo: &gix::Repository,
    flag: &str,
    arg: &str,
    out: &mut Vec<gix::ObjectId>,
) -> Result<Option<Verdict>> {
    if arg.contains(['*', '?', '[']) {
        let pattern = if arg.starts_with("refs/") {
            arg.to_string()
        } else {
            format!("refs/{arg}")
        };
        let before = out.len();
        for r in repo.references()?.all()? {
            let mut r = r.map_err(anyhow::Error::msg)?;
            if gix::glob::wildmatch(
                pattern.as_str().into(),
                r.name().as_bstr(),
                gix::glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL,
            ) {
                out.push(r.peel_to_id_in_place()?.detach());
            }
        }
        if out.len() == before {
            eprintln!("warning: ignoring {flag}={arg} because it does not match any refs");
        }
        return Ok(None);
    }
    match repo.rev_parse_single(arg) {
        Ok(id) => out.push(id.detach()),
        Err(_) => {
            // A fully spelled object id is a promise that the object exists, so git says so and stops
            // rather than quietly negotiating without it.
            if arg.len() == repo.object_hash().len_in_hex() && arg.bytes().all(|b| b.is_ascii_hexdigit()) {
                eprintln!("fatal: the object {arg} does not exist");
                return Ok(Some(Verdict::Fatal));
            }
        }
    }
    Ok(None)
}

/// Resolve every negotiation tip and include for one remote, honouring
/// `remote.<name>.negotiationInclude` when `--negotiation-include` wasn't given.
fn negotiation_restrictions(
    repo: &gix::Repository,
    remote_name: Option<&str>,
    opts: &FetchOpts,
) -> Result<Result<gix::protocol::fetch::negotiate::Restrictions, Verdict>> {
    let mut out = gix::protocol::fetch::negotiate::Restrictions::default();
    // `set_transport_options()` falls back on `remote.<name>.negotiationRestrict` when the command line
    // named no tip, and reports the same diagnostics under the config key's name.
    let restrict: Vec<String> = match &opts.negotiation_restrict {
        Some(args) => args.clone(),
        None => negotiation_restrict_config(repo, remote_name),
    };
    if !restrict.is_empty() {
        let mut tips = Vec::new();
        for arg in &restrict {
            if let Some(verdict) = resolve_negotiation_tip(repo, "--negotiation-restrict", arg, &mut tips)? {
                return Ok(Err(verdict));
            }
        }
        out.tips = Some(tips);
    }
    // "If this option is not specified on the command line, then any `remote.<name>.negotiationInclude`
    // config values for the current remote are used instead."
    let include: Vec<String> = match &opts.negotiation_include {
        Some(args) => args.clone(),
        None => remote_name
            .map(|name| {
                repo.config_snapshot()
                    .strings(&format!("remote.{name}.negotiationInclude"))
                    .map(|values| values.iter().map(ToString::to_string).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default(),
    };
    for arg in &include {
        if let Some(verdict) = resolve_negotiation_tip(repo, "--negotiation-include", arg, &mut out.always_have)? {
            return Ok(Err(verdict));
        }
    }
    // `add_oids_to_set()` puts them in an oidset that starts as `OIDSET_INIT`, and
    // every request writes them in its iteration order, each once (fetch-pack.c:497-514,
    // :1351-1364, :2248-2249).
    out.always_have = crate::oidhash::oidset_init_order(&out.always_have);
    Ok(Ok(out))
}

/// `remote.<name>.negotiationRestrict`, the per-remote default for `--negotiation-restrict`.
///
/// It is a `parse_transport_option()` list, like `remote.<name>.serverOption`: repeatable, and a blank
/// value in a higher-priority file discards everything inherited so far.
pub(super) fn negotiation_restrict_config(repo: &gix::Repository, remote_name: Option<&str>) -> Vec<String> {
    let Some(name) = remote_name else {
        return Vec::new();
    };
    repo.config_snapshot()
        .strings(&format!("remote.{name}.negotiationRestrict"))
        .map(|values| {
            values.into_iter().fold(Vec::new(), |mut acc, value| {
                if value.is_empty() {
                    acc.clear();
                } else {
                    acc.push(value.to_string());
                }
                acc
            })
        })
        .unwrap_or_default()
}

/// `--server-option` replaces `remote.<name>.serverOption` rather than adding to it, as documented: "These
/// server options can be overridden by the `--server-option=` command line arguments."
pub(super) fn server_options_for(
    repo: &gix::Repository,
    remote_name: Option<&str>,
    from_command_line: &[BString],
) -> Vec<BString> {
    if !from_command_line.is_empty() {
        return from_command_line.to_vec();
    }
    let Some(name) = remote_name else {
        return Vec::new();
    };
    repo.config_snapshot()
        .strings(&format!("remote.{name}.serverOption"))
        .map(|values| {
            values
                .into_iter()
                // An empty value in a higher-priority file clears everything inherited so far.
                .fold(Vec::new(), |mut acc, v| {
                    if v.is_empty() {
                        acc.clear();
                    } else {
                        acc.push(v.to_owned());
                    }
                    acc
                })
        })
        .unwrap_or_default()
}

/// Whether git's `remote_get(NULL)` would come back NULL here — no remote is named
/// by `branch.<current>.remote`, there is no sole configured remote to fall back on,
/// and `origin` is not configured either.
///
/// Only that one gitoxide error stands for git's NULL. The rest (an unparsable URL,
/// a malformed refspec on a remote that *is* configured) are failures git reaches
/// with a remote in hand and dies on, so they must keep unwinding.
fn default_fetch_remote_missing(repo: &gix::Repository) -> bool {
    matches!(
        repo.find_fetch_remote(None),
        Err(gix::remote::find::for_fetch::Error::ExactlyOneRemoteNotAvailable)
    )
}

/// Whether `do_fetch()` took a ref lock, which is the first `activate_tempfile()` of the process.
///
/// That first call runs `sigchain_push_common(remove_tempfiles_on_signal)` (tempfile.c:112-120),
/// which saves the `SIGPIPE` handler in force at that moment on the signal's stack
/// (sigchain.c:45-52). Inside `do_fetch()` that handler is the `SIG_IGN` `fetch_one()` pushed
/// (builtin/fetch.c:2494-2498), so its `sigchain_pop(SIGPIPE)` restores `SIG_IGN` rather than
/// `unlock_pack_on_signal()`, and `SIGPIPE` stays ignored for `transport_disconnect()`.
static REF_LOCK_TAKEN: AtomicBool = AtomicBool::new(false);

/// A ref transaction of `do_fetch()` was prepared, locking its refs.
fn note_ref_lock() {
    REF_LOCK_TAKEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// `transport_disconnect(gtransport)` after `do_fetch()` returned (builtin/fetch.c:2496-2500).
///
/// Unless nothing was fetched, `fetch_refs_via_pack()` has already closed the connection
/// (transport.c:455-465); otherwise `disconnect_git()` writes the closing flush
/// (transport.c:1020-1030). Into a closed pipe, its `packet_flush()` dies
/// `unable to write flush packet: Broken pipe` (pkt-line.c:93-98) where `SIGPIPE` is still
/// ignored (see [`REF_LOCK_TAKEN`]), and otherwise `unlock_pack_on_signal()` re-raises the
/// signal, which kills the process (builtin/fetch.c:222-227): the `EPIPE` returned for that
/// reaches [`crate::sigpipe`] at the top, or `pull`, whose `run_fetch()` sees a failed child.
fn disconnect(verdict: Verdict) -> Result<Verdict> {
    if verdict == Verdict::Fatal || !gix::protocol::take_closing_flush_broken_pipe() {
        return Ok(verdict);
    }
    if REF_LOCK_TAKEN.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("fatal: unable to write flush packet: Broken pipe");
        return Ok(Verdict::Fatal);
    }
    Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into())
}

/// Run the fetch pipeline for a single remote and print its summary.
#[allow(clippy::too_many_arguments)]
fn fetch_one(
    repo: &gix::Repository,
    name_or_url: Option<&BStr>,
    refspecs: &[&str],
    prune_tags_ok: bool,
    opts: &FetchOpts,
    upstream: Option<&(String, Vec<String>)>,
    fetch_head: &mut FetchHead,
    progress: &mut prodash::tree::Item,
    tips: &mut SubmoduleTips,
) -> Result<Verdict> {
    // A local path that is not a repository never reaches the transport in git:
    // `enter_repo()` fails on the other side and `die_initial_contact()` follows.
    // ```c
    // static int add_fetch_refspec(struct remote *remote, const char *ref)
    // {
    //         refspec_append(&remote->fetch, ref);
    //         return 0;
    // }
    // ```
    //
    // `refspec_append()` ends in `refspec_item_init_or_die()`, so a
    // `remote.<name>.fetch` that is not a valid refspec kills the command inside
    // `remote_get()` — before the transport, before `FETCH_HEAD` is touched, and
    // with the same `fatal: invalid refspec '<spec>'` a bad command-line refspec
    // earns. gitoxide instead fails to build the remote at all, which sent the
    // *name* down the URL path and truncated `FETCH_HEAD` on the way.
    if let Some(name) = name_or_url.map(ToString::to_string) {
        for spec in crate::config::multi_values(repo, &format!("remote.{name}.fetch")) {
            if !refspec_globs_agree(&spec) || !refspec_is_valid(&spec) {
                eprintln!("fatal: invalid refspec '{spec}'");
                return Ok(Verdict::Fatal);
            }
        }
    }
    if let Some(v) = opts.depth_junk.as_deref() {
        eprintln!("fatal: transport: invalid depth option '{v}'");
        return Ok(Verdict::Fatal);
    }
    if let Some(spec) = name_or_url {
        let spec = spec.to_string();
        let is_bundle = || {
            gix::url::parse(spec.as_str().into()).is_ok_and(|url| {
                super::special_transport::bundle_file(&url, crate::setup::setup_cwd(repo).as_deref()).is_some()
            })
        };
        if repo.try_find_remote(spec.as_str()).is_none() && !is_bundle() {
            if let Some(bad) = super::send_pack::local_dest_that_is_not_a_repository(&spec, crate::setup::setup_cwd(repo).as_deref()) {
                fetch_head.truncate_now()?;
                crate::transport_err::enter_repo_fatal(&bad);
                return Ok(Verdict::Fatal);
            }
        }
    }
    let mut remote = repo.find_fetch_remote(name_or_url)?;
    let remote_name = remote.name().map(|n| n.as_bstr().to_string());

    // `do_fetch()` resolves pruning only once the remote is in hand, because
    // `remote.<name>.prune`/`remote.<name>.pruneTags` sit between the command line and
    // `fetch.prune`/`fetch.pruneTags`. `opts` already carries the outer two levels collapsed,
    // so the remote layer only applies when the command line was silent.
    let prune = if opts.prune_from_cli {
        opts.prune
    } else {
        remote_name
            .as_deref()
            .and_then(|name| repo.config_snapshot().boolean(&format!("remote.{name}.prune")))
            .or(opts.prune)
    };
    let prune_tags = if opts.prune_tags_from_cli {
        opts.prune_tags
    } else {
        remote_name
            .as_deref()
            .and_then(|name| repo.config_snapshot().boolean(&format!("remote.{name}.pruneTags")))
            .or(opts.prune_tags)
    };
    // ```c
    // maybe_prune_tags = prune_tags_ok && prune_tags;
    // if (maybe_prune_tags && remote_via_config)
    //         refspec_append(&remote->fetch, TAG_REFSPEC);
    //
    // if (maybe_prune_tags && (argc || !remote_via_config))
    //         refspec_append(&rs, TAG_REFSPEC);
    // ```
    //
    // (`fetch_one()`, builtin/fetch.c:2464-2469.) `argc` there counts the
    // refspecs after the remote, which `prune_tags_ok` has already ruled out, so
    // the second append is the one a URL or an unconfigured name takes: the tag
    // refspec becomes a command-line refspec, and with it there is no `HEAD`
    // fallback and every `FETCH_HEAD` row is a merge candidate.
    let prune_tags = if prune_tags_ok { prune_tags } else { Some(false) };
    let tag_refspec_on_command_line = prune_tags == Some(true) && remote_name.is_none();
    let mut cli_refspecs: Vec<&str> = refspecs.to_vec();
    if tag_refspec_on_command_line {
        cli_refspecs.push("refs/tags/*:refs/tags/*");
    }
    let refspecs: &[&str] = &cli_refspecs;

    // `transfer.credentialsInUrl` is checked before any connection is opened,
    // where git checks it.
    if credentials_in_url(repo, remote.url(gix::remote::Direction::Fetch)) == Verdict::Fatal {
        return Ok(Verdict::Fatal);
    }

    // The configured fetch refspecs, captured before command-line refspecs replace them: with explicit
    // refspecs they become git's *opportunistic* second stage, mapping the refs the command line selected onto
    // the tracking refs they would normally land in (`get_ref_map` in `builtin/fetch.c`).
    let has_configured_refspecs = !remote.refspecs(gix::remote::Direction::Fetch).is_empty();
    let configured_refspecs: Vec<gix::refspec::RefSpec> = remote
        .refspecs(gix::remote::Direction::Fetch)
        .iter()
        .map(|s| s.to_ref().to_owned())
        .collect();

    // Tag handling: `-t` → all tags, `-n` → none. Injected as an implicit
    // `refs/tags/*:refs/tags/*` refspec by the ref-map builder.
    if let Some(tags) = opts.tags {
        remote = remote.with_fetch_tags(tags);
    }

    // `get_ref_map()` (`builtin/fetch.c`): with nothing on the command line and
    // nothing configured for this remote — `git fetch <url>`, or a remote whose
    // `fetch` key is unset — git does not fail. It falls back to
    //
    // ```c
    // } else if (!prefetch) {
    //         ref_map = get_remote_ref(remote_refs, "HEAD");
    //         if (!ref_map)
    //                 die(_("couldn't find remote ref HEAD"));
    //         ref_map->fetch_head_status = FETCH_HEAD_MERGE;
    // ```
    //
    // — one entry for the remote's `HEAD` with no peer ref, so nothing but
    // `FETCH_HEAD` moves and the summary reads `* branch  HEAD -> FETCH_HEAD`.
    // That is exactly a bare `HEAD` refspec, so it is injected as one; `HEAD`
    // carries no destination, which also keeps automatic tag following off the
    // way git's untouched `*autotags` does. `--prefetch` is excluded by the
    // `!prefetch` guard and fetches nothing at all.
    //
    // The one configured case git still routes through the branch's upstream is
    // `has_merge && !strcmp(branch->remote_name, remote->name)`: an upstream
    // pointing at *this* remote supplies the refspec instead.
    let branch_upstream_is_this_remote = upstream
        .is_some_and(|(remote, _)| Some(remote.as_str()) == remote_name.as_deref());
    let head_fallback = ["HEAD"];
    let refspecs: &[&str] = if refspecs.is_empty()
        && !has_configured_refspecs
        && !branch_upstream_is_this_remote
        && !opts.prefetch
    {
        &head_fallback
    } else {
        refspecs
    };

    // Refspec selection. Explicit command-line refspecs replace the configured
    // set and additionally make every FETCH_HEAD row a merge candidate, as git's
    // `get_ref_map` does when `refspec_count > 0`.
    let explicit_refspecs = !refspecs.is_empty();
    if explicit_refspecs {
        // A negative refspec whose source is not a full ref name is *valid* to git
        // and *inert*: `omit_name_by_refspec()` compares it to advertised names
        // with `strcmp` (or the single-glob matcher), and every advertised name is
        // either `HEAD` or begins with `refs/`, so `^main` can never exclude
        // anything. The vendored parser refuses the spelling outright, so it is
        // dropped here instead — after `explicit_refspecs` has been decided, which
        // is what keeps `git fetch origin ^main` from falling back to the
        // configured refspecs and fetching everything.
        let specs: Vec<BString> = refspecs
            .iter()
            .filter(|r| !negative_spec_is_inert(r))
            .map(|r| {
                let s = BString::from(*r);
                if opts.force {
                    forced(s)
                } else {
                    s
                }
            })
            .collect();
        remote.replace_refspecs(specs, gix::remote::Direction::Fetch)?;
    } else if opts.force {
        let specs: Vec<BString> = remote
            .refspecs(gix::remote::Direction::Fetch)
            .iter()
            .map(|s| forced(s.to_ref().to_bstring()))
            .collect();
        remote.replace_refspecs(specs, gix::remote::Direction::Fetch)?;
    }

    // git's `*autotags`: automatic tag following is armed by a command-line refspec only if that refspec has a
    // destination. `git fetch <remote> <branch>` therefore fetches no tags at all, while
    // `git fetch <remote> <branch>:<dst>` does. An explicit `--tags`/`--no-tags` decides on its own.
    if explicit_refspecs && opts.tags.is_none() {
        let any_destination = remote
            .refspecs(gix::remote::Direction::Fetch)
            .iter()
            .any(|s| s.to_ref().destination().is_some());
        if !any_destination {
            remote = remote.with_fetch_tags(Tags::None);
        }
    }

    // `--prefetch` rewrites every destination under `refs/prefetch/` and forces
    // it; specs that would land in `refs/tags/` are dropped entirely.
    if opts.prefetch {
        let specs: Vec<BString> = remote
            .refspecs(gix::remote::Direction::Fetch)
            .iter()
            .filter_map(|s| prefetch_spec(s.to_ref().to_bstring().as_bstr()))
            .collect();
        // Tag following stays on: the rewritten refspecs still have destinations,
        // so `get_ref_map()` sets `*autotags` (builtin/fetch.c:556-558) and
        // `find_non_local_tags()` adds the followed tags under `refs/tags/` —
        // `git maintenance`'s prefetch task passes `--no-tags` for that reason.
        remote.replace_refspecs(specs, gix::remote::Direction::Fetch)?;
    }

    // The refspecs `prune_refs()` matches local refs against, captured before the remote is
    // consumed by `connect`: the command line's when it has any, the remote's configured ones
    // otherwise (builtin/fetch.c:2037-2042), with `-P`'s `refs/tags/*:refs/tags/*` appended to
    // whichever of the two it joined (:2464-2469).
    let mut prune_specs: Vec<gix::refspec::RefSpec> = Vec::new();
    if prune == Some(true) {
        prune_specs = remote
            .refspecs(gix::remote::Direction::Fetch)
            .iter()
            .map(|s| s.to_ref().to_owned())
            .collect();
        if prune_tags == Some(true) {
            prune_specs.push(
                gix::refspec::parse("refs/tags/*:refs/tags/*".into(), gix::refspec::parse::Operation::Fetch)?
                    .to_owned(),
            );
        }
    }

    // ```c
    // if (has_merge &&
    //     !strcmp(branch->remote_name, remote->name))
    //         add_merge_config(&ref_map, remote_refs, branch, &tail);
    // ```
    //
    // (`get_ref_map()`, builtin/fetch.c:570-572.) Each `branch.<name>.merge` no configured
    // refspec mapped is fetched anyway, into `FETCH_HEAD` alone and as the merge candidate,
    // through a refspec that is its source and nothing else — `get_fetch_map(remote_refs,
    // &refspec, tail, 1)` with `missing_ok`, so a value naming nothing is no error
    // (:232-246). Whether a configured refspec already mapped it is only known once the
    // advertisement is in, so every value is asked for here, ahead of any tag refspec as
    // git's `tail` puts them, and the rows loop drops the ones an earlier entry claimed.
    // `merge_spec_values[i]` is the index into `branch.<name>.merge` of extra refspec `i`.
    let (merge_spec_values, merge_srcs): (Vec<usize>, Vec<gix::refspec::RefSpec>) = match upstream {
        Some((_, merges)) if !explicit_refspecs && branch_upstream_is_this_remote => merges
            .iter()
            .enumerate()
            .filter_map(|(i, src)| {
                gix::refspec::parse(src.as_str().into(), gix::refspec::parse::Operation::Fetch)
                    .ok()
                    .map(|spec| (i, spec.to_owned()))
            })
            .unzip(),
        _ => (Vec::new(), Vec::new()),
    };
    // `*autotags` is set only by a configured refspec with a destination (`dst && dst[0]`,
    // builtin/fetch.c:556-558): a remote whose refspecs have none, or that has none at all and
    // fetches only the merge values, follows no tags.
    if !explicit_refspecs
        && opts.tags.is_none()
        && !configured_refspecs
            .iter()
            .any(|s| s.to_ref().destination().is_some_and(|dst| !dst.is_empty()))
    {
        remote = remote.with_fetch_tags(Tags::None);
    }
    let mut extra_refspecs = merge_srcs;
    // Two things put the whole tag namespace into the ref map without it being
    // automatic tag following, and both need the refspec supplied here.
    //
    // `-P` needs it so the prune has the remote's full tag set to diff against.
    // The spec is a refspec, not tag *following*: every tag it maps goes through
    // `update_local_ref()` like any other ref, so a tag the remote moved is
    // `! [rejected] … (would clobber existing tag)` under `-P` alone, not silence.
    //
    // ```c
    // if (!is_null_oid(&ref->old_oid) &&
    //     starts_with(ref->name, "refs/tags/")) {
    //         if (force || ref->force) {
    //                 [...] _("[tag update]") [...]
    //         } else {
    //                 [...] _("would clobber existing tag")
    // ```
    //
    // (`update_local_ref()`, builtin/fetch.c:980-1001.) `force` there is the
    // command-line flag, read *before* the refspec's own `+`. `--tags` fetches
    // through `TAG_REFSPEC`, which carries no `+` (:582-588), so with the refspec
    // alone deciding, `git fetch --tags --force` left the tag where it was and
    // reported a rejection at exit 1. The forced spelling is supplied here
    // instead; it fetches the same namespace as `Tags::All::to_refspec()`
    // (gix-protocol/src/fetch/types.rs:308).
    //
    // In both cases the tag mode comes off the remote, so the vendored fetch
    // cannot mistake this spec for the auto-follow one and silence what it maps.
    // Nothing is lost by that: auto-following proposes no tag this spec has not
    // already claimed.
    let supply_tag_refspec =
        (prune_tags == Some(true) && !tag_refspec_on_command_line)
            || (opts.force && matches!(remote.fetch_tags(), Tags::All));
    if supply_tag_refspec {
        let spec = match opts.force {
            true => "+refs/tags/*:refs/tags/*",
            false => "refs/tags/*:refs/tags/*",
        };
        extra_refspecs
            .push(gix::refspec::parse(spec.into(), gix::refspec::parse::Operation::Fetch)?.to_owned());
        remote = remote.with_fetch_tags(Tags::None);
    }

    // git's second matching stage. With command-line refspecs the configured refspecs no longer select refs;
    // they map the refs that were selected onto their tracking refs, so `git fetch origin main` still moves
    // `refs/remotes/origin/main`. `--refmap` replaces them for that purpose only.
    let mut opportunistic_refspecs = if explicit_refspecs {
        opts.refmap.clone().unwrap_or(configured_refspecs)
    } else {
        Vec::new()
    };
    if opts.prefetch {
        // `filter_prefetch_refspec` rewrites `remote->fetch` as well as the command-line refspecs.
        opportunistic_refspecs = opportunistic_refspecs
            .iter()
            .filter_map(|s| prefetch_spec(s.to_ref().to_bstring().as_bstr()))
            .filter_map(|s| {
                gix::refspec::parse(s.as_ref(), gix::refspec::parse::Operation::Fetch)
                    .ok()
                    .map(|s| s.to_owned())
            })
            .collect();
    } else if opts.force {
        opportunistic_refspecs = opportunistic_refspecs
            .iter()
            .filter_map(|s| {
                gix::refspec::parse(
                    forced(s.to_ref().to_bstring()).as_ref(),
                    gix::refspec::parse::Operation::Fetch,
                )
                .ok()
                .map(|s| s.to_owned())
            })
            .collect();
    }

    // `do_set_head` also decides whether the advertisement has to include `HEAD`: git pushes the
    // literal prefix onto the ls-refs list so `set_head()` has something to guess from.
    // `remote.<name>.followRemoteHEAD` is parsed once, as git parses it once into `struct remote`.
    // Unset, `fetch.followRemoteHEAD` stands in, then `BUILTIN_FOLLOW_REMOTE_HEAD_DFLT`
    // (builtin/fetch.c:1950-1955, git 2.56).
    let follow_head = remote_name.as_deref().map(|name| {
        follow_remote_head(repo, name)
            .or_else(|| opts.follow_remote_head.clone())
            .unwrap_or(FollowRemoteHead::Create)
    });
    // Whether the remote's own `HEAD` is what this fetch is asking for.
    //
    // `get_ref_map()` (`builtin/fetch.c`) reaches `HEAD` two ways, and both die
    // when the remote has none:
    //
    // ```c
    // const char *name = refspec->src[0] ? refspec->src : "HEAD";
    // …
    // /* no refspec at all */
    // ref_map = get_remote_ref(remote_refs, "HEAD");
    // if (!ref_map)
    //         die(_("couldn't find remote ref HEAD"));
    // ```
    //
    // So `fetch <url>` with nothing else, `fetch origin HEAD`, `fetch origin +` and
    // `fetch origin :refs/heads/x` all name `HEAD`, and a peer whose `HEAD` dangles
    // does not advertise one. `HEAD` is added to the ls-refs prefixes for these too,
    // or the advertisement could not answer the question either way.
    let head_is_the_source = {
        let specs = remote.refspecs(gix::remote::Direction::Fetch);
        specs.is_empty()
            || specs
                .iter()
                .any(|s| s.to_ref().source().is_none_or(|src| src == "HEAD"))
    };
    let want_head = head_is_the_source
        || (!explicit_refspecs
            && has_configured_refspecs
            && follow_head.as_ref().is_some_and(|mode| *mode != FollowRemoteHead::Never));
    let map_options = gix::remote::ref_map::Options {
        extra_refspecs,
        opportunistic_refspecs,
        extra_ref_prefixes: if want_head { vec![BString::from("HEAD")] } else { Vec::new() },
        ..Default::default()
    };

    // `remote.<name>.vcs` routes the whole connection through `git-remote-<vcs>`
    // rather than the URL's own transport, which this port cannot drive — see
    // [`foreign_vcs`]. Refused here, before the URL is displayed, so nothing
    // claims to be fetching from a repository that was never going to be read
    // with the git protocol.
    if foreign_vcs(repo, remote_name.as_deref()).is_some() {
        let _ = reject_foreign_vcs(repo, remote_name.as_deref());
        return Ok(Verdict::Fatal);
    }

    // `do_fetch()` starts here as far as `FETCH_HEAD` is concerned: everything above is
    // `prepare_transport()`, which git runs in `fetch_one()` before it calls `do_fetch()` —
    // including the transport choice this port refuses to make for a `remote.<name>.vcs`
    // helper.
    fetch_head.truncate_now()?;

    // Every command-line refspec was an inert negative (`git fetch origin ^main`),
    // so the positive list is empty. git reaches the transport, matches nothing and
    // reports nothing; the only observable result is the `FETCH_HEAD` truncation
    // above. Stopping here produces the same result without asking the vendored
    // remote to fetch with no refspecs, which it refuses outright.
    if explicit_refspecs && remote.refspecs(gix::remote::Direction::Fetch).is_empty() {
        return Ok(Verdict::Ok);
    }

    // `transport_check_allowed()`, which `git_connect()` reaches for every scheme it opens
    // itself and `transport_helper_init()` for the rest. It matters most here: a fetch is
    // what a submodule update runs, and git clears `$GIT_PROTOCOL_FROM_USER` around exactly
    // that, so a `.gitmodules` URL naming a local path or an `ext::` command is refused where
    // a typed one is not.
    //
    // It sits *after* the truncation because git's does: `transport_get()` opens nothing, and
    // the check is reached from `transport_get_remote_refs()` (builtin/fetch.c:1962), which
    // `do_fetch()` only calls once it has already truncated `FETCH_HEAD` at line 1914. A
    // refused transport therefore still leaves an empty `FETCH_HEAD` behind.
    if let Some(remote_url) = remote.url(gix::remote::Direction::Fetch) {
        if crate::setup::check_url_allowed(remote_url).is_some() {
            return Ok(Verdict::Fatal);
        }
    }

    let raw_url = remote
        .url(gix::remote::Direction::Fetch)
        .map(ToString::to_string)
        .or_else(|| remote.name().map(|n| n.as_bstr().to_string()))
        .unwrap_or_default();
    let url = display_url(&raw_url).to_string();
    let abbrev = abbrev_len(repo);

    let connect_options = gix::remote::connect::Options {
            open: None,
        upload_pack: local_service_program(
            remote.url(gix::remote::Direction::Fetch),
            upload_pack_program(repo, remote_name.as_deref(), opts.upload_pack.as_deref()),
            "upload-pack",
        ),
        address_family: opts.address_family,
        // `git fetch` never connects for push.
        receive_pack: None,
        // git has moved to the top of the work tree by now; a relative URL is read from there.
        current_dir: crate::setup::setup_cwd(repo),
    };
    let server_options = server_options_for(repo, remote_name.as_deref(), &opts.server_options);

    let restrictions = match negotiation_restrictions(repo, remote_name.as_deref(), opts)? {
        Ok(r) => r,
        Err(verdict) => return Ok(verdict),
    };

    // Whether automatic tag following is in play, read before `connect` consumes
    // the remote. `Tags::All` (`--tags`) puts the *same* `refs/tags/*:refs/tags/*`
    // spec in `extra_refspecs`, so the spec alone cannot tell the two apart and
    // only `Included` is git's `find_non_local_tags()`.
    let follows_tags = matches!(remote.fetch_tags(), Tags::Included);

    // `git_connect()` on a local path that is not a repository: `enter_repo()`
    // fails in the spawned `upload-pack` and the fetch dies with git's block at
    // 128. The vendored transport refuses the same path before spawning, in its
    // own words, which would otherwise surface as a `zvcs: fetch:` error at 1.
    let special = match remote.url(gix::remote::Direction::Fetch) {
        Some(url) => super::special_transport::open(
            Some(repo),
            url,
            remote_name.as_deref(),
            upload_pack_program(repo, remote_name.as_deref(), opts.upload_pack.as_deref())
                .as_ref()
                .map(|program| program.to_string())
                .as_deref(),
        )?,
        None => None,
    };
    let bundle = special.as_ref().and_then(|special| special.bundle.clone());
    let connected = match special {
        Some(special) => Ok(remote.to_connection_with_transport(special.transport)),
        None => remote.connect_with_options(gix::remote::Direction::Fetch, connect_options),
    };
    let mut connection = match connected {
        Ok(connection) => connection,
        Err(err) => {
            if crate::transport_err::file_url_fatal(&err).is_some() {
                return Ok(Verdict::Fatal);
            }
            return Err(err.into());
        }
    };
    // `transport_set_verbosity()` (transport.c:1301-1312) makes `transport->progress`,
    // which `fetch_refs_via_pack()` hands on as `args.no_progress` (transport.c:452).
    let transport_progress = super::fetch_progress::transport_progress(opts.quiet, opts.progress);
    let remote_output = super::fetch_progress::RemoteOutput::new(repo);
    connection.set_transfer_progress(!transport_progress, Some(remote_output.handler()));
    // remote-curl authenticates through `credential_fill()` and its helpers
    // (http.c:638-667); see [`super::credential::transport_authenticate`].
    connection.set_credentials(super::credential::transport_authenticate(
        repo.config_snapshot().plumbing().clone(),
    ));
    // ... and for the refill of a refused `POST`, which happens inside the transport; see
    // [`super::credential::with_post_authentication`]. A configuration error is left to the
    // connection's own read of these options, which reports it.
    {
        use gix::protocol::transport::client::TransportWithoutIO;
        let transport_url = connection.transport_mut().to_url().into_owned();
        let remote_name = connection.remote().name().map(|n| n.as_bstr().to_owned());
        if let Ok(Some(options)) = repo.transport_options(gix::bstr::ByteSlice::as_bstr(transport_url.as_slice()), remote_name.as_ref().map(|n| gix::bstr::ByteSlice::as_bstr(n.as_slice()))) {
            let options = super::credential::with_post_authentication(
                options,
                repo.config_snapshot().plumbing().clone(),
                gix::bstr::ByteSlice::as_bstr(transport_url.as_slice()),
            );
            connection.set_transport_options(super::fetch_progress::with_helper_verbosity(options, opts.verbosity));
        }
    }

    // `--negotiate-only` never lists refs and never asks for a pack: it runs the negotiation on its
    // own and prints the commits the remote acknowledged as common, one per line.
    if opts.negotiate_only {
        // A server that cannot negotiate this way gets `warning()` and `ret = -1`
        // (transport.c:487-495), which `cmd_fetch()` returns as the exit status:
        // 255, with nothing acknowledged to print.
        let common = match connection
            .with_server_options(server_options)
            .negotiate_only(&mut *progress, restrictions)
        {
            Ok(common) => common,
            // The vendored negotiation printed git's `warning()` before closing the
            // connection, which is where it has to appear.
            Err(
                gix::remote::negotiate_only::Error::RequiresV2
                | gix::remote::negotiate_only::Error::WaitForDoneUnsupported,
            ) => return Ok(Verdict::Refused),
            // A `die()` of the response reader in `negotiate_using_fetch()`
            // (fetch-pack.c:2292-2313): nothing is printed, the acknowledged
            // commits included.
            Err(gix::remote::negotiate_only::Error::Protocol(message)) => {
                eprintln!("fatal: {message}");
                return Ok(Verdict::Fatal);
            }
            Err(e) => return Err(e.into()),
        };
        // `acked_commits` is an oidset that starts as `OIDSET_INIT`, printed in
        // its iteration order (builtin/fetch.c:2812-2814).
        let mut out = String::new();
        for id in crate::oidhash::oidset_init_order(&common) {
            out.push_str(&id.to_hex().to_string());
            out.push('\n');
        }
        print!("{out}");
        return Ok(Verdict::Ok);
    }

    let should_interrupt = AtomicBool::new(false);
    let mut prepared = match connection
        .with_server_options(server_options)
        .prepare_fetch(&mut *progress, map_options)
    {
        Ok(p) => p,
        // A 401 to the retry that carried credentials: `discover_refs()` dies.
        Err(gix::remote::fetch::prepare::Error::RefMap(gix::remote::ref_map::Error::Handshake(e)))
            if crate::transport_err::http_auth_fatal(&raw_url, Some(repo), &e).is_some() =>
        {
            return Ok(Verdict::Fatal);
        }
        // Any other refusal of the ref advertisement: `discover_refs()` dies.
        Err(gix::remote::fetch::prepare::Error::RefMap(gix::remote::ref_map::Error::Handshake(e)))
            if crate::transport_err::http_get_fatal(&raw_url, Some(repo), &e).is_some() =>
        {
            return Ok(Verdict::Fatal);
        }
        // git's `die_if_server_options()` also prints the advice line, and both it and the
        // "server doesn't support" case are `fatal:` exits rather than per-remote failures.
        Err(gix::remote::fetch::prepare::Error::RefMap(
            e @ gix::remote::ref_map::Error::ServerOptionsRequireV2,
        )) => {
            eprintln!("hint: see protocol.version in 'git help config' for more details");
            eprintln!("fatal: {e}");
            // The third line is version-dependent, measured against git 2.55.0 and
            // 2.50.1, which agree:
            //
            // ```text
            // $ git -c protocol.version=0 fetch --server-option=x origin
            // hint: see protocol.version in 'git help config' for more details
            // fatal: server options require protocol version 2 or later
            // fatal: the remote end hung up unexpectedly
            //
            // $ git -c protocol.version=1 fetch --server-option=x origin
            // hint: see protocol.version in 'git help config' for more details
            // fatal: server options require protocol version 2 or later
            // ```
            //
            // Under v1 the refusal lands right after the `version 1` packet, at a
            // packet boundary; under v0 there is no such packet and the reader is
            // left mid-advertisement, which is the truncation it reports.
            if protocol_version(repo) == 0 {
                eprintln!("fatal: the remote end hung up unexpectedly");
            }
            return Ok(Verdict::Fatal);
        }
        Err(gix::remote::fetch::prepare::Error::RefMap(
            e @ gix::remote::ref_map::Error::ServerOptionsUnsupported,
        )) => {
            eprintln!("fatal: {e}");
            return Ok(Verdict::Fatal);
        }
        // Two remote refs mapped onto one local ref. The vendored validation calls
        // it a refspec mapping issue and names the specs; git names the refs and
        // dies. Matched on the variant rather than searched for in the error chain
        // because every wrapper between here and it is `#[error(transparent)]`,
        // which forwards `source()` past the inner error instead of to it.
        Err(gix::remote::fetch::prepare::Error::RefMap(
            gix::remote::ref_map::Error::InitRefMap(
                gix::protocol::fetch::refmap::init::Error::MappingValidation(e),
            ),
        )) => {
            match refspec_collision(&e) {
                Some(msg) => eprintln!("fatal: {msg}"),
                None => eprintln!("fatal: {e}"),
            }
            return Ok(Verdict::Fatal);
        }
        // Two opportunistic entries from different remote refs onto one tracking ref.
        Err(gix::remote::fetch::prepare::Error::RefMap(gix::remote::ref_map::Error::InitRefMap(
            e @ gix::protocol::fetch::refmap::init::Error::TracksBoth { .. },
        ))) => {
            eprintln!("fatal: {e}");
            return Ok(Verdict::Fatal);
        }
        Err(e) => {
            // An ssh transport that never connected is git's own `die()`: the
            // child's stderr, then the fixed block, exit 128.
            let err = anyhow::Error::from(e);
            if crate::transport_err::ssh_fatal(&url, &err).is_some() {
                return Ok(Verdict::Fatal);
            }
            // The advertisement itself was cut short.
            if crate::transport_err::hang_up_fatal(&err).is_some() {
                return Ok(Verdict::Fatal);
            }
            // A server that refused the request with an `ERR` line said why; git
            // prints that message and dies.
            if crate::transport_err::remote_error_fatal(&err).is_some() {
                return Ok(Verdict::Fatal);
            }
            return Err(err);
        }
    };
    // Every refusal from here to `fetch_pack()` is a `die()` that never reaches `disconnect_git()`'s
    // closing flush (transport.c:1020-1030), so a v0/v1 `upload-pack` reads the end of its input
    // where it waits for wants and dies 'the remote end hung up unexpectedly' itself.
    prepared.skip_end_of_interaction();

    // `get_ref_map()` (builtin/fetch.c:544-545) runs on the advertisement, so an unreachable remote
    // dies first, and `FETCH_HEAD` was already truncated by `do_fetch()` (:1912-1917).
    if opts.refmap_without_refspecs {
        eprintln!("fatal: --refmap option is only meaningful with command-line refspec(s)");
        return Ok(Verdict::Fatal);
    }

    // `get_fetch_map()` in `remote.c` is called with `missing_ok == 0` for every refspec that came
    // from the command line or from `remote.<name>.fetch`, so a refspec that names one exact ref the
    // remote does not have is a `fatal:` before a single object moves - not a summary at the end.
    // The peer has no usable `HEAD` and the refspec named one, which is
    // `get_remote_ref(remote_refs, "HEAD")` coming back NULL:
    // `die(_("couldn't find remote ref HEAD"))`.
    //
    // `Ref::Unborn` is what protocol v2 reports for a `HEAD` that points at a ref
    // which does not exist. git's advertisement omits such a `HEAD` entirely — the
    // `unborn` extension is opt-in and `fetch` never asks for it — so it counts as
    // no `HEAD` here. Without this the fetch runs on a mapping whose source has no
    // object and writes a ref full of zeroes.
    if head_is_the_source
        && !prepared.ref_map().remote_refs.iter().any(|r| {
            !matches!(r, gix::protocol::handshake::Ref::Unborn { .. }) && r.unpack().0 == "HEAD"
        })
    {
        eprintln!("fatal: couldn't find remote ref HEAD");
        return Ok(Verdict::Fatal);
    }
    if let Some(missing) = missing_remote_ref(prepared.ref_map()) {
        eprintln!("fatal: couldn't find remote ref {missing}");
        return Ok(Verdict::Fatal);
    }
    match ref_remove_duplicates(repo, prepared.ref_map(), follows_tags) {
        Ok(warnings) => {
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
        }
        Err(msg) => {
            eprintln!("fatal: {msg}");
            return Ok(Verdict::Fatal);
        }
    }
    // A tag the repository already has is proposed by neither `find_non_local_tags()` call
    // (builtin/fetch.c:407-410), so it is not in git's ref map at all: not updated, not listed,
    // not re-created after `--prune` deleted it, and no second claim on a destination a refspec
    // fetches into.
    if follows_tags {
        let passes = backfilled_tags(repo, prepared.ref_map());
        let refspecs = prepared.ref_map().refspecs.clone();
        let extra_refspecs = prepared.ref_map().extra_refspecs.clone();
        prepared.retain_mappings(|m| {
            !is_tag_following(&refspecs, &extra_refspecs, m)
                || match &m.remote {
                    gix::protocol::fetch::refmap::Source::Ref(r) => {
                        let name = r.unpack().0;
                        passes.first.contains(name) || passes.deferred.contains(name)
                    }
                    gix::protocol::fetch::refmap::Source::ObjectId(_) => true,
                }
        });
    }

    // ```c
    // ref_map = get_ref_map(transport->remote, remote_refs, rs, tags, &autotags);
    // if (!update_head_ok)
    //         check_not_current_branch(ref_map);
    // ```
    //
    // (builtin/fetch.c:1970-1973, with the check at :1495-1505.) Every mapping
    // whose destination is under `refs/heads/` is looked up in
    // `branch_checked_out()`, and the first one a worktree holds ends the command
    // before a single object is requested. The test is on the *name*: a branch
    // `HEAD` points at but that has no commit yet is checked out all the same, and
    // so is one whose value the fetch would leave unchanged. gitoxide's own guard
    // only fires for a ref that exists and would move, which let `git fetch <url>
    // main:main` in a fresh `git init` write the branch and populate the object
    // store.
    if !opts.update_head_ok {
        for mapping in &prepared.ref_map().mappings {
            let Some(local) = mapping.local.as_ref().map(|l| l.to_string()) else { continue };
            if !local.starts_with("refs/heads/") {
                continue;
            }
            if let Some(path) = super::worktree::branch_checked_out(repo, &local)? {
                eprintln!(
                    "fatal: refusing to fetch into branch '{local}' checked out at '{}'",
                    path.display()
                );
                return Ok(Verdict::Fatal);
            }
        }
    }

    // ```c
    // if (prune) {
    //         [...]
    //         if (rs->nr) {
    //                 retcode = prune_refs(&display_state, rs, transaction, ref_map);
    //         } else {
    //                 retcode = prune_refs(&display_state, &transport->remote->fetch,
    //                                      transaction, ref_map);
    //         }
    //         [...]
    // }
    // ```
    //
    // (`do_fetch()`, builtin/fetch.c:2014-2028.) The stale refs go before a single object is
    // asked for: in one `refs_delete_refs()` transaction of their own, or under `--atomic` as
    // the first entries of the transaction the updates join (`prune_refs()`, :1478-1491).
    let (prune_lines, atomic_prune, dangling_symrefs) =
        prune_refs(repo, prune.unwrap_or(false), &prune_specs, prepared.ref_map(), opts)?;
    // What a committed prune deleted, as `get_ref_map()` had already read it into each
    // `peer_ref->old_oid` (builtin/fetch.c:630-652): the update still starts from those values.
    let pruned: std::collections::HashMap<FullName, gix::ObjectId> = match opts.dry_run || opts.atomic {
        true => Default::default(),
        false => prune_lines
            .iter()
            .filter_map(|l| FullName::try_from(l.full.as_str()).ok().map(|name| (name, l.old)))
            .collect(),
    };
    // The tags among them, which `backfill_tags()` may bring back; see [`pruned_tags_refollowed`].
    let pruned_tags: Vec<FullName> =
        pruned.keys().filter(|name| name.category() == Some(Category::Tag)).cloned().collect();
    // And their values, for the `--porcelain` row of an update the same fetch then refused.
    let pruned_values = pruned.clone();
    // `display_state_init()` sizes the `<from>` column from the ref map before anything is
    // pruned or fetched (builtin/fetch.c:2017-2018), and `prune_refs()` prints its rows there and
    // then, padded to `transport_summary_width(stale_refs)`, with the dangling symrefs after them
    // (:1493-1504) — so they are out whatever becomes of the fetch that follows.
    let refcol = refcol_width(repo, prepared.ref_map(), opts);
    let mut shown_url = false;
    if !opts.quiet {
        for l in &prune_lines {
            if opts.porcelain {
                println!("{} {} {} {}", l.flag, l.old.to_hex(), l.new.to_hex(), l.full);
                continue;
            }
            if !shown_url {
                eprintln!("From {url}");
                shown_url = true;
            }
            let sw = 2 * abbrev + 3;
            eprintln!(" {} {:<sw$} {:<refcol$} -> {}{}", l.flag, l.summary, l.from, l.to, l.reason);
        }
        for line in &dangling_symrefs {
            eprintln!("{line}");
        }
    }

    // Which auto-followed tags git would have left for its *second* pass. This
    // has to be decided here, against the object database as it stands before a
    // single object arrives — see [`backfilled_tags`].
    let tag_passes = match follows_tags {
        true => backfilled_tags(repo, prepared.ref_map()),
        false => TagPasses::default(),
    };
    let update_order = update_order(
        prepared.ref_map(),
        &tag_passes,
        FetchHeadStatus::new(explicit_refspecs, upstream, remote_name.as_deref(), &merge_spec_values),
    );

    // `fetch_pack_config()` (`fetch-pack.c:1995`) reads `fetch.fsck.<msg-id>`,
    // `fetch.fsck.skipList`, `fetch.fsckObjects` and `transfer.fsckObjects` from
    // inside `fetch_pack()` — after the ref map is in hand, so it is diagnosed
    // *after* `couldn't find remote ref` and *before* any object moves.
    // Confirmed against git 2.55.0: `-c fetch.fsck.badTree=bogus` next to a
    // refspec the remote does not have reports only `couldn't find remote ref`,
    // while the same against a ref that exists — even one already up to date —
    // reports `fatal: Unknown fsck message type: 'bogus'`.
    //
    // The value is validated whether or not the check will run, because
    // `fetch_pack_fsck_config()` calls `is_valid_msg_type()` on every
    // `fetch.fsck.` variable it sees (`fetch-pack.c:1974`).
    let fsck_msgs = match super::fsck::MsgConfig::new(repo, super::fsck::MsgSource::Fetch) {
        Ok(config) => config,
        Err(text) => {
            eprintln!("fatal: {text}");
            return Ok(Verdict::Fatal);
        }
    };
    // `fetch_pack_fsck_objects()` (`fetch-pack.c:2158`): `fetch.fsckObjects`
    // first, `transfer.fsckObjects` as the fallback, off when neither is set.
    let fsck_objects = fetch_pack_fsck_objects(repo);

    // ```c
    // static inline void fetch_one_setup_partial(struct remote *remote)
    // {
    //         if (filter_options.no_filter)
    //                 return;
    //         if (!has_promisor_remote() && !filter_options.choice)
    //                 return;
    //         if (filter_options.choice) {
    //                 partial_clone_register(remote->name, &filter_options);
    //                 return;
    //         }
    //         [...]
    // }
    // ```
    //
    // (builtin/fetch.c:1996-2031, which `cmd_fetch()` calls at 2256 before `fetch_one()`.)
    // A `--filter` on the command line does more than shape this one request: it makes the
    // repository a partial clone, so the objects the filter withheld stay reachable through
    // the remote that withheld them. Without the registration `git fetch --filter=blob:none`
    // left a promisor pack behind with no promisor remote named anywhere, and every later
    // read of a withheld blob was a hard miss.
    if !opts.no_filter {
        if let Some(spec) = opts.filter.as_ref().map(|f| f.as_str().to_owned()) {
            // `remote->name`, which for a URL that was never configured is the URL as typed —
            // the same string the `--set-upstream` diagnostic below uses for the same reason.
            if let Some(name) =
                remote_name.clone().or_else(|| name_or_url.map(ToString::to_string))
            {
                partial_clone_register(repo, &name, &spec)?;
            }
        }
    }

    // The filter this fetch actually sends, and with it git's `args->from_promisor`:
    // `transport_set_option(TRANS_OPT_FROM_PROMISOR, "1")` sits in the same `if
    // (filter_options.choice)` that sets the filter (builtin/fetch.c:1529-1535), so the two
    // are one condition. It decides more than the wire — see the `index-pack` choice below.
    let fetch_filter = partial_fetch_filter(repo, remote_name.as_deref(), opts);
    let from_promisor = fetch_filter.is_some();

    // ```c
    // void check_for_new_submodule_commits(struct object_id *oid)
    // {
    //         if (!initialized_fetch_ref_tips) {
    //                 refs_for_each_ref(get_main_ref_store(the_repository),
    //                                   append_oid_to_array, &ref_tips_before_fetch);
    //                 initialized_fetch_ref_tips = 1;
    //         }
    //         oid_array_append(&ref_tips_after_fetch, oid);
    // }
    // ```
    //
    // (submodule.c.) The "before" half is *every* ref in the repository, not just
    // the ones this fetch touches, and it is snapshotted while the ref
    // transaction is still uncommitted — so it is the pre-fetch state. gitoxide
    // applies its ref edits inside `receive()`, so the snapshot has to be taken
    // here, above it, rather than lazily on the first update the way git can.
    // Same values either way: a fetch that updates nothing leaves the "after"
    // half empty and the walk finds nothing regardless of what is in "before".
    if opts.recurse != Recurse::No {
        tips.snapshot_before(repo);
    }

    let plan = super::fetch_progress::Plan {
        progress: transport_progress,
        quiet: opts.quiet,
        keep_pack: opts.keep,
        unpack_limit: super::fetch_progress::unpack_limit(repo),
        index_pack_required: fsck_objects || from_promisor,
    };
    let outcome = prepared
        .with_dry_run(opts.dry_run)
        .with_shallow(opts.shallow.clone().unwrap_or_default())
        .with_shallow_update(if opts.update_shallow {
            gix::remote::fetch::ShallowUpdate::Update
        } else {
            gix::remote::fetch::ShallowUpdate::Reject
        })
        .with_negotiation_restrictions(restrictions)
        .with_refetch(opts.refetch)
        .with_keep_pack(opts.keep)
        .with_filter(fetch_filter.clone())
        .with_atomic(opts.atomic)
        .with_atomic_prune(atomic_prune)
        .with_pruned(pruned)
        .with_update_order(update_order)
        .with_show_forced_updates(opts.show_forced_updates)
        .with_reflog_message(RefLogMessage::Prefixed {
            action: opts.reflog_action.clone().into(),
        })
        .receive(super::fetch_progress::Meters::new(plan), &should_interrupt);
    remote_output.finish();
    let outcome = match outcome {
        Ok(outcome) => outcome,
        // `fetch_refs_from_bundle()` returned -1 and said why (transport.c:210-217).
        Err(_) if bundle.as_ref().is_some_and(|bundle| bundle.refused()) => return Ok(Verdict::Rejected),
        // The post-fetch connectivity check (`connected.c`) said the pack was short of what the
        // offered refs need. git's `store_updated_refs()` reports it against the remote's URL and
        // gives up on this remote without storing a single ref, which is a plain `error()` and so
        // exit code 1 rather than a `fatal:`.
        Err(gix::remote::fetch::Error::NotConnected) => {
            eprintln!("error: {url} did not send all necessary objects");
            return Ok(Verdict::Rejected);
        }
        // The pack's sideband stream ended before `get_pack()` had all of it, which it dies of.
        Err(gix::remote::fetch::Error::PackStream(stream)) => {
            let smart_http = raw_url.starts_with("http://") || raw_url.starts_with("https://");
            super::fetch_progress::pack_stream_died(repo, plan, smart_http, &stream);
            return Ok(Verdict::Fatal);
        }
        // gitoxide's "no explicit refspec produced a mapping" guard, which git
        // does not have. git asks the question once per refspec, against the
        // *advertisement*, inside `get_fetch_map()` — that is
        // [`missing_remote_ref`], which has already run and found every exact
        // source among the refs the remote offered. What remains after it is a
        // mapping set emptied by something later: `omit_name_by_refspec()`
        // subtracting a `^<ref>` from the very ref a positive spec matched, which
        // git leaves as an ordinary fetch of nothing at exit 0:
        //
        // ```text
        // $ git fetch origin ^refs/heads/div refs/heads/div:refs/heads/copy
        // $ echo $?
        // 0
        // ```
        Err(gix::remote::fetch::Error::NoMapping { .. }) => return Ok(Verdict::Ok),
        // `write_fetch_command_and_capabilities()` (`fetch-pack.c:1398-1407`)
        // compares the two algorithms while it is still composing the request:
        //
        // ```c
        // if (server_feature_v2("object-format", &hash_name)) {
        //         int hash_algo = hash_algo_by_name(hash_name);
        //         if (hash_algo_by_ptr(the_hash_algo) != hash_algo)
        //                 die(_("mismatched algorithms: client %s; server %s"),
        //                     the_hash_algo->name, hash_name);
        //         packet_buf_write(req_buf, "object-format=%s", the_hash_algo->name);
        // } else if (hash_algo_by_ptr(the_hash_algo) != GIT_HASH_SHA1_LEGACY) {
        //         die(_("the server does not support algorithm '%s'"),
        //             the_hash_algo->name);
        // }
        // ```
        //
        // It is a `die()`, so a SHA-256 repository fetching from a SHA-1 peer
        // ends at 128 in git's words, not at 1 in gitoxide's. `pull` still ends
        // at 1: it renders this `Fatal` itself and flattens the status, which is
        // what `cmd_pull()` does with a `run_fetch()` that failed.
        //
        // Only the first of git's two sentences is reachable here. gitoxide's
        // `extract_object_hash()` (`gix-protocol/src/fetch/refmap/init.rs:177`)
        // has already substituted `sha1` for a peer that advertised no
        // `object-format` at all, so the two cases arrive as one error and the
        // v0 wording (`the server does not support algorithm '<x>'`) has no
        // input that could select it.
        Err(gix::remote::fetch::Error::IncompatibleObjectHash { local, remote }) => {
            return Err(crate::fatal::die(format!(
                "mismatched algorithms: client {local}; server {remote}"
            )));
        }
        // `send_request()`'s `die_errno(_("unable to write to remote"))` (fetch-pack.c:254-264):
        // `fetch_one()` runs `do_fetch()` with `SIGPIPE` ignored (builtin/fetch.c:2494-2498), so a
        // server gone before it read the wants is the `write()`'s `EPIPE`, not a death by the signal.
        Err(gix::remote::fetch::Error::Fetch(gix::protocol::fetch::Error::WriteRequest(io))) => {
            eprintln!("fatal: unable to write to remote: {}", crate::external::strerror(&io));
            return Ok(Verdict::Fatal);
        }
        Err(e) => {
            // `ERR <message>` mid-response: the server's own refusal (an
            // unreachable want, a hidden ref), which git reports verbatim.
            let err = anyhow::Error::from(e);
            if crate::transport_err::remote_error_fatal(&err).is_some() {
                return Ok(Verdict::Fatal);
            }
            // A response cut off where a section belongs, which is how a refused `POST` ends.
            if crate::transport_err::expected_section_fatal(&err).is_some() {
                return Ok(Verdict::Fatal);
            }
            // ```c
            // /* And complain if we didn't get enough bytes to satisfy the read. */
            // if (bytes_read != size) {
            //         …
            //         die(_("the remote end hung up unexpectedly"));
            // }
            // ```
            //
            // (`get_packet_data()`, pkt-line.c:364-372.) A server that died
            // mid-conversation — `upload-pack` refusing a shallow request, say,
            // after it has already written its own `fatal:` — leaves the client
            // reading a packet that never arrives. git has one sentence for
            // that, and it is a `die()`, so the exit is 128. The vendored
            // transport surfaces the same condition as an `UnexpectedEof`
            // somewhere in the error chain, wrapped in whichever layer noticed
            // ("Could not decode server reply: Failed to read from line reader:
            // failed to fill whole buffer"); none of that wording is git's, and
            // printing it would put a Rust `io::Error` on the terminal in place
            // of a diagnostic.
            if err.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::UnexpectedEof)
            }) {
                eprintln!("fatal: the remote end hung up unexpectedly");
                return Ok(Verdict::Fatal);
            }
            return Err(err);
        }
    };

    // ```c
    // if (server_supports("filter")) {
    //         server_supports_filtering = 1;
    //         print_verbose(args, _("Server supports %s"), "filter");
    // } else if (args->filter_options.choice) {
    //         warning("filtering not recognized by server, ignoring");
    // }
    // ```
    //
    // (fetch-pack.c:1173-1178, and the v2 spelling at 305-313.) It belongs to the
    // request, so a fetch that had nothing to ask for says nothing — the same test
    // `clone` makes.
    // `auto` has become the filter it stands for by then, or none (fetch-pack.c:1704-1721).
    if fetch_filter.as_ref().is_some_and(|filter| !filter.is_auto())
        && matches!(outcome.status, Status::Change { .. })
        && !gix::protocol::fetch::filter::is_supported(
            outcome.handshake.server_protocol_version,
            &outcome.handshake.capabilities,
        )
    {
        eprintln!("warning: filtering not recognized by server, ignoring");
    }

    // ```c
    // if (rm && check_connected(iterate_ref_map, &rm, &opt)) {
    //         rc = error(_("%s did not send all necessary objects"), display_state->url);
    //         goto abort;
    // }
    // ```
    //
    // (`store_updated_refs()`, builtin/fetch.c.) `check_connected()` runs
    // `git rev-list --objects --stdin --not --all --quiet`, and the `--all` half
    // is the part gitoxide's own connectivity check has no equivalent of: it
    // asks the *local* ref store to name everything already here, so a local ref
    // this repository cannot resolve kills the child before it has read a single
    // want. Measured against stock 2.55.0 on a repository holding
    // `refs/heads/dangling` at an id no object file backs: every `git fetch`
    // against it — with or without `--prune`, `--dry-run`, or an explicit
    // refspec — is `fatal: bad object refs/heads/dangling` followed by
    // `error: . did not send all necessary objects`, exit 1, with no ref stored
    // and no `FETCH_HEAD` written.
    //
    // What is modelled is the ref tips, not the full walk: `rev-list` also dies
    // on a *reachable* object that is missing, and finding those out means
    // walking every commit from every ref on every fetch. The tips are what
    // `rev-list` refuses to start on, they are the case a repository reaches by
    // having a ref written behind git's back, and checking them costs one object
    // lookup per ref. A dangling *symref* is not one of these: `for_each_ref()`
    // never yields it, so `refs/heads/broken-symref` is invisible to `--all` and
    // must stay invisible here. Returning before the summary loop is what keeps
    // the refs and `FETCH_HEAD` unwritten, which is `goto abort`'s effect.
    if let Some(broken) = unresolvable_local_ref(repo) {
        eprintln!("fatal: bad object {broken}");
        eprintln!("error: {url} did not send all necessary objects");
        // `goto abort` skips every ref update because git had not made one yet:
        // the check sits above the transaction. gitoxide applied its edits inside
        // `receive()`, so the refs are put back instead — the same reconstruction
        // [`undo_ref_write`] performs for the non-commit rule, and for the same
        // reason. The *objects* stay, which is also what git leaves behind: the
        // pack was received before the check ran.
        for edit in undone_edits(&outcome) {
            undo_ref_write(repo, edit.0.as_ref(), edit.1)?;
        }
        return Ok(Verdict::Rejected);
    }

    // Refs the remote could only offer by making us adopt one of its shallow roots. git leaves
    // them out of both the summary and FETCH_HEAD and warns about each, naming the local
    // tracking ref when there is one and the remote ref otherwise.
    //
    // `find_non_local_tags()` is asked again once the refs are stored (builtin/fetch.c:2075-2089): a
    // followed tag that was rejected still has no local ref, so `backfill_tags()` fetches it once more
    // and `store_updated_refs()` rejects it once more.
    let rejected_shallow = &outcome.rejected_shallow;
    let in_pass = |m: &&gix::protocol::fetch::refmap::Mapping, names: &std::collections::HashSet<BString>| {
        is_tag_following(&outcome.ref_map.refspecs, &outcome.ref_map.extra_refspecs, m)
            && m.remote.as_name().is_some_and(|name| names.contains(name))
    };
    let second_pass = rejected_shallow
        .iter()
        .filter(|m| in_pass(m, &tag_passes.first) || in_pass(m, &tag_passes.deferred));
    let first_pass = rejected_shallow.iter().filter(|m| !in_pass(m, &tag_passes.deferred));
    for mapping in first_pass.chain(second_pass) {
        let name = mapping
            .local
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| mapping.remote.as_name().map(ToString::to_string))
            .unwrap_or_default();
        eprintln!("warning: rejected {name} because shallow roots are not allowed to be updated");
    }

    // `fetch.fsckObjects` / `transfer.fsckObjects`: every object the pack
    // delivered is linted before a single ref moves, and the first error kills
    // the fetch. This runs before [`explode_small_pack`] because with the check
    // on `fetch_pack()` always picks `index-pack` — `do_keep || from_promisor ||
    // index_pack_args || fsck_objects` at `fetch-pack.c:1007` — so the loose
    // shortcut is not taken at all, and `index-pack` is also the name in the
    // `%s failed` that follows the child's own diagnostic.
    if let Status::Change { write_pack_bundle, .. } = &outcome.status {
        if fsck_objects {
            // `--strict` unless the fetch is a promisor's, which gets
            // `--fsck-objects` and no `check_objects()` (fetch-pack.c:1053-1063).
            let check_objects = || {
                if from_promisor {
                    return Ok(());
                }
                super::fetch_progress::check_objects(
                    repo,
                    write_pack_bundle,
                    &super::fetch_progress::shallow_grafts(repo),
                    !opts.quiet && transport_progress,
                )
                .map_err(|e| e.to_string())
            };
            if let Err(message) = fsck_fetched(repo, write_pack_bundle, &fsck_msgs, check_objects) {
                eprintln!("fatal: {message}");
                eprintln!("fatal: index-pack failed");
                return Ok(Verdict::Fatal);
            }
        }
    }

    // `fetch_pack()` chooses `unpack-objects` over `index-pack` for a small pack, so a
    // fetch of a handful of objects leaves them loose rather than packed.
    // ```c
    // if (do_keep || args->from_promisor || index_pack_args || fsck_objects) {
    //         [...]
    //         cmd_name = "index-pack";
    // }
    // else {
    //         cmd_name = "unpack-objects";
    // ```
    //
    // (`get_pack()`, fetch-pack.c:963-994.) A *promisor* fetch is on the `index-pack` side of
    // that test whatever the pack's size, which is what the `write_promisor_file()` above
    // depends on: exploding the pack deleted the very file its `.promisor` marker names, so a
    // `git fetch --refetch` on a partial clone left an orphaned marker, the history loose, and
    // `fsck` reporting broken links into the blobs the filter had skipped.
    //
    // `args->keep_pack` is the first condition of the same test: `--keep` never unpacks.
    // A bundle goes through `unbundle()`, which only knows `index-pack` (bundle.c:632).
    if let Status::Change { write_pack_bundle, .. } = &outcome.status {
        if !fsck_objects && !from_promisor && !opts.keep && bundle.is_none() {
            explode_small_pack(repo, write_pack_bundle)?;
        }
        if from_promisor {
            repack_local_links(repo, write_pack_bundle)?;
        }
        finish_kept_pack(repo, write_pack_bundle);
        // `transport_unlock_pack()` (transport.c:1704-1716), whether or not a ref was updated.
        if let Some(keep) = write_pack_bundle.keep_path.as_ref().filter(|_| !opts.keep) {
            let _ = std::fs::remove_file(keep);
        }
    }

    // Both status variants carry the ref-update outcome; the ref_map ties each
    // update back to its remote/local mapping.
    let ref_map = &outcome.ref_map;
    let update_refs = match &outcome.status {
        Status::NoPackReceived { update_refs, .. } => update_refs,
        Status::Change { update_refs, .. } => update_refs,
    };
    // `commit_ref_transaction()` takes a lock on every ref it updates (builtin/fetch.c:2102-2103),
    // and `update_local_ref()` queues none for a ref already up to date (builtin/fetch.c:972-979).
    if !opts.dry_run
        && update_refs
            .updates
            .iter()
            .any(|u| u.edit_index.is_some() && !matches!(u.mode, Mode::NoChangeNeeded))
    {
        note_ref_lock();
    }

    let null = gix::ObjectId::null(repo.object_hash());

    // --- build the git-style per-ref summary ------------------------------
    let mut update_lines: Vec<Line> = Vec::new();
    let mut fetch_head_rows: Vec<(String, bool)> = Vec::new();
    // The `branch.<name>.merge` rows an earlier entry already named: git never adds them to the
    // ref map (builtin/fetch.c:229-230), so `--set-upstream` must not see them either.
    let mut not_in_ref_map: std::collections::HashSet<*const gix::protocol::fetch::refmap::Mapping> =
        std::collections::HashSet::new();
    let mut rejected = false;
    // The refs the `REF_TRANSACTION_ALLOW_FAILURE` transaction refused (builtin/fetch.c:1832-1872).
    let store_refused: std::collections::HashSet<&gix::bstr::BStr> =
        update_refs.rejections.iter().map(|r| r.refname.as_ref()).collect();
    let mut head_status =
        FetchHeadStatus::new(explicit_refspecs, upstream, remote_name.as_deref(), &merge_spec_values);
    // Set when a refspec would overwrite a ref some worktree has checked out and
    // `--update-head-ok` was not given: git turns that into a fatal for the whole
    // command rather than a per-ref rejection.
    let mut checked_out: Option<(String, std::path::PathBuf)> = None;

    // Tags that automatic tag following only recovered on git's second pass are
    // appended to the very end of the list, behind the opportunistic entries —
    // `backfill_tags()` runs after `fetch_and_consume_refs()` has already
    // reported everything else (builtin/fetch.c:2027-2053). A stable partition
    // reproduces that without disturbing any other order.
    let rows: Vec<_> = update_refs
        .iter_mapping_updates(&ref_map.mappings, &ref_map.refspecs, &ref_map.extra_refspecs)
        .collect();
    let named = |m: &gix::protocol::fetch::refmap::Mapping,
                 set: &std::collections::HashSet<gix::bstr::BString>| {
        m.remote.as_name().is_some_and(|n| set.contains(gix::bstr::BStr::new(n)))
    };
    let (first_pass, mut second_pass): (Vec<_>, Vec<_>) =
        rows.into_iter().partition(|(_, m, _, _)| !named(m, &tag_passes.deferred));
    // The tags a non-atomic prune deleted that the second `find_non_local_tags()` call finds
    // missing and proposes again (builtin/fetch.c:2070-2090); they are written once the first
    // pass is known not to have failed, below.
    let refollowed = match follows_tags {
        true => pruned_tags_refollowed(repo, ref_map, update_refs, &pruned_tags),
        false => Vec::new(),
    };
    let refollowed_update: gix::remote::fetch::refs::Update = Mode::New.into();
    second_pass.extend(refollowed.iter().map(|mapping| {
        (
            &refollowed_update,
            mapping,
            mapping.spec_index.get(&ref_map.refspecs, &ref_map.extra_refspecs),
            None,
        )
    }));
    // ```c
    // if (dry_run)
    //         return 0;
    // ```
    //
    // (`s_update_ref()`, builtin/fetch.c:651-652.) Under `--dry-run` nothing is
    // queued in the transaction, so the `add_already_queued_tags()` filter the
    // second `find_non_local_tags()` call relies on (:350-353) has nothing to
    // filter and re-proposes every tag the first pass already listed. git really
    // does print those rows twice.
    //
    // What it re-proposes is a tag-following entry, `refs/tags/<t>` onto itself
    // (:405-409). A command-line refspec's row for the same remote tag under
    // another name — `refs/tags/*:refs/tags/dryt/*` — is not repeated; one that
    // maps the tag onto itself is the row `ref_remove_duplicates()` kept in the
    // tag-following entry's place, so it is.
    if opts.dry_run {
        let again: Vec<_> = first_pass
            .iter()
            .filter(|(_, m, _, _)| {
                named(m, &tag_passes.first) && m.local.as_ref().map(|l| l.as_bstr()) == m.remote.as_name()
            })
            .copied()
            .collect();
        second_pass.extend(again);
    }
    // Both calls build their list with `string_list_insert()` (:395), which keeps
    // it sorted by refname, so the backfilled rows are ordered among themselves
    // regardless of the order the remote advertised them in.
    second_pass.sort_by_key(|(_, m, _, _)| m.remote.as_name().map(ToOwned::to_owned));
    // `if (tags_ref_map) backfill_tags(...)` (builtin/fetch.c:2079-2090): the second
    // `find_non_local_tags()` keeps only tags whose objects are now local, so a
    // deferred tag the pack did not bring leaves no second pass behind it.
    let backfill_rows = second_pass
        .iter()
        .filter(|(update, _, _, _)| update.mode != Mode::ImplicitTagNotSentByRemote)
        .count();

    for (update, mapping, spec, edit, backfill) in first_pass
        .into_iter()
        .map(|r| (r.0, r.1, r.2, r.3, false))
        .chain(second_pass.into_iter().map(|r| (r.0, r.1, r.2, r.3, true)))
    {
        let exact_oid_source = exact_oid_source(ref_map, mapping);
        let remote_full = remote_full_name(ref_map, mapping);
        let remote_id = mapping.remote.as_id().map(ToOwned::to_owned);
        let opportunistic = ref_map.is_opportunistic(mapping);
        let Some(status) = head_status.next(ref_map, mapping, backfill) else {
            not_in_ref_map.insert(std::ptr::from_ref(mapping));
            continue;
        };
        let for_merge = status == 0;

        let from = mapping
            .remote
            .as_name()
            .and_then(|n| FullName::try_from(n).ok())
            .map(|f| f.shorten().to_string())
            .or_else(|| exact_oid_source.clone())
            .or_else(|| mapping.remote.as_id().map(|id| id.to_hex_with_len(abbrev).to_string()))
            .unwrap_or_default();

        // A destination `check_refname_format()` refuses never becomes a summary
        // row: git names it and moves on, so this has to happen before the name is
        // parsed as a [`FullName`] — parsing is what it fails.
        if update.mode == Mode::RejectedFunnyRefName {
            if let Some(name) = mapping.local.as_ref() {
                eprintln!("error: * Ignoring funny ref '{name}' locally");
            }
            continue;
        }

        // A mapping with no local destination lands in FETCH_HEAD only, which git
        // reports as a `* <kind> <from> -> FETCH_HEAD` row.
        let local_full = match mapping.local.as_ref() {
            Some(name) => match FullName::try_from(BStr::new(name)) {
                Ok(f) => f,
                Err(_) => continue,
            },
            None => {
                // `--no-write-fetch-head` drops the row as well as the file;
                // `--dry-run` keeps the row and skips only the file.
                if !opts.write_fetch_head {
                    continue;
                }
                if let Some(id) = remote_id {
                    // `append_fetch_head()` writes nothing for `FETCH_HEAD_IGNORE`
                    // (builtin/fetch.c:1176-1178), the status of an opportunistic
                    // entry, which is still reported below.
                    if !opportunistic {
                        fetch_head_rows.push((
                            fetch_head_note(id, for_merge, &remote_full, &url),
                            for_merge,
                        ));
                    }
                    let kind = match remote_full.as_str() {
                        r if r.starts_with("refs/heads/") => "branch",
                        r if r.starts_with("refs/tags/") => "tag",
                        r if r.starts_with("refs/remotes/") => "remote-tracking branch",
                        _ => "",
                    };
                    update_lines.push(Line {
                        flag: '*',
                        // ```c
                        // ref_update_display_info_append(display_array, '*', '*',
                        //                                *kind ? kind : "branch", ...
                        // ```
                        //
                        // (builtin/fetch.c:1342-1345.) A remote `HEAD` has no kind of its
                        // own — `store_updated_refs()` blanks both `kind` and `what` for it
                        // — and the summary column falls back to `branch`.
                        summary: match kind {
                            "" => "branch".to_string(),
                            k => k.to_string(),
                        },
                        from,
                        to: "FETCH_HEAD".to_string(),
                        reason: "",
                        backfill,
                        old: null,
                        new: id,
                        full: "FETCH_HEAD".to_string(),
                        status,
                    });
                }
                continue;
            }
        };
        let to = local_full.shorten().to_string();
        let is_tag = matches!(local_full.category(), Some(Category::Tag));

        // A tag the repository already has is invisible under automatic tag
        // following: git's `find_non_local_tags` only proposes tags that are
        // missing locally, so such a tag never enters the ref map and appears in
        // neither the summary (not even under `-v`) nor FETCH_HEAD. gitoxide's
        // implicit tag refspec maps it regardless, so it is dropped here. An
        // explicit `--tags` fetches the whole namespace and does list them.
        //
        // So does a refspec written on the command line: `find_non_local_tags()`
        // is the *automatic* half of tag following and has no say over what was
        // asked for by name. `git fetch . tag v0.2.0` on a tag this repository
        // already has still writes its `FETCH_HEAD` row — which is the row
        // A configured refspec that names tags is no more automatic than one on the
        // command line: only the implicit tag-following mappings are filtered.
        // `git pull . tag v0.2.0` then merges, and without it the pull ends on
        // `couldn't find remote ref FETCH_HEAD`.
        //
        // Nor is `--prune-tags`' tag refspec, which `fetch_one()` appends to `remote->fetch` or to
        // the command line's (builtin/fetch.c:2464-2469) and so maps every remote tag as any
        // refspec would: an implicit mapping here, but no tag following is left to filter for.
        if is_tag
            && mapping.spec_index.implicit_index().is_some()
            && follows_tags
            && !matches!(opts.tags, Some(Tags::All))
            && update.mode == Mode::NoChangeNeeded
        {
            continue;
        }

        // An auto-followed tag whose object the remote never sent. Both of git's
        // `find_non_local_tags()` passes clear such a tag — the first because
        // nothing in `fetch_oids` covers it, the second because the pack did not
        // bring it either — so it never enters the ref map and contributes
        // neither a summary row *nor* a `FETCH_HEAD` line. The row is dropped
        // here, ahead of the `FETCH_HEAD` push below, rather than at the summary
        // match further down.
        if update.mode == Mode::ImplicitTagNotSentByRemote {
            continue;
        }

        // ```c
        // if (fetch_and_consume_refs(display_state, transport, transaction, ref_map, ...)) {
        //         retcode = 1;
        //         goto cleanup;
        // }
        // ```
        //
        // (`do_fetch()`, builtin/fetch.c.) A refused update fails the first pass, and
        // `backfill_tags()` is never reached: its tags are neither written, listed nor
        // recorded in `FETCH_HEAD`. The vendored update has already applied them
        // together with everything else, so the write is taken back here.
        if backfill && rejected {
            if let (false, Some(RefEdit { change: Change::Update { expected, .. }, name, .. })) =
                (opts.dry_run, edit)
            {
                let old = match expected {
                    PreviousValue::MustExistAndMatch(Target::Object(id)) => Some(*id),
                    _ => None,
                };
                undo_ref_write(repo, name.as_ref(), old)?;
            }
            continue;
        }

        // Every mapping with a local destination contributes a FETCH_HEAD row,
        // whether or not the tracking ref actually moved.
        if let (Some(id), false) = (remote_id, opportunistic) {
            fetch_head_rows.push((
                fetch_head_note(id, for_merge, &remote_full, &url),
                for_merge,
            ));
        }

        // Old/new ids for range summaries, extracted from the applied edit.
        let (old_id, new_id) = match edit.map(|e| &e.change) {
            Some(Change::Update { expected, new, .. }) => {
                let old = match expected {
                    PreviousValue::MustExistAndMatch(Target::Object(id)) => Some(*id),
                    // A tag update carries no old value to check (`s_update_ref(..., 0)`,
                    // builtin/fetch.c:1002-1006), and the store hands a written one back with
                    // the value it replaced, so an edit still without one was either not
                    // written, and the ref holds what it held, or written over a tag `--prune`
                    // deleted first. Its row carries the `ref->old_oid` `get_ref_map()` read
                    // before the prune either way (:630-652).
                    PreviousValue::Any => pruned_values.get(&local_full).copied().or_else(|| {
                        repo.try_find_reference(local_full.as_ref())
                            .ok()
                            .flatten()
                            .and_then(|r| r.target().try_id().map(ToOwned::to_owned))
                    }),
                    _ => None,
                };
                let new = match new {
                    Target::Object(id) => Some(*id),
                    _ => None,
                };
                (old, new)
            }
            _ => (None, None),
        };
        let range = |sep: &str| match (old_id, new_id) {
            (Some(o), Some(n)) => {
                format!("{}{sep}{}", o.to_hex_with_len(abbrev), n.to_hex_with_len(abbrev))
            }
            _ => String::new(),
        };

        let (flag, summary, reason): (char, String, &'static str) = match &update.mode {
            // Already skipped above, before the `FETCH_HEAD` row.
            Mode::ImplicitTagNotSentByRemote => continue,
            Mode::New => {
                // `store_updated_refs()` (`builtin/fetch.c`) reads the *remote*
                // name, not the local one it is being written to:
                //
                // ```c
                // if (starts_with(rm->name, "refs/tags/"))
                //         what = _("[new tag]");
                // else if (starts_with(rm->name, "refs/heads/"))
                //         what = _("[new branch]");
                // else
                //         what = _("[new ref]");
                // ```
                //
                // So `fetch . tags/ambi:refs/heads/pick` is a new *tag* even though
                // it lands under `refs/heads/`, and `fetch . refs/top:refs/heads/pick`
                // is a new *ref* because `refs/top` is in neither namespace.
                let s = if remote_full.starts_with("refs/tags/") {
                    "[new tag]"
                } else if remote_full.starts_with("refs/heads/") {
                    "[new branch]"
                } else {
                    "[new ref]"
                };
                ('*', s.to_string(), "")
            }
            // ```c
            // if (!is_null_oid(&ref->old_oid) &&
            //     starts_with(ref->name, "refs/tags/")) {
            //         if (force || ref->force) {
            //                 r = s_update_ref("updating tag", ref, transaction, 0);
            //                 info = ref_update_display_info_append(display_array, 't', '!',
            //                                                       _("[tag update]"), ...
            // ```
            //
            // (`update_local_ref()`, builtin/fetch.c:980-997.) A tag that already
            // exists locally is reported as `t [tag update]` whatever the new
            // value's relation to the old one is — the branch sits above the
            // fast-forward test, so neither a range nor `(forced update)` is ever
            // printed for one. The name tested is the *local* ref's.
            Mode::FastForward | Mode::Forced
                if is_tag && old_id.is_some_and(|old| !old.is_null()) =>
            {
                ('t', "[tag update]".to_string(), "")
            }
            Mode::FastForward => (' ', range(".."), ""),
            // `--no-show-forced-updates` / `fetch.showForcedUpdates=false` skips
            // the forced-update check outright, so git reports the ref as an
            // ordinary fast-forward: a blank flag, a `..` range and no note.
            Mode::Forced if !opts.show_forced_updates => (' ', range(".."), ""),
            Mode::Forced => ('+', range("..."), "  (forced update)"),
            Mode::NoChangeNeeded => {
                if !opts.verbose {
                    continue;
                }
                ('=', "[up to date]".to_string(), "")
            }
            // ```c
            // if (check_refname_format(rm->peer_ref->name, 0)) {
            //         error(_("* Ignoring funny ref '%s' locally"), rm->peer_ref->name);
            //         continue;
            // }
            // ```
            //
            // (`store_updated_refs()`, builtin/fetch.c.) An `error()` and a
            // `continue`: no summary row, no `From <url>` header on its account,
            // and — because nothing sets the return code — exit 0. The `* ` is
            // part of git's format string, not a summary flag. Reported before
            // the destination is parsed as a ref name, since it is not one.
            Mode::RejectedFunnyRefName => continue,
            Mode::RejectedNonFastForward => {
                rejected = true;
                ('!', "[rejected]".to_string(), "  (non-fast-forward)")
            }
            Mode::RejectedTagUpdate => {
                rejected = true;
                ('!', "[rejected]".to_string(), "  (would clobber existing tag)")
            }
            Mode::RejectedCurrentlyCheckedOut { worktree_dirs } => {
                // `-u`/`--update-head-ok` lifts the guard gitoxide applies to the
                // ref a worktree has checked out. The pack is already local at
                // this point, so the update is applied here with the same
                // fast-forward rule the refspec carries, and reported like any
                // other update rather than as a rejection.
                match (opts.update_head_ok, remote_id) {
                    (true, Some(id)) => {
                        match update_checked_out_ref(
                            repo,
                            &local_full,
                            id,
                            opts,
                            spec.is_some_and(|s| s.allow_non_fast_forward()),
                        )? {
                            // The `[rejected] (non-fast-forward)` branch of
                            // `update_local_ref()` returns 1 (builtin/fetch.c:1119-1127),
                            // so the fetch fails and the summary loses its width (:2093-2100)
                            // as for any other rejection.
                            Some(('!', s, r)) => {
                                rejected = true;
                                ('!', s, r)
                            }
                            Some((f, s, r)) => (f, s, r),
                            None => continue,
                        }
                    }
                    // Without it git refuses the whole command up front, naming
                    // the ref and the worktree that holds it, and exits 128
                    // without a summary or a FETCH_HEAD.
                    _ => {
                        checked_out = Some((
                            local_full.as_bstr().to_string(),
                            worktree_dirs.first().cloned().unwrap_or_default(),
                        ));
                        break;
                    }
                }
            }
            Mode::RejectedToReplaceWithUnborn => {
                rejected = true;
                ('!', "[rejected]".to_string(), "  (would replace with unborn)")
            }
            Mode::RejectedSourceObjectNotFound { .. } => {
                rejected = true;
                ('!', "[rejected]".to_string(), "  (source object not found)")
            }
        };
        // ```c
        // if (config->recurse_submodules != RECURSE_SUBMODULES_OFF &&
        //     (!rm->peer_ref || !oideq(&ref->old_oid, &ref->new_oid))) {
        //         check_for_new_submodule_commits(&rm->old_oid);
        // }
        // ```
        //
        // (`store_updated_refs()`, builtin/fetch.c.) `rm` is the *remote* ref, so
        // `rm->old_oid` is the id the remote advertised — the new value locally,
        // which is what the "after" tip list is made of. A mapping with no local
        // destination contributes unconditionally; one that has a destination
        // contributes only when the ref actually moved.
        if opts.recurse != Recurse::No {
            if let Some(id) = remote_id {
                if old_id != Some(id) {
                    tips.after.push(id);
                }
            }
        }

        // ```c
        // if ((flags & REF_HAVE_NEW) && !new_target && !is_null_oid(new_oid) &&
        //     !(flags & REF_SKIP_OID_VERIFICATION) && !(flags & REF_LOG_ONLY)) {
        //         struct object *o = parse_object(transaction->ref_store->repo, new_oid);
        //         [...]
        //         if (o->type != OBJ_COMMIT && is_branch(refname)) {
        //                 strbuf_addf(err, _("trying to write non-commit object %s to branch '%s'"),
        //                             oid_to_hex(new_oid), refname);
        //                 return REF_TRANSACTION_ERROR_INVALID_NEW_VALUE;
        //         }
        // ```
        //
        // (`ref_transaction_update()`, refs.c at v2.55.0.) A branch holds a
        // commit and nothing else, so `git fetch . ambi-ann:refs/heads/pick` —
        // an annotated tag aimed at `refs/heads/` — is refused by the ref store
        // rather than by anything in `fetch`. The type tested is the object's
        // own, not its peeled one: `parse_object()` returns the tag object, so a
        // tag that points at a perfectly good commit is still not a commit.
        // `is_branch()` is `HEAD` or `refs/heads/`.
        //
        // Measured against stock 2.55.0: `error: trying to write non-commit
        // object <id> to branch 'refs/heads/pick'`, a summary row of
        // `! [new tag] ambi-ann -> pick  (unable to update local ref)`, exit 1,
        // and no `refs/heads/pick` — not even a reflog for it.
        //
        // gitoxide's `update_refs` has no equivalent check and applies its edits
        // inside `receive()`, so the write has already happened by the time this
        // loop sees it and is put back instead of prevented. That reconstruction
        // is exact — see [`undo_ref_write`] for the reflog half, which is the
        // part a plain second edit would get wrong.
        let non_commit = remote_id.filter(|_| is_branch(local_full.as_bstr())).filter(|id| {
            repo.find_object(*id)
                .is_ok_and(|o| o.kind != gix::object::Kind::Commit)
        });
        let (flag, reason) = match non_commit {
            None => (flag, reason),
            Some(id) => {
                eprintln!(
                    "error: trying to write non-commit object {id} to branch '{}'",
                    local_full.as_bstr()
                );
                if edit.is_some() {
                    undo_ref_write(repo, local_full.as_ref(), old_id)?;
                }
                rejected = true;
                ('!', "  (unable to update local ref)")
            }
        };
        // `ref_update_display_info_set_failed()` (builtin/fetch.c:933-945) of a row whose
        // ref `commit_ref_transaction()` found among the transaction's rejections
        // (:2185-2190). The summary width was taken before the commit (:2099-2100), so
        // unlike an update refused earlier it keeps its column.
        let (flag, reason) = if store_refused.contains(local_full.as_bstr()) {
            ('!', "  (unable to update local ref)")
        } else {
            (flag, reason)
        };

        // `--porcelain`'s two id columns: a ref that did not exist before shows
        // the null id on the left, and one that stayed put repeats its own id on
        // both sides (git prints `<old-object-id> <new-object-id>` either way).
        // A refused update wrote nothing, so its left column is the value the
        // local ref still holds — `ref->old_oid`, not the remote's.
        let (porcelain_old, porcelain_new) = match &update.mode {
            Mode::New => (null, remote_id.unwrap_or(null)),
            _ => (
                old_id
                    .or_else(|| {
                        repo.try_find_reference(local_full.as_ref())
                            .ok()
                            .flatten()
                            .and_then(|r| r.target().try_id().map(ToOwned::to_owned))
                    })
                    // A ref `--prune` deleted first still had `ref->old_oid` read before it went
                    // (builtin/fetch.c:631-651).
                    .or_else(|| pruned_values.get(&local_full).copied())
                    .or(remote_id)
                    .unwrap_or(null),
                new_id.or(remote_id).unwrap_or(null),
            ),
        };
        update_lines.push(Line {
            flag,
            summary,
            from,
            to,
            reason,
            old: porcelain_old,
            new: porcelain_new,
            full: local_full.as_bstr().to_string(),
            status,
            backfill,
        });
    }

    if let Some((name, worktree)) = checked_out {
        // gitoxide reports the worktree as the repository was discovered (often
        // `.`); git names it absolutely, so the path is anchored on the current
        // directory and lexically normalized — no symlink resolution, which git
        // does not do either.
        let cwd = std::env::current_dir().unwrap_or_default();
        let absolute: std::path::PathBuf = if worktree.is_absolute() {
            worktree.clone()
        } else {
            cwd.join(&worktree)
        }
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
        let worktree = gix::path::normalize(std::borrow::Cow::Owned(absolute.clone()), &cwd)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or(absolute);
        eprintln!(
            "fatal: refusing to fetch into branch '{name}' checked out at '{}'",
            worktree.display()
        );
        return Ok(Verdict::Fatal);
    }

    // `backfill_tags()` queues the re-proposed tags in the same `REF_TRANSACTION_ALLOW_FAILURE`
    // transaction, as new refs named after the remote's `refs/tags/` ("storing tag",
    // `update_local_ref()`, builtin/fetch.c:1023-1031); a first pass that failed never gets
    // there (:2066-2070).
    if !rejected {
        for mapping in &refollowed {
            let (Some(name), Some(id)) = (mapping.local.as_ref(), mapping.remote.as_id()) else {
                continue;
            };
            repo.edit_reference(RefEdit {
                change: Change::Update {
                    log: LogChange {
                        mode: RefLog::AndReference,
                        force_create_reflog: false,
                        message: format!("{}: storing tag", opts.reflog_action).into(),
                    },
                    expected: PreviousValue::MustNotExist,
                    new: Target::Object(id.to_owned()),
                },
                name: FullName::try_from(name.clone())?,
                deref: false,
            })?;
        }
    }

    // `--atomic` aborted the transaction: no ref moved, the pruned ones included, so no FETCH_HEAD
    // row may be recorded either. git leaves the file truncated and empty, and still prints the
    // summary of what it would have done.
    // An `--atomic` transaction the store refused wrote nothing either; its error comes after
    // the summary (builtin/fetch.c:2101-2110, :2195-2200).
    let transaction_error = update_refs.transaction_error.as_ref();
    let atomic_abort = update_refs.rejected_atomically || transaction_error.is_some();

    // ```c
    // if (dry_run)
    //         return 0;
    // ```
    //
    // (`s_update_ref()`, builtin/fetch.c:651-652.) A dry run queues nothing, but `do_fetch()`
    // begins its transaction and commits it all the same (:2037-2044, :2075-2078), or under
    // `--atomic` with a refused update aborts it (:2140-2147), so the hook runs over an empty
    // transaction.
    if opts.dry_run {
        if atomic_abort {
            gix::refs::file::run_transaction_hook(&repo.refs, "aborted", b"");
        } else {
            repo.edit_references(Vec::<RefEdit>::new())?;
        }
    }

    // ```c
    // if (advice_enabled(ADVICE_FETCH_SHOW_FORCED_UPDATES)) {
    //         if (!config->show_forced_updates) {
    //                 warning(_(warn_show_forced_updates));
    //         } else if (forced_updates_ms > FORCED_UPDATES_DELAY_WARNING_IN_MS) {
    //                 warning(_(warn_time_show_forced_updates), forced_updates_ms / 1000.0);
    //         }
    // }
    // ```
    //
    // (`store_updated_refs()`, builtin/fetch.c:1351-1358.) The note closes the walk over the
    // ref map, so it is printed only by a fetch that got that far: not by one whose remote or
    // refspec was refused, not by `--negotiate-only`, not after the connectivity check's
    // `goto abort`, and under `fetch_multiple()` by each child rather than the parent. Its
    // place is ahead of everything `do_fetch()` does after `fetch_and_consume_refs()`: the
    // `--set-upstream` warnings and the summary rendered at `cleanup:`. The timing half is
    // not ported; this build does not time the forced-update check.
    //
    // `backfill_tags()` runs `store_updated_refs()` a second time, so the note is
    // printed once more whenever that pass had tags to store — which it only
    // reaches when the first pass refused nothing.
    if !opts.show_forced_updates && crate::advice::Advice::FetchShowForcedUpdates.enabled_in(repo) {
        let passes = if backfill_rows > 0 && !rejected { 2 } else { 1 };
        for _ in 0..passes {
            eprintln!(
                "warning: fetch normally indicates which branches had a forced update,\n\
                 but that check has been disabled; to re-enable, use '--show-forced-updates'\n\
                 flag or run 'git config fetch.showForcedUpdates true'"
            );
        }
    }

    // `ref_transaction_rejection_handler()` (builtin/fetch.c:1832-1872) over the updates the
    // transaction refused, from `commit_ref_transaction()` ahead of `FETCH_HEAD` and the summary.
    let mut conflict_msg_shown = false;
    for rejection in &update_refs.rejections {
        use gix::refs::file::transaction::ErrorKind;
        if rejection.kind == ErrorKind::NameConflict && !conflict_msg_shown {
            eprintln!(
                "error: some local refs could not be updated; try running\n 'git remote prune {}' to remove any old, conflicting branches",
                remote_name.clone().or_else(|| name_or_url.map(|n| n.to_string())).unwrap_or_default()
            );
            conflict_msg_shown = true;
        } else if !rejection.message.is_empty() {
            eprintln!("error: {}", rejection.message);
        } else {
            eprintln!("error: fetching ref {} failed: {}", rejection.refname, rejection.kind.message());
        }
    }

    fetch_head.write(if atomic_abort { &[] } else { &fetch_head_rows })?;

    // ```c
    // if (set_upstream) {
    //         struct branch *branch = branch_get("HEAD");
    //         struct ref *rm;
    //         struct ref *source_ref = NULL;
    //         [...]
    //         for (rm = ref_map; rm; rm = rm->next) {
    //                 if (!rm->peer_ref) {
    //                         if (source_ref) {
    //                                 warning(_("multiple branches detected, incompatible with --set-upstream"));
    //                                 goto cleanup;
    //                         } else {
    //                                 source_ref = rm;
    //                         }
    //                 }
    //         }
    // ```
    //
    // (builtin/fetch.c:2076-2127.) The upstream it records is the branch that went to
    // `FETCH_HEAD` — the ref-map entry with no local destination, of which there must be
    // exactly one. `install_branch_config(0, …)` writes the three keys without the notice
    // `git branch -u` prints, because the `BRANCH_CONFIG_VERBOSE` bit is not set here.
    // Skipped with `set_head()` once an `--atomic` transaction failed (builtin/fetch.c:2105-2110).
    if opts.set_upstream && transaction_error.is_none() {
        let mut source: Option<String> = None;
        let mut ambiguous = false;
        for mapping in &ref_map.mappings {
            if not_in_ref_map.contains(&std::ptr::from_ref(mapping)) {
                continue;
            }
            if mapping.local.is_none() {
                if source.is_some() {
                    ambiguous = true;
                    break;
                }
                source = Some(
                    mapping
                        .remote
                        .as_name()
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                );
            }
        }
        // git names the remote by `transport->remote->name`, which for a URL that was never
        // configured is the URL exactly as it was typed.
        let remote_display = remote_name
            .clone()
            .or_else(|| name_or_url.map(|n| n.to_string()))
            .unwrap_or_default();
        if ambiguous {
            eprintln!("warning: multiple branches detected, incompatible with --set-upstream");
        } else if let Some(name) = source {
            let short = name.strip_prefix("refs/heads/").unwrap_or(&name).to_string();
            match repo.head_name()? {
                None => eprintln!(
                    "warning: could not set upstream of HEAD to '{short}' from '{remote_display}' when it does not point to any branch."
                ),
                Some(head) => {
                    let branch = head.shorten().to_string();
                    if name == "HEAD" || name.starts_with("refs/heads/") {
                        super::branch::install_tracking(
                            repo,
                            &branch,
                            &(remote_display, name.clone(), short),
                            true,
                        )?;
                    } else if name.starts_with("refs/remotes/") {
                        eprintln!(
                            "warning: not setting upstream for a remote remote-tracking branch"
                        );
                    } else if name.starts_with("refs/tags/") {
                        eprintln!("warning: not setting upstream for a remote tag");
                    } else {
                        eprintln!("warning: unknown branch type");
                    }
                }
            }
        } else {
            eprintln!(
                "warning: no source branch found;\nyou need to specify exactly one branch with the --set-upstream option"
            );
        }
    }

    // git's `do_set_head`: only a refspec-less fetch of a configured remote follows the remote's
    // `HEAD`, and only when `remote.<name>.followRemoteHEAD` is not `never`. `--dry-run` does not
    // stop it: `set_head()` is not one of the writes `dry_run` guards (builtin/fetch.c:2121-2127).
    // It runs ahead of the summary, which `cleanup:` prints (:2186-2192), and not at all once an
    // `--atomic` transaction failed (:2105-2110).
    if !explicit_refspecs && has_configured_refspecs && transaction_error.is_none() {
        if let Some(name) = remote_name.as_deref() {
            set_head_from_remote(repo, name, follow_head.unwrap_or(FollowRemoteHead::Create), ref_map, opts)?;
        }
    }

    // --- print the summary ------------------------------------------------
    // ```c
    // /*
    //  * We do a pass for each fetch_head_status type in their enum order, so
    //  * merged entries are written before not-for-merge. [...]
    //  */
    // for (want_status = FETCH_HEAD_MERGE;
    //      want_status <= FETCH_HEAD_IGNORE;
    //      want_status++) {
    //         for (rm = ref_map; rm; rm = rm->next) {
    // ```
    //
    // (`store_updated_refs()`, builtin/fetch.c:1241-1249.) The summary rows are appended
    // inside that same double loop, so the order git prints is status-major and ref-map
    // order within each status — the merge candidate first, then the ordinary updates in
    // the order the remote advertised them, then the opportunistic tracking-ref updates.
    // A stable sort on the key reproduces it, because the walk above already visits the
    // mappings in ref-map order.
    update_lines.sort_by_key(|l| (l.backfill, l.status));

    // The pruned refs were reported as they went, ahead of the fetch.
    let lines = update_lines;

    if !opts.quiet && !lines.is_empty() {
        if opts.porcelain {
            // Machine-readable: `<flag> <old> <new> <local-ref>` on stdout, with
            // no `From <url>` header — git documents this as the parseable form.
            let mut out = String::new();
            for l in &lines {
                out.push_str(&format!(
                    "{} {} {} {}\n",
                    l.flag,
                    l.old.to_hex(),
                    l.new.to_hex(),
                    l.full
                ));
            }
            print!("{out}");
        } else {
            let rendered: Vec<(String, String)> = lines
                .iter()
                .map(|l| {
                    if opts.compact {
                        compact(&l.from, &l.to)
                    } else {
                        (l.from.clone(), l.to.clone())
                    }
                })
                .collect();
            // git's columns are fixed, not fitted: the summary is padded to
            // `transport_summary_width()` (`2 * <abbrev> + 3`, wide enough for an
            // `<old>...<new>` range) and the `<from>` column starts at
            // `REFCOL_WIDTH` and only grows past it for a longer name.
            //
            // ```c
            // int summary_width = 0;
            // …
            // if (retcode)
            //         goto cleanup;
            // if (verbosity >= 0)
            //         summary_width = transport_summary_width(ref_map);
            // …
            // cleanup:
            //         for (size_t i = 0; i < display_array.nr; i++)
            //                 ref_update_display_info_display(info, &display_state, summary_width);
            // ```
            //
            // (builtin/fetch.c:1903, :2059-2062, :2145-2152.) The rows are now
            // collected during the fetch and rendered from `cleanup:`, and the
            // width is assigned on the way past — so a fetch that bails early,
            // which a rejected ref update does, renders the whole report with a
            // summary width of **zero**: every row loses the column and the
            // summary is followed by a single space. Verified on stock 2.55.0
            // against a peer with one rejected and one new branch in the same
            // invocation, where both rows come out unpadded:
            //
            // ```text
            //  ! [rejected] main       -> div  (non-fast-forward)
            //  * [new branch] other      -> newone
            // ```
            //
            // git 2.50.1 padded both, which is why this is the one row shape the
            // two releases disagree about.
            let sw = if rejected { 0 } else { 2 * abbrev + 3 };
            // The `<from>` column is the width `display_state_init()` took from the ref map
            // (builtin/fetch.c:2017-2018), the one the pruned rows were printed with, and the
            // header is printed once, by the first row (`shown_url`, :848-851).
            let fw = refcol;
            if !shown_url {
                eprintln!("From {url}");
            }
            for (l, (from, to)) in lines.iter().zip(&rendered) {
                eprintln!(
                    " {} {:<sw$} {:<fw$} -> {}{}",
                    l.flag, l.summary, from, to, l.reason,
                );
            }
        }
    }

    // `if (retcode && atomic_fetch) goto cleanup;` (builtin/fetch.c:2105-2110): an `--atomic`
    // transaction the store refused skips `set_head()`, and `cleanup:` reports the store's text
    // after the summary (:2195-2200). `do_fetch()` returns the `enum ref_transaction_error`
    // (refs.h:20-37), which `cmd_fetch()` exits with.
    if let Some((kind, message)) = transaction_error {
        use gix::refs::file::transaction::ErrorKind;
        eprintln!("error: {message}");
        let code: i32 = match kind {
            ErrorKind::Generic => -1,
            ErrorKind::NameConflict => -2,
            ErrorKind::CreateExists => -3,
            ErrorKind::NonexistentRef => -4,
            ErrorKind::IncorrectOldValue => -5,
            ErrorKind::InvalidNewValue => -6,
            ErrorKind::ExpectedSymref => -7,
            ErrorKind::CaseConflict => -8,
        };
        return Ok(Verdict::Failed(code as u8));
    }

    Ok(if rejected || !update_refs.rejections.is_empty() { Verdict::Rejected } else { Verdict::Ok })
}

/// `remote.<name>.followRemoteHEAD`, git's `enum follow_remote_head_settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FollowRemoteHead {
    /// Never create or move `refs/remotes/<name>/HEAD`.
    Never,
    /// Create it when absent, never move an existing one. git's default.
    Create,
    /// Like `create`, plus a message when the remote's `HEAD` differs from ours. The payload is
    /// `warn-if-not-<branch>`'s branch, for which the message is suppressed.
    Warn(Option<String>),
    /// Silently update it to whatever the remote says.
    Always,
}

/// `remote.<name>.followRemoteHEAD` as `handle_config()` (remote.c:583-600) folds every
/// value into `struct remote` in configuration order: an unrecognized one is a warning that
/// leaves the setting as the values before it made it. `None` is git 2.56's
/// `FOLLOW_REMOTE_UNCONFIGURED`, which hands the choice to `fetch.followRemoteHEAD`.
fn follow_remote_head(repo: &gix::Repository, remote_name: &str) -> Option<FollowRemoteHead> {
    let mut follow = None;
    for value in crate::config::multi_values(repo, &format!("remote.{remote_name}.followRemoteHEAD")) {
        follow = Some(match value.as_str() {
            "never" => FollowRemoteHead::Never,
            "create" => FollowRemoteHead::Create,
            "warn" => FollowRemoteHead::Warn(None),
            "always" => FollowRemoteHead::Always,
            other => match other.strip_prefix("warn-if-not-") {
                Some(branch) => FollowRemoteHead::Warn(Some(branch.to_owned())),
                None => {
                    eprintln!("warning: unrecognized followRemoteHEAD value '{value}' ignored");
                    continue;
                }
            },
        });
    }
    follow
}

/// `fetch.followRemoteHEAD` as `git_fetch_config()` (builtin/fetch.c:178-192, git 2.56)
/// reads it at the top of `cmd_fetch()`, for every fetch: each value in configuration
/// order, an unrecognized one (`warn-if-not-<branch>` included) warned about and
/// skipped, and a valueless one `config_error_nonbool()`, which the config walk dies on.
fn fetch_follow_remote_head(repo: &gix::Repository) -> Option<FollowRemoteHead> {
    const KEY: &str = "fetch.followremotehead";
    let mut follow = None;
    for entry in crate::config::walk_config(repo) {
        if entry.key != KEY {
            continue;
        }
        let Some(value) = entry.value else {
            eprintln!("error: missing value for '{KEY}'");
            crate::config::die_128(&entry.origin.die_linenr(KEY));
        };
        follow = Some(match value.as_str() {
            "never" => FollowRemoteHead::Never,
            "create" => FollowRemoteHead::Create,
            "warn" => FollowRemoteHead::Warn(None),
            "always" => FollowRemoteHead::Always,
            _ => {
                eprintln!("warning: unrecognized fetch.followRemoteHEAD value '{value}' ignored");
                continue;
            }
        });
    }
    follow
}

/// Port of git's `prune_refs()` (builtin/fetch.c:1465-1512): delete every local ref
/// [`get_stale_heads`] finds, and return the `[deleted]` rows, the deletions the update
/// transaction is to begin with under `--atomic`, and the dangling-symref warnings that follow
/// the rows.
///
/// ```c
/// if (!dry_run) {
///         if (transaction) {
///                 for (ref = stale_refs; ref; ref = ref->next) {
///                         result = ref_transaction_delete(transaction, ref->name, NULL,
///                                                         NULL, 0, "fetch: prune", &err);
///                         [...]
///                 }
///         } else {
///                 result = refs_delete_refs(get_main_ref_store(the_repository),
///                                           "fetch: prune", &refnames,
///                                           0);
///         }
/// }
/// ```
///
/// Without `--atomic` the deletions are one transaction of their own, committed here.
fn prune_refs(
    repo: &gix::Repository,
    prune: bool,
    rs: &[gix::refspec::RefSpec],
    ref_map: &gix::remote::fetch::RefMap,
    opts: &FetchOpts,
) -> Result<(Vec<Line>, Vec<RefEdit>, Vec<String>)> {
    if !prune {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let stale = get_stale_heads(repo, rs, ref_map)?;

    let deletions: Vec<RefEdit> = stale
        .iter()
        .map(|(name, _, _)| RefEdit {
            change: Change::Delete {
                expected: PreviousValue::Any,
                log: RefLog::AndReference,
                message: "fetch: prune".into(),
            },
            name: name.clone(),
            deref: false,
        })
        .collect();
    // `prune_refs()` deletes the stale refs in a transaction of its own or the `--atomic` one
    // (builtin/fetch.c:1475-1490), locking each.
    if !opts.dry_run && !deletions.is_empty() {
        note_ref_lock();
    }
    let atomic = match (opts.dry_run, opts.atomic) {
        (true, _) => Vec::new(),
        (false, true) => deletions,
        (false, false) => {
            if !deletions.is_empty() {
                repo.edit_references(deletions)?;
            }
            Vec::new()
        }
    };
    // `refs_warn_dangling_symrefs(..., stderr, "   ", dry_run, &refnames)` under
    // `verbosity >= 0`, after the rows (builtin/fetch.c:1502-1504).
    let names: Vec<FullName> = stale.iter().map(|(name, _, _)| name.clone()).collect();
    let dangling = match opts.quiet {
        true => Vec::new(),
        false => super::remote::dangling_symref_warnings(repo, &names, "   ", opts.dry_run)?,
    };

    let null = gix::ObjectId::null(repo.object_hash());
    let lines = stale
        .into_iter()
        .map(|(name, short, id)| Line {
            flag: '-',
            summary: "[deleted]".to_string(),
            from: "(none)".to_string(),
            to: short,
            reason: "",
            old: id,
            new: null,
            full: name.as_bstr().to_string(),
            // Prune rows are not ref-map entries at all: `prune_refs()` reports them
            // before the walk, and they are prepended to the summary.
            status: 0,
            backfill: false,
        })
        .collect();
    Ok((lines, atomic, dangling))
}

/// `get_stale_heads()` (remote.c:2675-2692): every local ref that a refspec of `rs` maps a remote
/// name onto, when none of the names it maps back to is in the ref map. The ref map's names are
/// the *remote* names it was built from, so an exact refspec with an unqualified source,
/// `feat:refs/remotes/origin/feat`, maps its destination back to the literal `feat`, which no
/// ref-map entry (`refs/heads/feat`) is called, and the destination is stale.
fn get_stale_heads(
    repo: &gix::Repository,
    rs: &[gix::refspec::RefSpec],
    ref_map: &gix::remote::fetch::RefMap,
) -> Result<Vec<(FullName, String, gix::ObjectId)>> {
    let ref_names: HashSet<&BStr> = ref_map.mappings.iter().filter_map(|m| m.remote.as_name()).collect();
    let mut names: Vec<FullName> = Vec::new();
    for r in repo.references()?.prefixed(b"refs/".as_slice())? {
        names.push(r.map_err(anyhow::Error::msg)?.name().to_owned());
    }
    // `refs_for_each_ref()` walks in name order.
    names.sort();
    let mut stale = Vec::new();
    for name in names {
        // `get_stale_heads_cb()` (remote.c:2644-2673).
        let matches = refspec_find_all_matches(rs, name.as_bstr());
        if matches.is_empty() {
            continue;
        }
        // A symref is never stale.
        let Ok(r) = repo.find_reference(name.as_ref()) else { continue };
        let TargetRef::Object(id) = r.target() else { continue };
        if matches.iter().any(|m| ref_names.contains(m.as_bstr())) {
            continue;
        }
        stale.push((name.clone(), name.shorten().to_string(), id.to_owned()));
    }
    Ok(stale)
}

/// `refspec_find_all_matches()` (refspec.c:406-435) for a query that names a destination: the
/// source each refspec with a destination maps `dst` back to, unless the source `dst` comes from
/// is excluded by a negative refspec ([`refspec_find_negative_match`]).
fn refspec_find_all_matches(rs: &[gix::refspec::RefSpec], dst: &BStr) -> Vec<BString> {
    if refspec_find_negative_match(rs, dst) {
        return Vec::new();
    }
    let mut results = Vec::new();
    for spec in rs {
        let spec = spec.to_ref();
        let (Some(key), Some(value)) = (spec.destination(), spec.source()) else { continue };
        if refspec_is_negative(&spec) {
            continue;
        }
        if refspec_is_pattern(value) {
            if let Some(expansion) = match_refname_with_pattern(key, dst, Some(value)) {
                results.push(expansion);
            }
        } else if dst == key {
            results.push(value.to_owned());
        }
    }
    results
}

/// `refspec_find_negative_match()` (refspec.c:349-404): map `needle` back through every positive
/// refspec — a pattern through its destination (its source when it has none), a literal by
/// comparing `needle` with its *source* — and report whether any name that yields is excluded by
/// a negative refspec (`refname_matches_negative_refspec_item()`, :338-347). The `matching`
/// branch is for `:`, which only a push refspec can be (:47-50).
fn refspec_find_negative_match(rs: &[gix::refspec::RefSpec], needle: &BStr) -> bool {
    let negative = refspec_is_negative;
    if !rs.iter().any(|s| negative(&s.to_ref())) {
        return false;
    }
    let mut reversed: Vec<BString> = Vec::new();
    for spec in rs {
        let spec = spec.to_ref();
        if negative(&spec) {
            continue;
        }
        let src = spec.source().unwrap_or_default();
        if refspec_is_pattern(src) {
            let key = spec.destination().unwrap_or(src);
            if let Some(expansion) = match_refname_with_pattern(key, needle, Some(src)) {
                reversed.push(expansion);
            }
        } else if needle == src {
            reversed.push(src.to_owned());
        }
    }
    reversed.iter().any(|name| {
        rs.iter().map(|s| s.to_ref()).filter(negative).any(|spec| {
            let src = spec.source().unwrap_or_default();
            // `refspec_match()` (refspec.c:329-336).
            match refspec_is_pattern(src) {
                true => match_refname_with_pattern(src, name.as_bstr(), None).is_some(),
                false => src == name.as_bstr(),
            }
        })
    })
}

/// `item->negative` (refspec.c:32-35): a `^<src>` exclusion.
fn refspec_is_negative(spec: &gix::refspec::RefSpecRef<'_>) -> bool {
    matches!(
        spec.instruction(),
        gix::refspec::Instruction::Fetch(gix::refspec::instruction::Fetch::Exclude { .. })
    )
}

/// `item->pattern` (refspec.c:52-69): for a fetch refspec that parsed, the source holds a `*`
/// exactly when the destination (if any) does.
fn refspec_is_pattern(src: &BStr) -> bool {
    src.contains(&b'*')
}

/// `match_refname_with_pattern()` (refspec.c:301-327): whether `refname` matches the one-`*`
/// `pattern`, and with a `replacement`, the replacement with its `*` swapped for what the
/// pattern's `*` matched. Without a replacement a match yields an empty name.
fn match_refname_with_pattern(pattern: &BStr, refname: &BStr, replacement: Option<&BStr>) -> Option<BString> {
    let star = pattern.find_byte(b'*')?;
    let (prefix, suffix) = (&pattern[..star], &pattern[star + 1..]);
    if !refname.starts_with(prefix) || refname.len() < prefix.len() + suffix.len() || !refname.ends_with(suffix) {
        return None;
    }
    let matched = &refname[prefix.len()..refname.len() - suffix.len()];
    let Some(replacement) = replacement else { return Some(BString::default()) };
    let vstar = replacement.find_byte(b'*')?;
    let mut out = BString::from(&replacement[..vstar]);
    out.extend_from_slice(matched);
    out.extend_from_slice(&replacement[vstar + 1..]);
    Some(out)
}

/// `refcol_width()` (builtin/fetch.c:687-728): the width of the summary's `<from>` column,
/// which `display_state_init()` takes from the ref map before anything is pruned or fetched.
///
/// ```c
/// if (ref->status == REF_STATUS_REJECT_SHALLOW ||
///     !ref->peer_ref ||
///     !strcmp(ref->name, "HEAD"))
///         continue;
/// /* uptodate lines are only shown on high verbosity level */
/// if (verbosity <= 0 && oideq(&ref->peer_ref->old_oid, &ref->old_oid))
///         continue;
/// rlen = utf8_strwidth(prettify_refname(ref->name));
/// if (!compact_format)
///         llen = utf8_strwidth(prettify_refname(ref->peer_ref->name));
/// len = 21 /* flag and summary */ + rlen + 4 /* -> */ + llen;
/// if (len >= max)
///         continue;
/// ```
fn refcol_width(repo: &gix::Repository, ref_map: &gix::remote::fetch::RefMap, opts: &FetchOpts) -> usize {
    // `prettify_refname()` (refs.c): only these three prefixes are dropped.
    let prettify = |name: &str| -> usize {
        let short = ["refs/heads/", "refs/tags/", "refs/remotes/"]
            .iter()
            .find_map(|prefix| name.strip_prefix(prefix))
            .unwrap_or(name);
        unicode_width::UnicodeWidthStr::width(short)
    };
    let mut max = crate::pager::term_columns();
    if opts.compact {
        max = max * 2 / 3;
    }
    let mut width = REFCOL_WIDTH;
    for mapping in &ref_map.mappings {
        let Some(local) = mapping.local.as_ref() else { continue };
        let name = match mapping.remote.as_name() {
            Some(name) => name.to_string(),
            None => mapping.remote.as_id().map(|id| id.to_string()).unwrap_or_default(),
        };
        if name == "HEAD" {
            continue;
        }
        if !opts.verbose {
            // `peer_ref->old_oid`: the value the local ref resolves to, tags unpeeled.
            let mut current = repo.try_find_reference(local.as_bstr()).ok().flatten();
            let mut old_oid = None;
            for _ in 0..5 {
                let Some(r) = current.take() else { break };
                if let Some(id) = r.target().try_id() {
                    old_oid = Some(id.to_owned());
                    break;
                }
                current = r.follow().and_then(Result::ok);
            }
            if mapping.remote.as_id().is_some_and(|id| old_oid == Some(id.to_owned())) {
                continue;
            }
        }
        let rlen = prettify(&name);
        let llen = if opts.compact { 0 } else { prettify(&local.to_string()) };
        if (21 + rlen + 4 + llen) as i64 >= max {
            continue;
        }
        width = width.max(rlen);
    }
    width
}

/// The order `do_fetch()` queues the updates of `ref_map` in, as each local ref's rank.
///
/// `store_updated_refs()` walks the ref map once per `fetch_head_status` (builtin/fetch.c:1241-1249)
/// and `update_local_ref()` queues each update as it is met, so the transaction holds the merge
/// candidates first, then the rest, then the opportunistic entries; `backfill_tags()` runs the
/// same walk over the tags it recovered, sorted by name (:395), after all of them (:2050-2071).
fn update_order(
    ref_map: &gix::remote::fetch::RefMap,
    tag_passes: &TagPasses,
    mut status: FetchHeadStatus<'_>,
) -> std::collections::HashMap<FullName, u32> {
    let deferred = |m: &gix::protocol::fetch::refmap::Mapping| {
        m.remote.as_name().is_some_and(|n| tag_passes.deferred.contains(BStr::new(n)))
    };
    let mut second_pass: Vec<_> = ref_map.mappings.iter().filter(|m| deferred(m)).collect();
    second_pass.sort_by_key(|m| m.remote.as_name().map(ToOwned::to_owned));
    let mut ranked: Vec<(bool, u8, FullName)> = Vec::new();
    for (mapping, backfill) in ref_map
        .mappings
        .iter()
        .filter(|m| !deferred(m))
        .map(|m| (m, false))
        .chain(second_pass.into_iter().map(|m| (m, true)))
    {
        let Some(head_status) = status.next(ref_map, mapping, backfill) else { continue };
        if let Some(local) = mapping.local.as_ref() {
            if let Ok(name) = FullName::try_from(local.as_bstr()) {
                ranked.push((backfill, head_status, name));
            }
        }
    }
    ranked.sort_by_key(|(backfill, head_status, _)| (*backfill, *head_status));
    let mut order = std::collections::HashMap::new();
    for (rank, (_, _, name)) in ranked.into_iter().enumerate() {
        order.entry(name).or_insert(rank as u32);
    }
    order
}

/// An exact object id on the command line becomes a ref named after the refspec source as
/// typed, `alloc_ref(name)` with `name = refspec->src` (remote.c:2141-2152), and that `rm->name`
/// is what the summary row and the FETCH_HEAD note quote (builtin/fetch.c:1324-1365).
fn exact_oid_source(
    ref_map: &gix::remote::fetch::RefMap,
    mapping: &gix::protocol::fetch::refmap::Mapping,
) -> Option<String> {
    mapping.remote.as_id().and_then(|_| {
        mapping
            .spec_index
            .get(&ref_map.refspecs, &ref_map.extra_refspecs)
            .and_then(|spec| spec.to_ref().source().map(|src| src.to_string()))
    })
}

/// `rm->name` of a ref-map entry: the remote ref, or the object id as typed.
fn remote_full_name(
    ref_map: &gix::remote::fetch::RefMap,
    mapping: &gix::protocol::fetch::refmap::Mapping,
) -> String {
    mapping
        .remote
        .as_name()
        .map(|n| n.to_string())
        .or_else(|| exact_oid_source(ref_map, mapping))
        .unwrap_or_default()
}

/// git's `enum fetch_head_status` of each ref-map entry, as `store_updated_refs()` meets them
/// (builtin/fetch.c:1241-1249): `FETCH_HEAD_MERGE` (0), `FETCH_HEAD_NOT_FOR_MERGE` (1),
/// `FETCH_HEAD_IGNORE` (2). Some of it is decided by which entry comes first, so the entries
/// have to be asked about in ref-map order, the backfilled tags last.
struct FetchHeadStatus<'a> {
    explicit_refspecs: bool,
    upstream: Option<&'a (String, Vec<String>)>,
    remote_name: Option<&'a str>,
    /// `merge_spec_values[i]` is the index into `branch.<name>.merge` of extra refspec `i`.
    merge_spec_values: &'a [usize],
    /// ```c
    /// for (rm = *head; rm; rm = rm->next) {
    ///         if (branch_merge_matches(branch, i, rm->name)) {
    ///                 rm->fetch_head_status = FETCH_HEAD_MERGE;
    ///                 break;
    ///         }
    /// }
    /// ```
    ///
    /// (`add_merge_config()`, builtin/fetch.c:223-228.) The `break` is the whole point: the
    /// *first* ref-map entry naming `branch.<name>.merge` becomes the merge candidate, and a
    /// second refspec that maps the same remote ref somewhere else does not. The loop runs once
    /// per `branch.<name>.merge` (`branch->merge_nr`), matching with `refname_match()`, so each
    /// value marks its own first entry.
    merge_marked: Vec<bool>,
    first_row_marked: bool,
}

impl<'a> FetchHeadStatus<'a> {
    fn new(
        explicit_refspecs: bool,
        upstream: Option<&'a (String, Vec<String>)>,
        remote_name: Option<&'a str>,
        merge_spec_values: &'a [usize],
    ) -> Self {
        FetchHeadStatus {
            explicit_refspecs,
            upstream,
            remote_name,
            merge_spec_values,
            merge_marked: upstream.map_or_else(Vec::new, |(_, merges)| vec![false; merges.len()]),
            first_row_marked: false,
        }
    }

    /// The status of `mapping`, or `None` for a row of a `branch.<name>.merge` value an earlier
    /// entry already named, which git never adds to the ref map.
    fn next(
        &mut self,
        ref_map: &gix::remote::fetch::RefMap,
        mapping: &gix::protocol::fetch::refmap::Mapping,
        backfill: bool,
    ) -> Option<u8> {
        use gix::protocol::fetch::refmap::SpecIndex;
        let explicit_refspecs = self.explicit_refspecs;
        // Opportunistic mappings exist only to move the tracking ref. git marks them `FETCH_HEAD_IGNORE`
        // because their row would duplicate the one the command-line refspec already contributed.
        let opportunistic = ref_map.is_opportunistic(mapping);
        // git marks every entry a *command-line* refspec produced `FETCH_HEAD_MERGE`. Refs that only
        // automatic tag following pulled in are added afterwards and keep the default `not-for-merge`
        // — which includes a `--dry-run` second-pass row that re-renders a command-line mapping.
        let from_command_line =
            !backfill && explicit_refspecs && matches!(mapping.spec_index, SpecIndex::ExplicitInRemote(_));

        // git's `enum fetch_head_status` for this entry: the opportunistic second stage is
        // `FETCH_HEAD_IGNORE` (builtin/fetch.c:596), everything a command-line refspec
        // produced is `FETCH_HEAD_MERGE` ("Merge everything on the command line",
        // builtin/fetch.c:513-515), and with no command-line refspec the single entry
        // `add_merge_config()` picks out is the merge candidate. The rest are
        // `FETCH_HEAD_NOT_FOR_MERGE`.
        //
        // ```c
        // if (!i && !has_merge && ref_map &&
        //     !remote->fetch.items[0].pattern)
        //         ref_map->fetch_head_status = FETCH_HEAD_MERGE;
        // ```
        //
        // (`get_ref_map()`, builtin/fetch.c:559-561.) Without a `branch.<name>.merge`
        // for the current branch, the ref the first configured refspec names exactly
        // is the merge candidate. `branch_has_merge_config(branch_get(NULL))`: `set_merge()`
        // records merge configuration only for a branch with both `branch.<name>.remote` and
        // `branch.<name>.merge` (remote.c:1757-1776, 1837-1840) — the upstream.
        let has_merge = self.upstream.is_some();
        let first_exact_refspec_row = !explicit_refspecs
            && !has_merge
            && !self.first_row_marked
            && matches!(mapping.spec_index, SpecIndex::ExplicitInRemote(0))
            && ref_map
                .refspecs
                .first()
                .is_some_and(|s| !s.to_ref().source().is_some_and(|src| src.contains(&b'*')));
        // A row one of the `branch.<name>.merge` refspecs produced. git adds it only when no
        // earlier entry named that value (`if (rm) continue;`, builtin/fetch.c:229-230), so a
        // value a configured refspec already mapped leaves no row of its own.
        let merge_extra = match mapping.spec_index {
            SpecIndex::Implicit(i) => self.merge_spec_values.get(i).copied(),
            SpecIndex::ExplicitInRemote(_) => None,
        };
        if let Some(value) = merge_extra {
            if std::mem::replace(&mut self.merge_marked[value], true) {
                return None;
            }
        }
        let remote_name = self.remote_name;
        let merge_marked = &mut self.merge_marked;
        Some(if opportunistic {
            2
        } else if merge_extra.is_some() || from_command_line {
            0
        } else if first_exact_refspec_row {
            self.first_row_marked = true;
            0
        } else if !explicit_refspecs
            && self.upstream.is_some_and(|(r, merges)| {
                Some(r.as_str()) == remote_name
                    && merges.iter().zip(merge_marked.iter_mut()).fold(false, |hit, (m, marked)| {
                        if !*marked && crate::refname::refname_match(m, &remote_full_name(ref_map, mapping)) > 0 {
                            *marked = true;
                            true
                        } else {
                            hit
                        }
                    })
            })
        {
            0
        } else {
            1
        })
    }
}

/// Port of git's `set_head()`: point `refs/remotes/<name>/HEAD` at the branch the remote's `HEAD`
/// names, under the policy `remote.<name>.followRemoteHEAD` sets.
///
/// git ignores every failure here ("way too many cases where this can go wrong"), so an
/// undeterminable or unadvertised `HEAD` simply leaves the ref alone.
fn set_head_from_remote(
    repo: &gix::Repository,
    remote_name: &str,
    follow: FollowRemoteHead,
    ref_map: &gix::remote::fetch::RefMap,
    opts: &FetchOpts,
) -> Result<()> {
    if follow == FollowRemoteHead::Never {
        return Ok(());
    }
    let heads = super::remote::remote_head_names(ref_map);
    // Zero or several candidates leave `HEAD` undetermined, which git treats as nothing to do.
    let [head_name] = heads.as_slice() else {
        return Ok(());
    };

    // A bare mirror keeps its own `HEAD` in step instead of a tracking `HEAD`.
    let bare_mirror = repo.worktree().is_none()
        && repo
            .config_snapshot()
            .boolean(&format!("remote.{remote_name}.mirror"))
            .unwrap_or(false);
    let (head_ref, target) = if bare_mirror {
        ("HEAD".to_string(), format!("refs/heads/{head_name}"))
    } else {
        (
            format!("refs/remotes/{remote_name}/HEAD"),
            format!("refs/remotes/{remote_name}/{head_name}"),
        )
    };
    if !bare_mirror && repo.try_find_reference(target.as_str())?.is_none() {
        return Ok(());
    }

    // `refs_update_symref_extended()` prepares a transaction on the `HEAD` ref, which locks it
    // whether or not the ref already exists (refs.c:2532-2538).
    note_ref_lock();
    // `create_only` is what makes `create` and `warn` leave an existing `HEAD` where it is; only
    // `always` (and a bare mirror) rewrites it.
    let create_only = follow != FollowRemoteHead::Always && !bare_mirror;
    let (previous, was_detached) = super::remote::symref_prev(repo, head_ref.as_str())?;
    if create_only && previous.is_some() {
        // ```c
        // if (ref_transaction_create(transaction, ref, NULL, target,
        //                            REF_NO_DEREF, logmsg, &err))
        //         goto error_return;
        // prepret = ref_transaction_prepare(transaction, &err);
        // if (prepret && prepret != REF_TRANSACTION_ERROR_CREATE_EXISTS)
        //         goto error_return;
        // ```
        //
        // (`refs_update_symref_extended()`, refs.c:2532-2538.) The create is attempted all
        // the same: `ref_transaction_prepare()` runs the hook at `preparing` (refs.c:2713-2717)
        // before the backend finds the ref there, and the transaction is freed, not aborted.
        use gix::refs::file::transaction::{HookValue, hook_line};
        let mut lines = Vec::new();
        hook_line(
            &mut lines,
            repo.object_hash(),
            None,
            Some(HookValue::Symbolic(target.as_bytes().as_bstr())),
            head_ref.as_bytes().as_bstr(),
        );
        if !gix::refs::file::run_transaction_hook(&repo.refs, "preparing", &lines) {
            gix::refs::file::transaction_hook_refused(&repo.refs, "preparing", &[&lines]);
        }
    } else {
        let previous_id = super::remote::resolved_id(repo, head_ref.as_str())?;
        repo.edit_reference(RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: "fetch".into(),
                },
                expected: PreviousValue::Any,
                new: Target::Symbolic(full_ref_name(&target)?),
            },
            name: full_ref_name(&head_ref)?,
            deref: false,
        })?;
        // `refs_update_symref_extended(..., "fetch", ...)` (builtin/fetch.c:1802-1803) logs
        // the symref update with the object its new target resolves to, which gitoxide's
        // symbolic edit does not write.
        super::remote::log_symref_update(repo, head_ref.as_str(), previous_id, "fetch")?;
    }

    // `warn_set_head()`, gated on `verbosity >= 0` exactly as git gates it.
    if let (FollowRemoteHead::Warn(no_warn_branch), false) = (&follow, opts.quiet) {
        if no_warn_branch.as_deref() != Some(head_name.as_str()) {
            report_set_head_warn(remote_name, head_name, previous.as_deref(), was_detached);
        }
    }
    Ok(())
}

/// git's `warn_set_head()` (builtin/fetch.c:1731-1751) plus the `advice.fetchRemoteHEADWarn` hint it ends with.
fn report_set_head_warn(remote: &str, head_name: &str, previous: Option<&str>, was_detached: bool) {
    let prefix = format!("refs/remotes/{remote}/");
    let tracked = previous.and_then(|p| p.strip_prefix(prefix.as_str()));
    match tracked {
        Some(prev_head) if prev_head != head_name => {
            println!("'HEAD' at '{remote}' is '{head_name}', but we have '{prev_head}' locally.");
        }
        _ if was_detached && previous.is_some_and(|p| !p.is_empty()) => {
            let previous = previous.unwrap_or_default();
            println!(
                "'HEAD' at '{remote}' is '{head_name}', but we have a detached HEAD pointing to '{previous}' locally."
            );
        }
        _ => return,
    }
    if !crate::advice::enabled("fetchRemoteHEADWarn") {
        return;
    }
    // `set_head_advice_msg()` (builtin/fetch.c:1716-1729), reworded in git 2.56 to name
    // `fetch.followRemoteHEAD` too and to suggest `warn-if-not-<branch>`.
    let mut body = format!(
        "Run 'git remote set-head {remote} {head_name}' to follow the change, or modify\n\
         either of the 'remote.{remote}.followRemoteHEAD' or 'fetch.followRemoteHEAD'\n\
         configuration variables to handle the situation differently.\n\
         \n\
         Using this specific setting\n\
         \n\
         \x20   git config set remote.{remote}.followRemoteHEAD warn-if-not-{head_name}\n\
         \n\
         will suppress the warning until the remote changes HEAD to something else."
    );
    // `advise_if_enabled()`'s trailer, which git appends only while the slot is unconfigured.
    let unconfigured = crate::setup::discover()
        .map(|repo| {
            repo.config_snapshot()
                .boolean("advice.fetchRemoteHEADWarn")
                .is_none()
        })
        .unwrap_or(true);
    if unconfigured {
        body.push_str("\nDisable this message with \"git config set advice.fetchRemoteHEADWarn false\"");
    }
    crate::advice::print_hint(&body);
}

/// Validate a full ref name the way the ref edits in this module need it.
fn full_ref_name(name: &str) -> Result<FullName> {
    Ok(gix::refs::FullName::try_from(BString::from(name))?)
}

/// Apply the update gitoxide refused because the destination is checked out in a
/// worktree, which is what `-u`/`--update-head-ok` asks for.
///
/// The refspec's own force bit still decides whether a non-fast-forward is
/// allowed, so the outcome is one of git's ordinary summary rows: a fast-forward,
/// a forced update, "up to date", or a non-fast-forward rejection. `None` means
/// there is nothing to report (the ref already pointed at `new_id` and the
/// summary is not verbose).
fn update_checked_out_ref(
    repo: &gix::Repository,
    name: &FullName,
    new_id: gix::ObjectId,
    opts: &FetchOpts,
    allow_non_fast_forward: bool,
) -> Result<Option<(char, String, &'static str)>> {
    let existing = repo.find_reference(name.as_bstr())?;
    let old_id = existing.clone().peel_to_id()?.detach();
    if old_id == new_id {
        return Ok(if opts.verbose {
            Some(('=', "[up to date]".to_string(), ""))
        } else {
            None
        });
    }
    // A fast-forward is an update whose old value is an ancestor of the new one —
    // except that `--no-show-forced-updates` skips the check outright and treats
    // every update as one (`fast_forward = 1`, fetch.c:1046-1056). That is not
    // only a reporting shortcut: it decides which of git's three branches runs,
    // so it governs the rejection and the reflog message as well as the summary.
    let fast_forward = !opts.show_forced_updates
        || repo
            .merge_base(old_id, new_id)
            .map(|base| base.detach() == old_id)
            .unwrap_or(false);
    if !fast_forward && !allow_non_fast_forward {
        return Ok(Some((
            '!',
            "[rejected]".to_string(),
            "  (non-fast-forward)",
        )));
    }
    if !opts.dry_run {
        // `s_update_ref()` (fetch.c:641-655) composes every fetch reflog entry as
        // `<reflog action>: <what>`, where the action is `GIT_REFLOG_ACTION` or
        // the command line git rebuilt for itself, and `<what>` is the verdict
        // this branch reached — `fast-forward` or `forced-update`.
        let action = if fast_forward {
            "fast-forward"
        } else {
            "forced-update"
        };
        repo.edit_reference(RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: format!("{}: {action}", opts.reflog_action).into(),
                },
                expected: PreviousValue::MustExistAndMatch(Target::Object(old_id)),
                new: Target::Object(new_id),
            },
            name: name.clone(),
            // Deliberately not a deref: the destination is a branch, and the
            // matching `logs/HEAD` entry is the ref store's `split_head_update()`
            // to write, not this caller's.
            deref: false,
        })?;
    }
    let abbrev = abbrev_len(repo);
    let range = |sep: &str| {
        format!(
            "{}{sep}{}",
            old_id.to_hex_with_len(abbrev),
            new_id.to_hex_with_len(abbrev)
        )
    };
    Ok(Some(if fast_forward {
        (' ', range(".."), "")
    } else {
        ('+', range("..."), "  (forced update)")
    }))
}

/// ```c
/// int is_branch(const char *refname)
/// {
///         return !strcmp(refname, "HEAD") || starts_with(refname, "refs/heads/");
/// }
/// ```
///
/// (refs.c.) The predicate `ref_transaction_update()`'s commit-only rule is
/// gated on, and the reason a ref outside `refs/heads/` may hold any object at
/// all: `git fetch . ambi-ann:refs/x/pick` writes the tag object and exits 0.
fn is_branch(refname: &BStr) -> bool {
    refname == "HEAD" || refname.starts_with(b"refs/heads/")
}

/// Put a ref back the way it was before this fetch wrote it, reflog included.
///
/// The rollback half of the `ref_transaction_update()` check above. Stock git
/// never performs the write at all, so "put it back" has to be indistinguishable
/// from "never written": a ref that did not exist must leave no ref file *and no
/// reflog file*, and one that did must be back at its old id with no new reflog
/// line.
///
/// The reflog is the part a second `edit_reference()` cannot do on its own.
/// gitoxide has no "update the ref but not its log" mode — `RefLog::AndReference`
/// appends whenever the ref is logged — so restoring an existing ref by editing
/// it would leave *two* entries where stock leaves none. Both are therefore
/// removed from the tail of the log after the edit, and a log left empty is
/// deleted, which is the state a ref that was never touched is in.
///
/// A ref that did not exist is deleted with `RefLog::AndReference`, which takes
/// its whole log file with it in one step.
fn undo_ref_write(
    repo: &gix::Repository,
    name: &gix::refs::FullNameRef,
    old_id: Option<gix::ObjectId>,
) -> Result<()> {
    let log_path = repo.git_dir().join("logs").join(name.as_bstr().to_str_lossy().as_ref());
    match old_id {
        None => {
            repo.edit_reference(RefEdit {
                change: Change::Delete {
                    expected: PreviousValue::Any,
                    log: RefLog::AndReference,
                    message: Default::default(),
                },
                name: name.to_owned(),
                deref: false,
            })?;
        }
        Some(old) => {
            repo.edit_reference(RefEdit {
                change: Change::Update {
                    log: LogChange {
                        mode: RefLog::AndReference,
                        force_create_reflog: false,
                        message: Default::default(),
                    },
                    expected: PreviousValue::Any,
                    new: Target::Object(old),
                },
                name: name.to_owned(),
                deref: false,
            })?;
            // The fetch's entry and the restoring edit's, in that order at the
            // end of the file.
            drop_trailing_reflog_lines(&log_path, 2);
        }
    }
    Ok(())
}

/// Remove the last `n` lines from a reflog, deleting the file when nothing is
/// left — an empty `logs/<ref>` is not a state git ever writes, and a later
/// `git reflog` would read it as a ref with a log rather than one without.
fn drop_trailing_reflog_lines(path: &std::path::Path, n: usize) {
    let Ok(body) = std::fs::read_to_string(path) else {
        return;
    };
    let mut lines: Vec<&str> = body.lines().collect();
    for _ in 0..n {
        if lines.pop().is_none() {
            break;
        }
    }
    if lines.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let mut kept = lines.join("\n");
    kept.push('\n');
    let _ = std::fs::write(path, kept);
}

/// Every ref edit this fetch applied, paired with the value the ref held before
/// it — the input a rollback needs, in the order the edits were made.
///
/// `PreviousValue::MustExistAndMatch` is what gitoxide records for an update to
/// a ref that already existed; anything else means the ref was created, and the
/// rollback for that is a deletion.
fn undone_edits(
    outcome: &gix::remote::fetch::Outcome,
) -> Vec<(FullName, Option<gix::ObjectId>)> {
    let update_refs = match &outcome.status {
        Status::NoPackReceived { update_refs, .. } => update_refs,
        Status::Change { update_refs, .. } => update_refs,
    };
    update_refs
        .edits
        .iter()
        .map(|edit| {
            let previous = match &edit.change {
                Change::Update { expected: PreviousValue::MustExistAndMatch(Target::Object(id)), .. } => {
                    Some(*id)
                }
                _ => None,
            };
            (edit.name.clone(), previous)
        })
        .collect()
}

/// The first ref whose object this repository does not have — the thing
/// `rev-list --not --all` dies on, reported by the name it dies on.
///
/// Only direct refs are considered, and only their own targets. A symbolic ref
/// is followed (`refs/remotes/origin/HEAD` resolves through to a branch) and one
/// that resolves to nothing is skipped entirely, because `for_each_ref()` never
/// hands such a ref to `--all` in the first place.
fn unresolvable_local_ref(repo: &gix::Repository) -> Option<String> {
    use gix::objs::Exists as _;
    let platform = repo.references().ok()?;
    for reference in platform.all().ok()?.filter_map(Result::ok) {
        let name = reference.name().as_bstr().to_string();
        let Some(id) = reference.try_id() else { continue };
        if !repo.objects.exists(&id) {
            return Some(name);
        }
    }
    None
}

/// The two oid arrays `check_for_new_submodule_commits()` fills, and the only
/// input `--recurse-submodules=on-demand` needs from the fetch itself.
///
/// `before` is every ref the repository held before any of them moved; `after`
/// is the id each fetched ref arrived at. The set of commits this fetch
/// introduced is `after --not before`, which is exactly the rev-list
/// `calculate_changed_submodule_paths()` builds:
///
/// ```c
/// strvec_push(&argv, "--"); /* argv[0] program name */
/// oid_array_for_each_unique(&ref_tips_after_fetch, append_oid_to_argv, &argv);
/// strvec_push(&argv, "--not");
/// oid_array_for_each_unique(&ref_tips_before_fetch, append_oid_to_argv, &argv);
/// ```
///
/// (submodule.c.)
#[derive(Default)]
struct SubmoduleTips {
    before: Vec<gix::ObjectId>,
    after: Vec<gix::ObjectId>,
    initialized: bool,
}

impl SubmoduleTips {
    /// `refs_for_each_ref(..., append_oid_to_array, &ref_tips_before_fetch)`,
    /// taken once per command however many remotes it fans out over — the flag
    /// git keeps for the same reason.
    fn snapshot_before(&mut self, repo: &gix::Repository) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        let Ok(platform) = repo.references() else { return };
        let Ok(iter) = platform.all() else { return };
        for reference in iter.filter_map(Result::ok) {
            if let Some(id) = reference.try_id() {
                self.before.push(id.detach());
            }
        }
    }
}

/// The submodules this fetch brought new commits for — git's
/// `changed_submodule_names`, and the whole of what separates `on-demand` from
/// `yes`.
///
/// ```c
/// static void calculate_changed_submodule_paths(struct repository *r,
///                 struct string_list *changed_submodule_names)
/// {
///         [...]
///         /* No need to check if there are no submodules configured */
///         if (!submodule_from_path(r, NULL, NULL))
///                 return;
///         [...]
///         collect_changed_submodules(r, changed_submodule_names, &argv);
///
///         for_each_string_list_item(name, changed_submodule_names) {
///                 struct oid_array *commits = name->util;
///                 [...]
///                 if (submodule_has_commits(r, path, null_oid(the_hash_algo), commits)) {
///                         [...]
///                 }
///         }
/// ```
///
/// (submodule.c.) Three steps, in this order, and the first is why a repository
/// with no `.gitmodules` entry at all never walks anything:
///
///   1. **No submodule configured — return.** This is the whole of the answer
///      for `git pull --recurse-submodules=on-demand` in a repository that has
///      none: nothing is changed, so nothing recurses, and the pull is an
///      ordinary one.
///   2. **Walk `after --not before` and collect the gitlinks each new commit
///      changed**, keyed by the submodule's *name* (`collect_changed_submodules_cb`
///      records `submodule->name`, which is what `fetch_task_create()` looks up).
///      A commit is diffed against its parents, so a gitlink that did not move is
///      not a change; a root commit is diffed against the empty tree, which is
///      what `diff_tree_combined_merge()` does with no parent.
///   3. **Drop the ones the submodule already has** (`submodule_has_commits`).
///      A superproject commit that names a gitlink the submodule's object store
///      already holds needs no fetch to resolve it.
fn changed_submodule_names(
    repo: &gix::Repository,
    tips: &SubmoduleTips,
) -> Result<std::collections::BTreeSet<String>> {
    let mut changed = std::collections::BTreeSet::new();
    if tips.after.is_empty() {
        return Ok(changed);
    }
    // Step 1: `if (!submodule_from_path(r, NULL, NULL)) return;`
    let Some(modules) = repo.submodules()? else {
        return Ok(changed);
    };
    if modules.count() == 0 {
        return Ok(changed);
    }

    // Step 2: the rev-list, and a gitlink diff per commit it yields.
    let candidates = collect_changed_submodules(repo, &tips.after, &tips.before)?;

    // Step 3: `submodule_has_commits()` — a submodule that already holds every
    // commit the superproject now names has nothing to fetch.
    for (name, entries) in candidates {
        let path = entries[0].0.clone();
        let has_all = submodule_has_commits(repo, path.as_bstr(), entries.iter().map(|(_, id)| *id));
        if !has_all {
            changed.insert(name);
        }
    }
    Ok(changed)
}

/// `collect_changed_submodules()` (submodule.c:886-929): the gitlinks the commits of
/// `after --not before` set, with the path each was found at, by submodule name.
///
/// `diff_tree_combined_merge()` shows a merge only the paths that differ from every
/// parent, and a root commit everything it holds. A path `.gitmodules` does not name is
/// its own name while a repository is checked out there (`default_name_or_path()`,
/// submodule.c:775-783), unless another submodule has that name (:857-866).
pub(super) fn collect_changed_submodules(
    repo: &gix::Repository,
    after: &[gix::ObjectId],
    before: &[gix::ObjectId],
) -> Result<std::collections::BTreeMap<String, Vec<(BString, gix::ObjectId)>>> {
    let mut name_of_path: std::collections::HashMap<BString, String> = Default::default();
    for sm in repo.submodules()?.into_iter().flatten() {
        name_of_path.insert(sm.path()?.as_bstr().to_owned(), sm.name().to_string());
    }
    let mut changed: std::collections::BTreeMap<String, Vec<(BString, gix::ObjectId)>> = Default::default();
    let walk = repo
        .rev_walk(after.iter().copied())
        .with_hidden(before.iter().copied())
        .all()?;
    for info in walk {
        let Ok(info) = info else { continue };
        let Ok(commit) = repo.find_commit(info.id) else { continue };
        let Ok(new_tree) = commit.tree() else { continue };
        let parents: Vec<gix::ObjectId> = commit.parent_ids().map(|id| id.detach()).collect();
        let old_trees = match parents.is_empty() {
            true => vec![repo.empty_tree()],
            false => parents
                .iter()
                .filter_map(|id| repo.find_commit(*id).ok()?.tree().ok())
                .collect(),
        };
        let mut set: Option<std::collections::BTreeMap<BString, gix::ObjectId>> = None;
        for old_tree in old_trees {
            let mut links = std::collections::BTreeMap::new();
            let mut platform = old_tree.changes()?;
            // A rename is two entries to git, whose walk runs without `-M`.
            platform.options(|opts| {
                opts.track_rewrites(None);
            });
            platform.for_each_to_obtain_tree(&new_tree, |change| {
                links.extend(gitlink_change(&change));
                Ok::<_, std::convert::Infallible>(std::ops::ControlFlow::Continue(()))
            })?;
            set = Some(match set {
                None => links,
                Some(so_far) => so_far.into_iter().filter(|(path, _)| links.contains_key(path)).collect(),
            });
        }
        for (path, id) in set.unwrap_or_default() {
            let name = match name_of_path.get(&path) {
                Some(name) => name.clone(),
                None => {
                    let name = path.to_string();
                    let populated = repo
                        .workdir()
                        .is_some_and(|top| gix::open(top.join(gix::path::from_bstr(path.as_bstr()).as_ref())).is_ok());
                    if !populated {
                        continue;
                    }
                    if name_of_path.values().any(|taken| *taken == name) {
                        crate::fatal::write_report(
                            "warning: ",
                            &format!(
                                "Submodule in commit {} at path: '{name}' collides with a submodule named the same. Skipping it.",
                                info.id
                            ),
                        );
                        continue;
                    }
                    name
                }
            };
            changed.entry(name).or_default().push((path, id));
        }
    }
    Ok(changed)
}

/// The gitlink half of one tree diff: the path and the id it now points at, or
/// `None` for every other kind of entry.
///
/// `collect_changed_submodules_cb()` reads `S_ISGITLINK(p->two->mode)` and takes
/// `p->two->oid`, so a gitlink that was *removed* contributes nothing — there is
/// no new commit to go and fetch.
fn gitlink_change(
    change: &gix::object::tree::diff::Change<'_, '_, '_>,
) -> Option<(BString, gix::ObjectId)> {
    use gix::object::tree::diff::Change as C;
    let (location, entry_mode, id) = match change {
        C::Addition { location, entry_mode, id, .. } => (location, entry_mode, id),
        C::Modification { location, entry_mode, id, .. } => (location, entry_mode, id),
        C::Rewrite { location, entry_mode, id, .. } => (location, entry_mode, id),
        C::Deletion { .. } => return None,
    };
    entry_mode
        .is_commit()
        .then(|| ((*location).to_owned(), id.detach()))
}

/// `submodule_has_commits()`: true when the submodule at `path` is open-able and
/// its object store already holds every one of `commits`.
///
/// git additionally re-checks reachability with a `rev-list --not --all`, which
/// only matters for a submodule whose objects exist but are unreferenced; a
/// present object is the part that decides whether a fetch would find anything
/// new, and it is the part modelled here. A submodule that cannot be opened at
/// all — never cloned — has nothing, so the answer is `false` and it counts as
/// changed, which is what git's `!repo_submodule_init()` arm returns too.
fn submodule_has_commits(
    repo: &gix::Repository,
    path: &BStr,
    commits: impl IntoIterator<Item = gix::ObjectId>,
) -> bool {
    let Some(work_dir) = repo.workdir() else {
        return false;
    };
    let Ok(sub) = gix::open(work_dir.join(gix::path::from_bstr(path).as_ref())) else {
        return false;
    };
    use gix::objs::Exists as _;
    commits.into_iter().all(|id| sub.objects.exists(&id))
}

/// `--recurse-submodules[=yes]`: run this binary's own `fetch` inside every
/// populated submodule, `--jobs` at a time.
///
/// git fetches in submodules with the superproject's flags; only the ones that
/// make sense below the top level are forwarded here (verbosity, prune, tags and
/// the recursion itself), since the superproject's refspecs and remote names do
/// not apply to a submodule. Returns `true` if any submodule fetch failed.
fn fetch_submodules(
    repo: &gix::Repository,
    opts: &FetchOpts,
    selected: Option<&std::collections::BTreeSet<String>>,
) -> Result<bool> {
    let Some(modules) = repo.submodules()? else {
        return Ok(false);
    };
    // Each entry is the submodule's path as the index records it, which is what the
    // announcement names, and the working directory the child fetch runs in.
    let mut dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    for sm in modules {
        if !sm.is_active().unwrap_or(false) {
            continue;
        }
        // `on-demand`'s gate: `if (!task->sub || !string_list_lookup(
        // &spf->changed_submodule_names, task->sub->name)) goto cleanup;`
        // (`fetch_task_create()`, submodule.c). The lookup is by the submodule's
        // *name*, not its path — the two differ whenever `.gitmodules` names a
        // section differently from the directory it points at.
        if selected.is_some_and(|names| !names.contains(sm.name().to_string().as_str())) {
            continue;
        }
        // An unpopulated submodule has no repository to fetch into; git skips it
        // (`fetch_task_create()` returns a task without a `repo`, submodule.c:1556).
        if matches!(sm.open(), Ok(Some(_))) {
            if let Ok(dir) = sm.work_dir() {
                dirs.push((sm.path()?.to_string(), dir));
            }
        }
    }
    if dirs.is_empty() {
        return Ok(false);
    }

    let exe = crate::hosted::git_exe()?;
    // `task->default_argv` is the *string* git hands the child — `"yes"` under
    // `--recurse-submodules`, `"on-demand"` under `--recurse-submodules=on-demand`
    // — so the recursion keeps its mode all the way down.
    let mode = match opts.recurse {
        Recurse::OnDemand => "--recurse-submodules=on-demand",
        _ => "--recurse-submodules",
    };
    let mut forwarded: Vec<String> = vec!["fetch".into(), mode.into()];
    if opts.quiet {
        forwarded.push("--quiet".into());
    }
    if opts.verbose {
        forwarded.push("--verbose".into());
    }
    if opts.prune == Some(true) {
        forwarded.push("--prune".into());
    }
    if matches!(opts.tags, Some(Tags::All)) {
        forwarded.push("--tags".into());
    }
    if matches!(opts.tags, Some(Tags::None)) {
        forwarded.push("--no-tags".into());
    }
    forwarded.push(format!("--jobs={}", opts.jobs));
    // `add_options_to_argv()` forwards the address family into the submodule fetch too.
    match opts.address_family {
        Some(gix::protocol::transport::AddressFamily::V4) => forwarded.push("--ipv4".into()),
        Some(gix::protocol::transport::AddressFamily::V6) => forwarded.push("--ipv6".into()),
        None => {}
    }

    let failed = AtomicBool::new(false);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = opts.jobs.min(dirs.len()).max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (next, failed, dirs, exe, forwarded) =
                (&next, &failed, &dirs, &exe, &forwarded);
            let (quiet, prefix) = (opts.quiet, opts.submodule_prefix.as_str());
            scope.spawn(move || loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((path, dir)) = dirs.get(i) else { break };
                // ```c
                // if (!spf->quiet)
                //         strbuf_addf(err, _("Fetching submodule %s%s\n"),
                //                     spf->prefix, ce->name);
                // ```
                //
                // (`get_fetch_task_from_index()`, submodule.c:1582-1584.) It goes to stderr
                // as the task starts, and names the submodule by its full path from the
                // top-level superproject.
                if !quiet {
                    eprintln!("Fetching submodule {prefix}{path}");
                }
                let status = std::process::Command::new(exe)
                    .arg("-C")
                    .arg(dir)
                    .args(forwarded)
                    .arg(format!("--submodule-prefix={prefix}{path}/"))
                    .status();
                if !status.map(|s| s.success()).unwrap_or(false) {
                    failed.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });
    Ok(failed.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `From <url>` line drops the userinfo, keeps the scheme, and loses the
    /// trailing `.git` — every row measured against stock git 2.55.0 rather than
    /// inferred, because the scp-like and URL spellings delimit the authority
    /// differently and only the measurement says where the `@` stops counting.
    #[test]
    fn the_from_line_url_drops_userinfo_and_keeps_the_scheme() {
        for (raw, want) in [
            // Measured: `git fetch` over each of these against a real remote.
            ("git@github.com:owner/repo.git", "github.com:owner/repo"),
            ("ssh://git@github.com/owner/repo.git", "ssh://github.com/owner/repo"),
            ("https://github.com/owner/repo.git", "https://github.com/owner/repo"),
            // A password is userinfo too, and must not reach the terminal.
            ("https://user:pw@example.com/x.git", "https://example.com/x"),
            // No userinfo: unchanged apart from the suffix rules.
            ("https://example.com/x/", "https://example.com/x"),
            ("/srv/local/repo.git", "/srv/local/repo"),
            // `.git` needs more than one character ahead of it to be a suffix.
            ("x.git", "x.git"),
            // An `@` in the PATH is not userinfo: the authority ended at the
            // first `:` (scp-like) or `/` (URL), so the path keeps its component.
            ("host:mail@archive", "host:mail@archive"),
            ("https://example.com/mail@archive", "https://example.com/mail@archive"),
        ] {
            assert_eq!(display_url(raw), want, "{raw}");
        }
    }

    /// git's prefetch filter moves the destination under `refs/prefetch/`,
    /// forces it, and drops the tag refspec entirely.
    #[test]
    fn prefetch_rewrites_destinations_and_drops_tags() {
        assert_eq!(
            prefetch_spec(BStr::new("+refs/heads/*:refs/remotes/origin/*"))
                .unwrap()
                .to_string(),
            "+refs/heads/*:refs/prefetch/remotes/origin/*"
        );
        assert_eq!(
            prefetch_spec(BStr::new("refs/heads/main:refs/heads/main"))
                .unwrap()
                .to_string(),
            "+refs/heads/main:refs/prefetch/heads/main"
        );
        assert!(prefetch_spec(BStr::new("refs/tags/*:refs/tags/*")).is_none());
        assert!(prefetch_spec(BStr::new("refs/heads/main")).is_none());
    }

    /// The compact `fetch.output` layout substitutes `*` for whichever of the
    /// two names is contained in the other.
    #[test]
    fn compact_substitutes_the_contained_name() {
        assert_eq!(
            compact("main", "origin/main"),
            ("main".to_string(), "origin/*".to_string())
        );
        assert_eq!(
            compact("origin/main", "main"),
            ("origin/*".to_string(), "main".to_string())
        );
        assert_eq!(
            compact("main", "other"),
            ("main".to_string(), "other".to_string())
        );
    }

    /// The FETCH_HEAD row is `<oid> TAB <not-for-merge|> TAB <kind> '<what>' of <url>`.
    #[test]
    fn fetch_head_rows_match_gits_layout() {
        let id = gix::ObjectId::null(gix::hash::Kind::Sha1);
        assert_eq!(
            fetch_head_note(id, true, "refs/heads/main", "/tmp/o"),
            format!("{}\t\tbranch 'main' of /tmp/o", id.to_hex())
        );
        assert_eq!(
            fetch_head_note(id, false, "refs/tags/v1", "/tmp/o"),
            format!("{}\tnot-for-merge\ttag 'v1' of /tmp/o", id.to_hex())
        );
        assert_eq!(
            fetch_head_note(id, false, "HEAD", "/tmp/o"),
            format!("{}\tnot-for-merge\t/tmp/o", id.to_hex())
        );
    }
}

/// `fetch.fsckObjects`: run the object-content message layer over everything the
/// fetch delivered, at the severities `fetch.fsck.<msg-id>` selects.
///
/// git does this inside the `index-pack --strict<list>` child `fetch_pack()`
/// starts (`fetch-pack.c:1061`), so the message text is `index-pack`'s spelling —
/// it names the object, not its type — and a failure kills the fetch before a
/// single ref moves. The child dies before renaming its temporary into
/// `objects/pack`, so nothing of the pack survives; gitoxide has already written
/// the pack by the time we get here, so it is removed on the way out. Confirmed
/// against git 2.55.0: a fetch that fails this check leaves an empty
/// `for-each-ref` and no `.pack`/`.idx` behind.
///
/// The two-phase structure and its two `die()`s are `index-pack`'s: the
/// per-object pass says `fsck error in packed object`, `fsck_finish()` says
/// `fsck error in pack objects`, and git dies at the first of the two it reaches.
/// See [`super::receive_pack`] for the same shape on the push side, including why
/// a `.gitmodules` blob's position in the pack decides which pass lints it.
///
/// `check_objects` runs where `index-pack` calls `check_objects()`
/// (builtin/index-pack.c:2089-2090): after the per-object pass, which dies
/// before reaching it, and ahead of `fsck_finish()` (builtin/index-pack.c:2115).
pub(super) fn fsck_fetched(
    repo: &gix::Repository,
    bundle: &gix::odb::pack::bundle::write::Outcome,
    msgs: &super::fsck::MsgConfig,
    check_objects: impl FnOnce() -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    use super::fsck::{big_file_threshold, check_blob, check_object, Severity};

    let discard = || {
        for path in [bundle.data_path.clone(), bundle.index_path.clone(), bundle.keep_path.clone()] {
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
        }
    };

    // `--strict=<list>`'s own `die()`s: the demote rule and an unreadable
    // skip list are both reached inside the child, not while `fetch` read its
    // configuration. See `MsgConfig::deferred_fatal`.
    if let Some(text) = &msgs.deferred_fatal {
        discard();
        return Err(text.clone());
    }

    let (Some(index_path), Some(_)) = (&bundle.index_path, &bundle.data_path) else {
        return Ok(());
    };
    let index = match gix::odb::pack::index::File::at(index_path, repo.object_hash()) {
        Ok(index) => index,
        Err(e) => {
            discard();
            return Err(e.to_string());
        }
    };
    // Pack order, not index order: which pass lints a named blob depends on
    // whether the naming tree came earlier *in the pack*.
    let mut entries: Vec<(u64, gix::ObjectId)> =
        index.iter().map(|e| (e.pack_offset, e.oid)).collect();
    entries.sort_unstable();

    let threshold = big_file_threshold(repo);
    let mut failed = false;
    let mut gitmodules: std::collections::HashSet<gix::ObjectId> = Default::default();
    let mut gitattributes: std::collections::HashSet<gix::ObjectId> = Default::default();
    let mut done: std::collections::HashSet<gix::ObjectId> = Default::default();
    let mut report = |finding: &super::fsck::Finding, id: &gix::ObjectId, failed: &mut bool| {
        match msgs.severity(finding, id) {
            Severity::Ignore => {}
            Severity::Info | Severity::Warn => {
                eprintln!("warning: object {id}: {}: {}", finding.msg.id, finding.text);
            }
            Severity::Error | Severity::Fatal => {
                eprintln!("error: object {id}: {}: {}", finding.msg.id, finding.text);
                *failed = true;
            }
        }
    };

    // `parse_pack_objects()`'s delay list (`builtin/index-pack.c:1279`): a blob
    // over `core.bigFileThreshold` is inflated into a fixed scratch buffer and
    // handed to `fsck_object()` as `NULL` only after the whole pack has been read
    // (`builtin/index-pack.c:1308`), so it is checked against the complete
    // `gitmodules_found` set no matter where it sat in the pack. That null buffer
    // is the only thing that ever reports `gitmodulesLarge`.
    let mut delayed: Vec<gix::ObjectId> = Vec::new();
    for (_, id) in &entries {
        let Ok(object) = repo.find_object(*id) else { continue };
        if object.kind == gix::object::Kind::Blob {
            if object.data.len() as u64 > threshold {
                delayed.push(*id);
                continue;
            }
            let as_modules = gitmodules.contains(id);
            let as_attrs = gitattributes.contains(id);
            if as_modules || as_attrs {
                done.insert(*id);
                for finding in check_blob(Some(&object.data), as_modules, as_attrs) {
                    report(&finding, id, &mut failed);
                }
            }
            continue;
        }
        let checked = check_object(object.kind, &object.data, true, repo.object_hash().len_in_hex());
        for line in &checked.raw {
            eprintln!("{line}");
        }
        gitmodules.extend(checked.gitmodules);
        gitattributes.extend(checked.gitattributes);
        for finding in &checked.findings {
            report(finding, id, &mut failed);
        }
    }
    for id in &delayed {
        let as_modules = gitmodules.contains(id);
        let as_attrs = gitattributes.contains(id);
        if !as_modules && !as_attrs {
            continue;
        }
        done.insert(*id);
        for finding in check_blob(None, as_modules, as_attrs) {
            report(&finding, id, &mut failed);
        }
    }

    // `fsck_finish()`: every blob the trees named that the per-object pass did
    // not already lint, whether or not the pack carried it.
    let failed_before_finish = failed;
    if !failed {
        // The child dies inside `check_objects()`, so nothing of the pack survives.
        if let Err(message) = check_objects() {
            discard();
            return Err(message);
        }
    }
    let mut queue: Vec<gix::ObjectId> = entries
        .iter()
        .map(|(_, id)| *id)
        .filter(|id| !done.contains(id))
        .filter(|id| gitmodules.contains(id) || gitattributes.contains(id))
        .collect();
    let mut rest: Vec<gix::ObjectId> = gitmodules
        .union(&gitattributes)
        .copied()
        .filter(|id| !done.contains(id) && !queue.contains(id))
        .collect();
    rest.sort();
    queue.append(&mut rest);

    for id in queue {
        let as_modules = gitmodules.contains(&id);
        let as_attrs = gitattributes.contains(&id);
        // `fsck_blobs()` reads the whole object (`fsck.c:1337`), so no blob is
        // streamed here; it reports an unreadable or non-blob object once per
        // sweep that named it.
        let (missing, non_blob) = match repo.find_object(id) {
            Ok(object) if object.kind == gix::object::Kind::Blob => {
                for finding in check_blob(Some(&object.data), as_modules, as_attrs) {
                    report(&finding, &id, &mut failed);
                }
                continue;
            }
            Ok(_) => (false, true),
            Err(_) => (true, false),
        };
        for (present, missing_msg, blob_msg, label) in [
            (
                as_modules,
                &super::fsck::GITMODULES_MISSING,
                &super::fsck::GITMODULES_BLOB,
                ".gitmodules",
            ),
            (
                as_attrs,
                &super::fsck::GITATTRIBUTES_MISSING,
                &super::fsck::GITATTRIBUTES_BLOB,
                ".gitattributes",
            ),
        ] {
            if !present {
                continue;
            }
            let finding = if missing {
                super::fsck::Finding { msg: missing_msg, text: format!("unable to read {label} blob") }
            } else {
                debug_assert!(non_blob);
                super::fsck::Finding { msg: blob_msg, text: format!("non-blob found at {label}") }
            };
            report(&finding, &id, &mut failed);
        }
    }

    if failed {
        discard();
        return Err(if failed_before_finish {
            "fsck error in packed object".into()
        } else {
            "fsck error in pack objects".into()
        });
    }
    Ok(())
}

/// `fetch_pack_fsck_objects()` (`fetch-pack.c:2158`): `fetch.fsckObjects` first,
/// `transfer.fsckObjects` as the fallback, off when neither is set.
pub(super) fn fetch_pack_fsck_objects(repo: &gix::Repository) -> bool {
    let snapshot = repo.config_snapshot();
    snapshot
        .boolean("fetch.fsckObjects")
        .or_else(|| snapshot.boolean("transfer.fsckObjects"))
        .unwrap_or(false)
}

/// `repack_local_links()` (builtin/index-pack.c:1814-1884), which `index-pack --promisor` ends
/// with: what the received objects link to (:826-881) and only a pack that is not a promisor's
/// holds is packed once more beside an empty `.promisor`, so that a later `gc`, which takes
/// whatever a promisor object links to for promised, does not drop the only copy.
fn repack_local_links(repo: &gix::Repository, bundle: &gix::odb::pack::bundle::write::Outcome) -> Result<()> {
    use super::pack_objects::{PackInventory, PackScan};
    use gix::object::Kind;
    use gix::odb::pack::index::File as Index;
    use std::io::Write as _;

    let Some(index_path) = &bundle.index_path else { return Ok(()) };
    let index = Index::at(index_path, repo.object_hash())?;
    let mut entries: Vec<(u64, gix::ObjectId)> = index
        .iter()
        .map(|entry| (entry.pack_offset, entry.oid))
        .filter(|(_, id)| !bundle.thin_pack_bases.contains(id))
        .collect();
    entries.sort_unstable();
    // `commit->parents` as the new shallow file leaves it: a commit at the boundary has none.
    let boundary = repo.shallow_commits()?;
    let at_boundary = |id: &gix::ObjectId| boundary.as_ref().is_some_and(|commits| commits.contains(id));
    let mut links: Vec<gix::ObjectId> = Vec::new();
    for (_, id) in entries {
        let Ok(object) = repo.find_object(id) else { continue };
        match object.kind {
            Kind::Tree => links.extend(
                gix::objs::TreeRefIter::from_bytes(&object.data, repo.object_hash())
                    .map_while(std::result::Result::ok)
                    .filter(|entry| entry.mode.is_tree())
                    .map(|entry| entry.oid.to_owned()),
            ),
            Kind::Commit => {
                let Ok(info) = gix::objs::commit::walk::WalkInfo::from_bytes(&object.data, id.kind()) else {
                    continue;
                };
                links.push(info.tree);
                if !at_boundary(&id) {
                    links.extend(info.parents);
                }
            }
            Kind::Tag => links.extend(object.into_tag().decode().map(|tag| tag.target()).ok()),
            Kind::Blob => {}
        }
    }

    let pack_dir = repo.objects.store_ref().path().join("pack");
    // The packs the lookup knows are the ones from before this one. Only an object none of
    // them and no loose file has sends it back to the directory, where it finds the new
    // pack, a promisor's.
    let inventory = PackInventory::load(repo, &PackScan::default());
    let own_name = index_path.with_extension("pack");
    let own_name = own_name.file_name().map(|name| name.to_string_lossy().into_owned());
    let loose = |id: &gix::ObjectId| {
        let hex = id.to_string();
        repo.objects.store_ref().path().join(&hex[..2]).join(&hex[2..]).is_file()
    };
    let is_local = |id: &gix::ObjectId| {
        match inventory.containing(id).find(|pack| Some(&pack.basename) != own_name.as_ref()) {
            Some(pack) => !pack.promisor,
            // Missing altogether: taken for a promisor object.
            None => loose(id),
        }
    };
    let local: Vec<gix::ObjectId> = crate::oidhash::oidset_init_order(&links).into_iter().filter(is_local).collect();
    if local.is_empty() {
        return Ok(());
    }

    let mut child = std::process::Command::new(crate::hosted::git_exe()?)
        .args(["pack-objects", "--exclude-promisor-objects-best-effort"])
        .arg(pack_dir.join("pack"))
        .env("GIT_DIR", repo.git_dir())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|_| crate::fatal::die("could not start pack-objects to repack local links"))?;
    let names: String = local.iter().map(|id| format!("{id}\n")).collect();
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(names.as_bytes())
        .map_err(|_| crate::fatal::die("failed to feed local object to pack-objects"))?;
    let output = child.wait_with_output()?;
    for name in output.stdout.lines() {
        if gix::ObjectId::from_hex(name).is_err() {
            crate::git_fatal!("index-pack: Expecting full hex object ID lines only from pack-objects.");
        }
        let path = pack_dir.join(format!("pack-{}.promisor", name.to_str_lossy()));
        // `odb_pack_keep()` (packfile.c): created empty, and left alone when it is there.
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).ok();
    }
    if !output.status.success() {
        crate::git_fatal!("could not finish pack-objects to repack local links");
    }
    Ok(())
}

/// What `index-pack` leaves beside a pack it keeps: the pack and its index read-only, and the
/// reverse index `pack.writeReverseIndex` asks for (default on). gitoxide writes the pack and the
/// index with the creating process's umask and no `.rev`, so a pack that survives the fetch (a
/// `--keep`, or one at or over `fetch.unpackLimit`) is brought to git's state here. A pack that
/// [`explode_small_pack`] took apart is gone and skipped.
pub(crate) fn finish_kept_pack(repo: &gix::Repository, bundle: &gix::odb::pack::bundle::write::Outcome) {
    use std::os::unix::fs::PermissionsExt;
    let (Some(index_path), Some(data_path)) = (&bundle.index_path, &bundle.data_path) else {
        return;
    };
    if !data_path.exists() {
        return;
    }
    if repo.config_snapshot().boolean("pack.writeReverseIndex").unwrap_or(true) {
        if let Some(pack_dir) = data_path.parent() {
            super::index_pack::write_missing_rev_indexes(pack_dir, repo.object_hash());
        }
    }
    for path in [data_path, index_path] {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444));
    }
}

/// `fetch_pack()`'s `unpack-objects` path: a pack carrying fewer objects than
/// `fetch.unpackLimit` (falling back to `transfer.unpackLimit`, then git's 100) is
/// exploded into loose objects and dropped, because indexing a tiny pack costs more
/// than the objects are worth.
///
/// gitoxide always indexes, so the pack is written first and taken apart here; the
/// object database ends up holding what git's would.
fn explode_small_pack(
    repo: &gix::Repository,
    bundle: &gix::odb::pack::bundle::write::Outcome,
) -> Result<()> {
    // `0` reads no header, which leaves `do_keep` at `args->keep_pack`, so `unpack-objects` takes every
    // pack (fetch-pack.c:991-998, :1007).
    let limit = super::fetch_progress::unpack_limit(repo);
    if limit != 0 && u64::from(bundle.index.num_objects) >= limit {
        return Ok(());
    }
    let (Some(index_path), Some(data_path)) = (&bundle.index_path, &bundle.data_path) else {
        return Ok(());
    };

    // `unpack-objects` writes each object through `write_object_file()`, which
    // returns early for one the repository already has —
    // `freshen_packed_object() || freshen_loose_object()` (object-file.c). A
    // `--refetch` receives objects this repository holds in its existing packs,
    // and git leaves only the new ones loose. "Already has" is a question about
    // the pre-fetch object set, so the pack is moved out of `objects/pack` before
    // a fresh handle is opened to answer it; the vendored loose writer itself
    // persists unconditionally.
    let scratch = super::fetch_pack::Scratch::new(repo)?;
    let scratch_index = scratch.path.join("pack.idx");
    let scratch_data = scratch.path.join("pack.pack");
    std::fs::rename(data_path, &scratch_data)?;
    std::fs::rename(index_path, &scratch_index)?;
    // The `.keep` file guards the pack until its refs point at it; with the objects
    // loose there is nothing left to guard.
    for path in [bundle.keep_path.clone(), Some(data_path.with_extension("rev"))]
        .into_iter()
        .flatten()
    {
        let _ = std::fs::remove_file(path);
    }
    let before = gix::open(repo.git_dir())?;

    use gix::objs::Write as _;
    use gix::odb::pack::Find as _;
    let pack = gix::odb::pack::Bundle::at(&scratch_index, repo.object_hash())?;
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut inflate = gix::zlib::Inflate::default();
    let mut cache = gix::odb::pack::cache::Never;
    for idx in 0..pack.index.num_objects() {
        let id = pack.index.oid_at_index(idx).to_owned();
        if before.objects.contains(&id) {
            continue;
        }
        let (object, _) = pack.get_object_by_index(idx, &mut buf, &mut inflate, &mut cache)?;
        before
            .objects
            .write_buf_with_known_id(object.kind, object.data, id)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    Ok(())
}

/// `partial_clone_register()` (list-objects-filter-options.c:339-377): make `remote` this
/// repository's promisor remote, recording the filter it was asked for.
///
/// ```c
/// if ((promisor_remote = promisor_remote_find(remote))) {
///         if (promisor_remote->partial_clone_filter)
///                 return;
/// } else {
///         if (upgrade_repository_format(1) < 0)
///                 die(_("unable to upgrade repository format to support partial clone"));
///         cfg_name = xstrfmt("remote.%s.promisor", remote);
///         git_config_set(cfg_name, "true");
///         free(cfg_name);
/// }
/// filter_name = xstrfmt("remote.%s.partialclonefilter", remote);
/// git_config_set(filter_name, expand_list_objects_filter_spec(filter_options));
/// ```
///
/// The two halves are separate on purpose: a remote that is already a promisor *and* already
/// carries a filter is left entirely alone, while one that is a promisor without a filter has
/// the filter written and its `core.repositoryformatversion` left where it is.
///
/// `spec` arrives already expanded — [`gix::protocol::fetch::filter::Filter::as_str()`] is
/// `expand_list_objects_filter_spec()`, so `blob:limit=1k` is recorded as `blob:limit=1024`.
fn partial_clone_register(repo: &gix::Repository, remote: &str, spec: &str) -> Result<()> {
    let known = gix::promisor::remotes(repo).into_iter().find(|r| r.name == remote);
    if known.as_ref().is_some_and(|r| r.filter.is_some()) {
        return Ok(());
    }

    let path = repo.common_dir().join("config");
    let mut file = gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let sub = BStr::new(remote.as_bytes());
    if known.is_none() {
        // `upgrade_repository_format(1)`: the version is bumped and no `[extensions]` section
        // is added, which is what a `--filter` clone leaves behind too (clone.rs records the
        // same pair).
        file.set_raw_value_by("core", None, "repositoryformatversion", "1")
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        file.set_raw_value_by("remote", Some(sub), "promisor", "true")
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    file.set_raw_value_by("remote", Some(sub), "partialclonefilter", spec)
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    // Atomic, like every other config write here: a sibling temp file renamed over the
    // target, so a crash never leaves a half-written config behind.
    let bytes = file.to_bstring();
    let tmp = path.with_extension("zvcs-tmp");
    {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// `fetch_one_setup_partial()` (builtin/fetch.c): the filter this fetch actually
/// sends, which is not always the one the command line named.
///
/// ```c
/// if (filter_options->no_filter)
///         return;
/// if (!repo_has_promisor_remote(the_repository) && !filter_options->choice)
///         return;
/// if (filter_options->choice) {
///         partial_clone_register(remote->name, filter_options);
///         return;
/// }
/// if (!filter_options->choice)
///         partial_clone_get_default_filter_spec(filter_options, remote->name);
/// ```
///
/// The inheriting arm is the one that matters to an ordinary `git fetch` in a
/// partial clone: with no `--filter` on the command line it still fetches
/// *filtered*, using `remote.<name>.partialclonefilter`, so the fetch does not
/// quietly undo the clone by dragging back every blob the filter skipped. A
/// `--refetch` in such a repository is exactly that case — git re-sends the
/// wants without negotiation but keeps the filter, and this port was sending an
/// unfiltered request and writing every skipped blob into the object store.
///
/// `partial_clone_register()` — the config write that turns an ordinary
/// repository into a partial clone the first time `--filter` is given — is not
/// performed here; this function only decides what goes on the wire.
fn partial_fetch_filter(
    repo: &gix::Repository,
    remote_name: Option<&str>,
    opts: &FetchOpts,
) -> Option<gix::protocol::fetch::filter::Filter> {
    if opts.no_filter {
        return None;
    }
    if let Some(filter) = opts.filter.clone() {
        return Some(filter);
    }
    let name = remote_name?;
    // `repo_has_promisor_remote()`: only a remote the repository already treats
    // as a promisor hands a default down.
    let promisor = gix::promisor::remotes(repo).into_iter().find(|r| r.name == name)?;
    promisor
        .filter
        .as_deref()
        .and_then(|spec| gix::protocol::fetch::filter::Filter::from_spec_or_auto(spec).ok())
}
