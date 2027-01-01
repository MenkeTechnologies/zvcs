use anyhow::{bail, Result};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gix::bstr::{BStr, ByteSlice};
use gix::hash::ObjectId;
use gix::prelude::ObjectIdExt;
use gix::refs::FullName;
use crate::refstore::StateRef;
use super::{Arg, LongOpt};

/// `git worktree` — inspect and lock the working trees attached to a repository.
///
/// Ported sub-commands (stdout, stderr and exit codes match stock git):
///   * `git worktree list`                      → aligned human-readable listing
///   * `git worktree list -v|--verbose`         → lock/prune reasons on indented lines
///   * `git worktree list --porcelain`          → machine-readable records
///   * `git worktree list --porcelain -z`       → same, NUL-terminated
///   * `git worktree list --expire <date>`      → narrow the `prunable` window
///   * `git worktree lock [--reason <s>] <wt>`  → create `worktrees/<id>/locked`
///   * `git worktree unlock <wt>`               → remove it
///   * `git worktree add <path> [<commit-ish>]` → a linked worktree, checked out
///   * `git worktree remove [-f] <wt>`          → the checkout, then its admin directory
///   * `git worktree move <wt> <new-path>`      → rename it, relinking both halves
///
/// `git worktree` itself takes no options, so any dash-prefixed token ahead of
/// the subcommand is a usage error (exit 129) — `--foo` reports an unknown
/// option, `-x` an unknown switch, and `--` reports the missing subcommand.
///
/// The listing reproduces git's `get_worktrees()`: the main worktree first (its
/// path is `realpath(common_dir)` with a trailing `/.git` stripped), then the
/// linked worktrees read out of `<common-dir>/worktrees/*/gitdir`, sorted by
/// path. Abbreviated ids honour `core.abbrev` through gitoxide's disambiguating
/// `Id::shorten()`, and the two output columns are padded to the widest value,
/// exactly as `measure_widths()` does. `prunable` is annotated when the `gitdir`
/// file points at a `.git` entry that no longer exists, the worktree is not
/// locked, and its administrative `index` is no newer than the expiry threshold
/// — the only reason reachable from `list`, since git skips a worktree whose
/// `gitdir` file is missing or empty. `list` defaults that threshold to TIME_MAX,
/// so a missing checkout is prunable unless `--expire` narrows the window.
///
/// `remove` and `move` reproduce `remove_worktree()`/`move_worktree()`: the argument
/// is resolved through the same lookup `lock` uses, the main worktree is refused, and a
/// locked one needs `-f -f` for either. `add` and `move` also put their destination
/// through `check_candidate_path()`: a missing but registered path needs `-f` (`-f -f`
/// when locked), which deletes the stale registration first. Both refuse a worktree
/// holding a submodule (`validate_no_submodules()`; `remove --force` skips it). `remove` additionally runs
/// `check_clean_worktree()`'s question — does `status` have anything to say, tracked or
/// untracked? — and refuses without `--force`; it then deletes the checkout before the
/// administrative directory, so an interrupted removal leaves a prunable entry rather
/// than a live worktree with no bookkeeping.
///
/// `prune` and `repair` are ported: both are pure worktree-administrative
/// bookkeeping over `<common-dir>/worktrees/*`, needing no checkout. `prune`
/// reproduces `should_prune_worktree()` + `prune_dups()` and deletes stale
/// administrative directories; `repair` reproduces `repair_worktrees()` and
/// `repair_worktree_at_path()`, rewriting a worktree's `.git` gitfile and its
/// administrative `gitdir` when either drifts.
///
/// `add` reproduces `add_worktree()`: the administrative directory under
/// `worktrees/<id>` (`HEAD`, `commondir`, `gitdir`, `ORIG_HEAD`, `index`,
/// `logs/HEAD`, `refs/`; in a reftable repository the worktree's own `reftable/`
/// stack holding `HEAD` and `ORIG_HEAD` and their logs, beside the `HEAD` and
/// `refs/heads` stubs), the `<path>/.git` gitfile pointing back at it, and the
/// checkout itself. `-b`/`-B`, `--detach`, `-f`, `--[no-]checkout`, `-q` and
/// `--lock [--reason]` are honoured, as is the DWIM branch named after the path's
/// last component when no `<commit-ish>` is given. The messages keep git's
/// streams: `Preparing worktree (…)` on stderr before the branch-in-use check,
/// `HEAD is now at …` on stdout from the checkout — so `--no-checkout` prints
/// only the first.
///
/// `--track` / `--no-track` are the `OPT_PASSTHRU` git hands to the child
/// `git branch` (worktree.c:819-821, 946-947), so they are forwarded to
/// [`super::branch::worktree_tracking`] rather than reimplemented: `--track`
/// writes `branch.<n>.remote`/`.merge` and prints
/// `branch '<n>' set up to track '<u>'.` on stdout, `--no-track` suppresses the
/// auto-tracking `branch.autoSetupMerge` would otherwise do. The option carries
/// `PARSE_OPT_NOARG`, so `--track=direct` is `error: option \`track' takes no
/// value` and exit 129, not a mode selector. With nothing to create the passthru
/// has no child to reach, which is `--[no-]track can only be used if a new branch
/// is created` (128) — after the `Preparing worktree` line, and not for the DWIM
/// branch named after the path, which *is* a new branch.
///
/// `--guess-remote` (and `worktree.guessRemote`) reaches the one decision git gives
/// it, `dwim_branch()`'s remote guess for the branch named after the path; it can
/// neither move an explicit `<commit-ish>` nor apply once `-b` named the branch.
/// `--relative-paths` (and `worktree.useRelativePaths`) makes each side name the
/// other relatively. `--orphan` creates the unborn branch, with its option-conflict
/// checks in git's order — the `--track` pair first (worktree.c:839-841), so
/// `--orphan --track` reports `options '--orphan' and '--track' cannot be used
/// together`, naming `--track` whichever spelling was given.
///
/// git creates the `-b` branch by running `git branch` in the new worktree, so
/// an option-shaped name is refused by that child rather than by `worktree`
/// itself; [`super::branch::child_branch_option_rejection`] reproduces what the
/// child says and the status it fails with, which is what keeps
/// `git worktree add -b --zzbogus <path>` from creating a ref and a checkout
/// from a typo.
///
/// `move` and `remove` are ported, `check_clean_worktree()` included: both refuse a
/// linked worktree whose `git status --porcelain` is not empty unless `--force` is
/// given, and `move` rewrites the linking files on both sides
/// (`update_worktree_location()`), relative or absolute as `--[no-]relative-paths`
/// (default `worktree.useRelativePaths`) says at the time of the move.
///
/// A single documented deviation: `repair <nonexistent-path>` dies (exit 128) as
/// git does, but git's `strbuf_realpath()` names the deepest resolvable path
/// component in the `fatal: Invalid path '…'` line, whereas this port names the
/// whole argument. The errno text is identical; only the quoted path differs.
///
/// Paths are rendered as lossy UTF-8; git writes the raw bytes. Column widths
/// use `char` counts where git uses `utf8_strwidth()`, so a path containing
/// double-width characters can pad differently. Both are byte-identical for the
/// ASCII paths that occur in practice.
/// Whether the top-level `parse_options()` of `cmd_worktree()` refuses `args` with a usage
/// error: no subcommand (or only `--`), an option ahead of it, or a name that is not a
/// subcommand. That parse runs before any subcommand reaches `prepare_repo_settings()`, so
/// the dispatcher consults this to keep the settings gate from pre-empting the 129.
/// `-h` / `--help-all` are not refusals: they are answered with the usage block.
pub fn top_level_refused(args: &[String]) -> bool {
    let args: &[String] = match args.first() {
        Some(a) if a == "worktree" => &args[1..],
        _ => args,
    };
    match args.first().map(String::as_str) {
        None => true,
        Some("-h" | "--help" | "--help-all") => false,
        Some(sub) => !SUBCOMMANDS.contains(&sub),
    }
}

/// The subcommands `cmd_worktree()` dispatches, in the order of its `OPT_SUBCOMMAND` table.
const SUBCOMMANDS: &[&str] = &["add", "prune", "list", "lock", "unlock", "move", "remove", "repair"];

pub fn worktree(args: &[String]) -> Result<ExitCode> {
    // Dispatch hands us the tail *after* the verb, so the subcommand is at index
    // 0. Tolerate a leading `worktree` as well, matching the other multi-verb
    // porcelain modules, so either wiring convention works.
    let args: &[String] = match args.first() {
        Some(a) if a == "worktree" => &args[1..],
        _ => args,
    };

    let Some(sub) = args.first().map(String::as_str) else {
        return usage(Some("error: need a subcommand"), MAIN_USAGE);
    };

    // `git worktree` itself defines no options: parse_options() rejects every
    // dash-prefixed token before the subcommand. `--` ends option parsing without
    // ever producing one, so it reports the missing subcommand instead. A lone
    // `-` is not an option and falls through as a (bogus) subcommand name.
    match sub {
        // git's parse_options prints `-h` help on stdout and exits 0.
        // `--help` is intercepted by the `git` wrapper and shows the man page,
        // which this binary has no equivalent for; the usage block is the
        // closest honest substitute.
        //
        // `--help-all` reaches the same renderer through a `strcmp()` of its
        // own in parse_options_step(), ahead of parse_long_opt(): it never
        // abbreviates and never takes an `=<value>`, so `--help-a` and
        // `--help-all=x` still fall to the unknown-option refusal below. None
        // of worktree's tables carries a `PARSE_OPT_HIDDEN` entry, so the
        // `USAGE_FULL` it renders is the block `-h` prints — here and in every
        // subcommand below.
        "-h" | "--help" | "--help-all" => {
            return Ok(super::show_usage(MAIN_USAGE));
        }
        "--" => return usage(Some("error: need a subcommand"), MAIN_USAGE),
        _ => {}
    }
    if let Some(long) = sub.strip_prefix("--") {
        return usage(Some(&format!("error: unknown option `{long}'")), MAIN_USAGE);
    }
    if let Some(short) = sub.strip_prefix('-').filter(|s| !s.is_empty()) {
        // git names only the offending character, not the whole cluster.
        let c = short.chars().next().unwrap_or('-');
        return usage(Some(&format!("error: unknown switch `{c}'")), MAIN_USAGE);
    }

    // Each subcommand runs `parse_options()` over its own table, so a clump such as
    // `add -qd`, `prune -nv` or `move -ff` is split by `parse_short_opt()` one character
    // at a time, and `-b<name>` takes the rest of its word as the value (the short
    // options of builtin/worktree.c:252-253, :805-818, :1089-1092, :1250, :1383).
    use crate::parseopt::{expand_short, Shorts};
    let rest = &args[1..];
    let parse = |shorts: Shorts<'_>, table: &'static [LongOpt], values: &[&str], text: &str| {
        canonical_args(expand_short(rest, shorts), table, values, text)
    };
    let parsed = match sub {
        "list" => parse(Shorts::flags("vz"), LIST_OPTS, &[], LIST_USAGE),
        "lock" => parse(Shorts::flags(""), LOCK_OPTS, &[], LOCK_USAGE),
        "unlock" => parse(Shorts::flags(""), &[], &[], UNLOCK_USAGE),
        "prune" => parse(Shorts::flags("nv"), PRUNE_OPTS, &[], PRUNE_USAGE),
        "repair" => parse(Shorts::flags(""), REPAIR_OPTS, &[], REPAIR_USAGE),
        "add" => parse(
            Shorts { flags: "fdq", values: "bB", optargs: "", number: false },
            ADD_OPTS,
            &["-b", "-B"],
            ADD_USAGE,
        ),
        "move" => parse(Shorts::flags("f"), MOVE_OPTS, &[], MOVE_USAGE),
        "remove" => parse(Shorts::flags("f"), REMOVE_OPTS, &[], REMOVE_USAGE),
        _ => Ok(Vec::new()),
    };
    let rest = match parsed {
        Ok(v) => v,
        Err(code) => return Ok(code),
    };
    let rest = rest.as_slice();
    match sub {
        "list" => list(rest),
        "lock" => lock(rest),
        "unlock" => unlock(rest),
        "prune" => prune(rest),
        "repair" => repair(rest),
        "add" => add(rest),
        "move" => move_worktree(rest),
        "remove" => remove(rest),
        other => usage(
            Some(&format!("error: unknown subcommand: `{other}'")),
            MAIN_USAGE,
        ),
    }
}

const MAIN_USAGE: &str = "\
usage: git worktree add [-f] [--detach] [--checkout] [--lock [--reason <string>]]
                        [--orphan] [(-b | -B) <new-branch>] <path> [<commit-ish>]
   or: git worktree list [-v | --porcelain [-z]]
   or: git worktree lock [--reason <string>] <worktree>
   or: git worktree move <worktree> <new-path>
   or: git worktree prune [-n] [-v] [--expire <expire>]
   or: git worktree remove [-f] <worktree>
   or: git worktree repair [<path>...]
   or: git worktree unlock <worktree>

";

const LIST_USAGE: &str = "\
usage: git worktree list [-v | --porcelain [-z]]

    --[no-]porcelain      machine-readable output
    -v, --[no-]verbose    show extended annotations and reasons, if available
    --[no-]expire <expiry-date>
                          add 'prunable' annotation to missing worktrees older than <time>
    -z                    terminate records with a NUL character

";

const LOCK_USAGE: &str = "\
usage: git worktree lock [--reason <string>] <worktree>

    --[no-]reason <string>
                          reason for locking

";

const UNLOCK_USAGE: &str = "\
usage: git worktree unlock <worktree>

";

const PRUNE_USAGE: &str = "\
usage: git worktree prune [-n] [-v] [--expire <expire>]

    -n, --[no-]dry-run    do not remove, show only
    -v, --[no-]verbose    report pruned working trees
    --[no-]expire <expiry-date>
                          prune missing working trees older than <time>

";

/// `add_worktree`'s table (builtin/worktree.c:804-827). `-b`/`-B` are
/// short-only `OPT_STRING`s, so neither has a `--[no-]` row.
const ADD_USAGE: &str = "\
usage: git worktree add [-f] [--detach] [--checkout] [--lock [--reason <string>]]
                        [--orphan] [(-b | -B) <new-branch>] <path> [<commit-ish>]

    -f, --[no-]force      checkout <branch> even if already checked out in other worktree
    -b <branch>           create a new branch
    -B <branch>           create or reset a branch
    --[no-]orphan         create unborn branch
    -d, --[no-]detach     detach HEAD at named commit
    --[no-]checkout       populate the new working tree
    --[no-]lock           keep the new working tree locked
    --[no-]reason <string>
                          reason for locking
    -q, --[no-]quiet      suppress progress reporting
    --[no-]track          set up tracking mode (see git-branch(1))
    --[no-]guess-remote   try to match the new branch name with a remote-tracking branch
    --[no-]relative-paths use relative paths for worktrees

";

/// `move_worktree`'s table (builtin/worktree.c:1249-1256).
const MOVE_USAGE: &str = "\
usage: git worktree move <worktree> <new-path>

    -f, --[no-]force      force move even if worktree is dirty or locked
    --[no-]relative-paths use relative paths for worktrees

";

/// `remove_worktree`'s table (builtin/worktree.c:1382-1387).
const REMOVE_USAGE: &str = "\
usage: git worktree remove [-f] <worktree>

    -f, --[no-]force      force removal even if worktree is dirty or locked

";

const REPAIR_USAGE: &str = "\
usage: git worktree repair [<path>...]

    --[no-]relative-paths use relative paths for worktrees

";

/// `prune()`'s table (builtin/worktree.c:251-256).
static PRUNE_OPTS: &[LongOpt] = &[
    LongOpt { name: "dry-run", neg: true, arg: Arg::None },
    LongOpt { name: "verbose", neg: true, arg: Arg::None },
    LongOpt { name: "expire", neg: true, arg: Arg::Required },
];

/// `add()`'s table (builtin/worktree.c:835-857), in its order: `register_abbrev()`
/// names the two candidates of an ambiguous abbreviation in table order.
static ADD_OPTS: &[LongOpt] = &[
    LongOpt { name: "force", neg: true, arg: Arg::None },
    LongOpt { name: "orphan", neg: true, arg: Arg::None },
    LongOpt { name: "detach", neg: true, arg: Arg::None },
    LongOpt { name: "checkout", neg: true, arg: Arg::None },
    LongOpt { name: "lock", neg: true, arg: Arg::None },
    LongOpt { name: "reason", neg: true, arg: Arg::Required },
    LongOpt { name: "quiet", neg: true, arg: Arg::None },
    LongOpt { name: "track", neg: true, arg: Arg::Optional },
    LongOpt { name: "guess-remote", neg: true, arg: Arg::None },
    LongOpt { name: "relative-paths", neg: true, arg: Arg::None },
];

/// `list()`'s table (builtin/worktree.c:1134-1141).
static LIST_OPTS: &[LongOpt] = &[
    LongOpt { name: "porcelain", neg: true, arg: Arg::None },
    LongOpt { name: "verbose", neg: true, arg: Arg::None },
    LongOpt { name: "expire", neg: true, arg: Arg::Required },
];

/// `lock_worktree()`'s table (builtin/worktree.c:1184-1187).
static LOCK_OPTS: &[LongOpt] = &[LongOpt { name: "reason", neg: true, arg: Arg::Required }];

/// `move_worktree()`'s table (builtin/worktree.c:1296-1302).
static MOVE_OPTS: &[LongOpt] = &[
    LongOpt { name: "force", neg: true, arg: Arg::None },
    LongOpt { name: "relative-paths", neg: true, arg: Arg::None },
];

/// `remove_worktree()`'s table (builtin/worktree.c:1429-1433).
static REMOVE_OPTS: &[LongOpt] = &[LongOpt { name: "force", neg: true, arg: Arg::None }];

/// `repair()`'s table (builtin/worktree.c:1496-1499).
static REPAIR_OPTS: &[LongOpt] = &[LongOpt { name: "relative-paths", neg: true, arg: Arg::None }];

/// The long-option half of a subcommand's `parse_options()`, as an argv rewrite ahead
/// of the subcommand's own walk (which already sees short clumps split by
/// [`crate::parseopt::expand_short`]).
///
/// * `parse_long_opt()` resolves a unique abbreviation to its entry
///   (parse-options.c:519-594), so `--det`, `--porc` or `--for` reach the arm the full
///   spelling reaches, and an ambiguous one (`add --re`) is refused with both names.
/// * `--` and `--end-of-options` both end option parsing (parse-options.c:1112-1124);
///   neither subcommand passes `PARSE_OPT_KEEP_DASHDASH`, so both come back as `--`
///   followed by every remaining word, which the subcommand takes as operands.
/// * A word that is the value of an option (`--reason --x`, `-b --x`) is never read as
///   an option (`get_arg()`, parse-options.c:47-62).
///
/// `value_shorts` are the short options that take the next word as their value once
/// `expand_short()` has split them off (`add`'s `-b` and `-B`).
fn canonical_args(
    args: Vec<String>,
    table: &'static [LongOpt],
    value_shorts: &[&str],
    usage_text: &str,
) -> std::result::Result<Vec<String>, ExitCode> {
    let mut out = Vec::with_capacity(args.len());
    let mut rest = args.into_iter();
    while let Some(a) = rest.next() {
        if a == "--" || a == "--end-of-options" {
            out.push("--".to_owned());
            out.extend(rest);
            break;
        }
        let takes_next = if a.starts_with("--") {
            match super::canonical_long(&a, table) {
                super::Long::Ambiguous(first, second) => {
                    return Err(super::ambiguous_option(&a, &first, &second, usage_text));
                }
                super::Long::Name(name) => {
                    let body = &name[2..];
                    let required = table.iter().any(|o| o.name == body && o.arg == Arg::Required);
                    out.push(name.into_owned());
                    required
                }
            }
        } else {
            let owes = value_shorts.contains(&a.as_str());
            out.push(a);
            owes
        };
        if takes_next {
            if let Some(v) = rest.next() {
                out.push(v);
            }
        }
    }
    Ok(out)
}

/// Print an optional `error:` line plus a usage block on stderr and exit 129,
/// which is what git's `usage_with_options()` does.
fn usage(err: Option<&str>, text: &str) -> Result<ExitCode> {
    if let Some(e) = err {
        eprintln!("{e}");
    }
    eprint!("{text}");
    Ok(ExitCode::from(129))
}

/// Print a `fatal:` line on stderr and exit 128, matching git's `die()`.
fn die(msg: &str) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    Ok(ExitCode::from(128))
}

// ---------------------------------------------------------------------------
// The worktree model, mirroring `struct worktree` in git's worktree.c.
// ---------------------------------------------------------------------------

/// What `HEAD` resolves to inside one worktree.
enum HeadInfo {
    /// `HEAD` is a symref; the id is null for an unborn branch.
    Branch { oid: ObjectId, name: FullName },
    /// `HEAD` holds an object id directly.
    Detached(ObjectId),
    /// `HEAD` could not be resolved; git renders this as `(error)`.
    ///
    /// The id is whatever `add_head_info()` left in `wt->head_oid` when
    /// `refs_resolve_ref_unsafe()` returned NULL — see [`broken_referent`]. It is
    /// the null id for every failure that never reached a hex parse.
    Unknown(ObjectId),
}

struct Wt {
    /// Displayed path of the checkout (the main worktree, or the linked one).
    path: PathBuf,
    /// The directory name under `worktrees/`; `None` for the main worktree.
    id: Option<String>,
    is_bare: bool,
    head: HeadInfo,
    /// `Some(reason)` when `worktrees/<id>/locked` exists; the reason may be empty.
    locked: Option<String>,
    /// `Some(reason)` when git would report the worktree as prunable.
    prunable: Option<String>,
    /// `wt->is_current` — `is_current_worktree()` (worktree.c:57-65), which
    /// compares the repository's **git directory** against this entry's:
    ///
    /// ```c
    ///         char *git_dir = absolute_pathdup(repo_get_git_dir(wt->repo));
    ///         char *wt_git_dir = get_worktree_git_dir(wt);
    ///         int is_current = !fspathcmp(git_dir, absolute_path(wt_git_dir));
    /// ```
    ///
    /// Not the checkout path: a repository whose git directory is not `<path>/.git`
    /// — a submodule's `modules/<name>`, or any `--separate-git-dir` — has a main
    /// worktree whose `path` (`realpath(common_dir)` minus a `/.git` suffix) is not
    /// where the checkout lives, so comparing checkouts reports the current
    /// worktree as somebody else. That is what made
    /// `git submodule add -b main ./sub other` die with
    /// `'main' is already used by worktree at '…/.git/modules/other'`.
    is_current: bool,
}

impl Wt {
    fn is_linked(&self) -> bool {
        self.id.is_some()
    }

    /// The object id shown for this worktree; null when bare or unborn.
    fn oid(&self) -> ObjectId {
        match &self.head {
            HeadInfo::Branch { oid, .. } => *oid,
            HeadInfo::Detached(oid) => *oid,
            HeadInfo::Unknown(oid) => *oid,
        }
    }
}

/// Trim trailing ASCII whitespace, as git's `strbuf_rtrim()` does.
fn rtrim(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &bytes[..end]
}

pub(super) fn path_to_string(p: &Path) -> String {
    gix::path::into_bstr(p).to_str_lossy().into_owned()
}

/// Read `HEAD` of `repo` the way git's `add_head_info()` does: resolve it in the
/// worktree's own ref store, keeping the symref target unpeeled.
fn head_info(repo: &gix::Repository) -> Result<HeadInfo> {
    let head = match repo.head() {
        Ok(head) => head,
        // A `packed-refs` file whose last record will not parse is not a `HEAD`
        // this port may forgive: git's `verify_buffer_safe()` dies before any
        // command reads a reference, `git worktree list` included. Everything
        // else is gitoxide refusing a `HEAD` git's zero-flag resolve forgives;
        // see [`head_info_of_git_dir`] for which failures are which.
        Err(e) => {
            let e = crate::fatal::packed_refs_die(anyhow::Error::new(e));
            if e.downcast_ref::<crate::fatal::Fatal>().is_some() {
                return Err(e);
            }
            return Ok(head_info_of_git_dir(repo, repo.git_dir()));
        }
    };
    let null = ObjectId::null(repo.object_hash());
    if head.is_detached() {
        return Ok(HeadInfo::Detached(head.id().map_or(null, |id| id.detach())));
    }
    Ok(match head.referent_name() {
        Some(name) => {
            let oid = head.id().map_or(null, |id| id.detach());
            // gitoxide reports a referent it could not read as *unborn*, which is
            // also what a branch that simply does not exist yet looks like. git
            // tells the two apart by `failure_errno`: a missing ref is forgiven and
            // resolves to the null id under the branch name, while a ref file whose
            // contents are not an object name of this repository's hash is `EINVAL`
            // and makes the whole resolve return NULL (refs.c:2149-2160).
            match oid.is_null() {
                true => match broken_referent(repo, name) {
                    Some(partial) => HeadInfo::Unknown(partial),
                    None => HeadInfo::Branch { oid, name: name.to_owned() },
                },
                false => HeadInfo::Branch { oid, name: name.to_owned() },
            }
        }
        None => HeadInfo::Unknown(null),
    })
}

/// `parse_loose_ref_contents()` (refs/files-backend.c:616-641 at v2.55.0) for the
/// one case gitoxide cannot report: a loose ref file that exists and holds
/// something that is not an object name of this repository's hash algorithm.
///
/// ```c
///         if (parse_oid_hex_algop(buf, oid, &p, algop) ||
///             (*p != '\0' && !isspace(*p))) {
///                 *type |= REF_ISBROKEN;
///                 *failure_errno = EINVAL;
///                 return -1;
///         }
/// ```
///
/// `Some(oid)` means broken, and carries the id git is left holding. That id is not
/// null, because `get_hash_hex_algop()` (hex.c:8-19) decodes into the caller's
/// buffer one byte at a time and returns `-1` only when it reaches a pair that is
/// not hex — so a 40-hex sha1 file read by a repository declaring
/// `extensions.objectFormat = sha256` leaves the twenty sha1 bytes in place and the
/// remaining twelve at the zero `xcalloc()` gave `struct worktree` (worktree.c:71).
/// That is why `git worktree list` on such a repository prints an abbreviated sha1
/// beside `(error)` rather than a row of zeroes.
///
/// `None` means "not broken": no such loose file (the ref is packed, or genuinely
/// unborn — both of which git forgives), a symref, or contents that parse.
fn broken_referent(repo: &gix::Repository, name: &gix::refs::FullNameRef) -> Option<ObjectId> {
    broken_referent_in(repo, repo.common_dir(), name)
}

/// [`broken_referent`] in the ref store whose common directory is `common`.
fn broken_referent_in(repo: &gix::Repository, common: &Path, name: &gix::refs::FullNameRef) -> Option<ObjectId> {
    // `refs/heads/<name>` is not a per-worktree ref, so the files backend reads it
    // from the common directory (`files_ref_path()`); a linked worktree and the main
    // one see the same file.
    let path = common.join(gix::path::from_byte_slice(name.as_bstr()));
    let raw = std::fs::read(path).ok()?;
    let buf = rtrim(&raw);
    if buf.starts_with(b"ref:") {
        return None;
    }
    let rawsz = repo.object_hash().len_in_bytes();
    let mut hash = vec![0u8; rawsz];
    let mut decoded = 0usize;
    for (i, slot) in hash.iter_mut().enumerate() {
        let Some(pair) = buf.get(i * 2..i * 2 + 2) else {
            break;
        };
        let Some(byte) = hex_pair(pair) else {
            break;
        };
        *slot = byte;
        decoded = i + 1;
    }
    if decoded == rawsz {
        // The whole name parsed; git then rejects only a trailing byte that is
        // neither NUL nor whitespace, and `strbuf_rtrim()` has already removed the
        // whitespace, so anything left over is trailing junk.
        return match buf.len() > rawsz * 2 {
            true => ObjectId::try_from(hash.as_slice()).ok(),
            false => None,
        };
    }
    ObjectId::try_from(hash.as_slice()).ok()
}

/// `hex2chr()`: one byte from two hex digits, or `None` for anything else.
fn hex_pair(pair: &[u8]) -> Option<u8> {
    let val = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    Some(val(pair[0])? << 4 | val(pair[1])?)
}

/// `add_head_info()` for a worktree whose ref store would not open at all —
/// an administrative directory holding a `gitdir` file and little else.
///
/// The resolve flags git passes are *zero*, not `RESOLVE_REF_READING`
/// (worktree.c:45-48), and that is the whole difference:
///
/// ```c
///                 /* In reading mode, refs must eventually resolve */
///                 if (resolve_flags & RESOLVE_REF_READING)
///                         return NULL;
///                 /*
///                  * Otherwise a missing ref is OK. …
///                  */
///                 if (failure_errno != ENOENT &&
///                     failure_errno != EISDIR &&
///                     failure_errno != ENOTDIR)
///                         return NULL;
///                 oidclr(oid, refs->repo->hash_algo);
/// ```
/// (refs.c:2144-2160)
///
/// So a `HEAD` that is simply absent resolves *successfully* to the null id with
/// `REF_ISSYMREF` unset, which leaves `wt->is_detached = 1` — and
/// `builtin/worktree.c:1013` prints `(detached HEAD)`, `show_worktree_porcelain`
/// prints the `detached` line. `(error)` is the `else` at builtin/worktree.c:1021
/// and is reached only when the resolve really returned NULL, i.e. the read
/// failed for some *other* reason, or a symref named something `HEAD` may not
/// point at.
fn head_info_of_git_dir(repo: &gix::Repository, git_dir: &Path) -> HeadInfo {
    let find = |name: &gix::refs::FullNameRef| {
        repo.find_reference(name).ok().and_then(|r| r.target().try_id().map(ObjectId::from))
    };
    head_info_of_store(repo, git_dir, repo.common_dir(), &find)
}

/// [`head_info_of_git_dir`] in the ref store `get_worktree_ref_store()` builds for a linked
/// worktree (worktree.c:46, refs.c): `HEAD` read from `git_dir`, a shared referent looked up
/// by `find` in the store whose common directory is `common`.
fn head_info_of_store(
    repo: &gix::Repository,
    git_dir: &Path,
    common: &Path,
    find: &dyn Fn(&gix::refs::FullNameRef) -> Option<ObjectId>,
) -> HeadInfo {
    let null = ObjectId::null(repo.object_hash());
    let raw = match std::fs::read(git_dir.join("HEAD")) {
        Ok(raw) => raw,
        Err(e) => {
            // The three errnos refs.c:2153-2155 forgives. Everything else is the
            // NULL return, i.e. `(error)`.
            let forgiven = e.kind() == std::io::ErrorKind::NotFound
                || matches!(e.raw_os_error(), Some(libc::EISDIR) | Some(libc::ENOTDIR));
            return if forgiven { HeadInfo::Detached(null) } else { HeadInfo::Unknown(null) };
        }
    };
    let text = String::from_utf8_lossy(rtrim(&raw)).into_owned();
    match text.strip_prefix("ref:") {
        // A symref whose target does not exist still resolves: the loop's second
        // pass forgives the missing ref and `*flags` keeps the `REF_ISSYMREF` the
        // first pass set, so the worktree shows the branch name at the null id.
        Some(target) => match FullName::try_from(target.trim().to_owned()) {
            Ok(name) => {
                let oid = find(name.as_ref()).unwrap_or(null);
                // A referent gitoxide declined to read is either missing — which
                // git forgives — or broken, which makes the whole resolve return
                // NULL. [`broken_referent`] is the test that separates them.
                match oid.is_null() {
                    true => match broken_referent_in(repo, common, name.as_ref()) {
                        Some(partial) => HeadInfo::Unknown(partial),
                        None => HeadInfo::Branch { oid, name },
                    },
                    false => HeadInfo::Branch { oid, name },
                }
            }
            Err(_) => HeadInfo::Unknown(null),
        },
        // The partial-decode artefact [`broken_referent`] reproduces applies here
        // too — git's `hex_to_bytes()` fills what it can before failing — but no
        // measured case reaches this arm with a partly-hex `HEAD`, so it keeps the
        // null id rather than a behaviour nothing has been compared against.
        None => ObjectId::from_hex(text.as_bytes())
            .map_or(HeadInfo::Unknown(null), HeadInfo::Detached),
    }
}

/// `get_common_dir_noenv()` (setup.c:312-350) for a linked worktree's administrative
/// directory: the real path of what its `commondir` file names, relative to `admin`,
/// or `None` when it has no such file. `Err` is `strbuf_add_real_path()`'s `die()`
/// text. An empty file, whose `die_errno()` reports whatever `errno` was left from
/// before, keeps this repository's common directory.
fn linked_common_dir(admin: &Path) -> Result<Option<PathBuf>, String> {
    let Ok(data) = std::fs::read(admin.join("commondir")) else {
        return Ok(None);
    };
    if data.is_empty() {
        return Ok(None);
    }
    let end = data.iter().rposition(|b| !matches!(b, b'\n' | b'\r')).map_or(0, |i| i + 1);
    let named = gix::path::from_byte_slice(&data[..end]);
    let path = match named.is_absolute() {
        true => named.to_path_buf(),
        false => admin.join(named),
    };
    let real = crate::setup::realpath_or_die(&path)?;
    Ok(Some(real))
}

/// Enumerate the main worktree followed by every linked worktree, sorted by
/// path — git's `get_worktrees()` plus its trailing `QSORT(list + 1, ...)`.
fn collect(repo: &gix::Repository, expire: u64) -> Result<Vec<Wt>> {
    let mut out = collect_in_readdir_order(repo, expire)?;
    out[1..].sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// `get_worktrees_internal()` (worktree.c:186-217) without the sort: the main
/// worktree, then the linked ones in the order `readdir()` yields
/// `worktrees/<id>`. `repair_worktrees()` walks this order, and it is the order
/// its reports come out in.
fn collect_in_readdir_order(repo: &gix::Repository, expire: u64) -> Result<Vec<Wt>> {
    let common = gix::path::realpath(repo.common_dir())?;

    // The main worktree's path is the common dir with a trailing `/.git` cut off,
    // which leaves a bare repository's path untouched.
    let main_path = if common.file_name().and_then(|n| n.to_str()) == Some(".git") {
        common.parent().unwrap_or(&common).to_path_buf()
    } else {
        common.clone()
    };
    // `is_current_worktree()` (worktree.c:57-65) compares git directories, and
    // `get_worktree_git_dir()` (:437-445) is the common directory for the main
    // worktree and `worktrees/<id>` for a linked one.
    let this_git_dir = gix::path::realpath(repo.git_dir()).unwrap_or_else(|_| repo.git_dir().to_owned());
    // `get_main_worktree()` (worktree.c:126): `repo->bare_cfg == 1 || is_bare_repository(repo)`, so
    // `core.bare = true` marks the main worktree bare even where a work tree is checked out.
    let is_bare = repo.is_bare() || repo.config_snapshot().boolean("core.bare") == Some(true);
    // `add_head_info()` reads each entry's `HEAD` from *that worktree's* ref store
    // (worktree.c:46), and the main worktree's is the common one. Reading the current repository's
    // `HEAD` instead reports the main worktree as sitting on the branch of whichever linked
    // worktree the command was run from.
    let main_head = if is_bare {
        HeadInfo::Unknown(ObjectId::null(repo.object_hash()))
    } else if this_git_dir == common {
        // Already standing in the main worktree: `get_worktree_ref_store()` hands
        // back `get_main_ref_store(the_repository)`, which is this repository's own
        // store. Re-opening it by its resolved absolute path would build a second
        // store that names its files absolutely, and a diagnostic out of it would
        // not read the way git's — whose `$GIT_DIR` is the plain `.git` it was set
        // up with — reads.
        head_info(repo)?
    } else {
        match gix::open(&common) {
            Ok(main) => head_info(&main)?,
            Err(_) => head_info(repo)?,
        }
    };
    let mut out = vec![Wt {
        path: main_path,
        id: None,
        is_bare,
        head: main_head,
        locked: None,
        prunable: None,
        is_current: this_git_dir == common,
    }];

    let mut linked = Vec::new();
    let dir = match std::fs::read_dir(common.join("worktrees")) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(out);
        }
        Err(e) => return Err(e.into()),
    };
    for entry in dir {
        let entry = entry?;
        let admin = entry.path();
        let Some(id) = admin.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        // `get_linked_worktree()` skips a worktree whose `gitdir` file cannot be read or is
        // empty: `strbuf_read_file(…) <= 0` (worktree.c:152-155). A file holding only a newline
        // is read, and trims to a relative empty path below.
        let raw = match std::fs::read(admin.join("gitdir")) {
            Ok(raw) if !raw.is_empty() => raw,
            _ => continue,
        };
        let trimmed = rtrim(&raw);
        let dot_git = PathBuf::from(String::from_utf8_lossy(trimmed).into_owned());

        // The checkout path drops that `/.git` suffix; a relative recording is
        // resolved against the administrative directory and then realpath'd.
        let mut path = if dot_git.file_name().and_then(|n| n.to_str()) == Some(".git") {
            dot_git.parent().unwrap_or(&dot_git).to_path_buf()
        } else {
            dot_git.clone()
        };
        if path.is_relative() {
            let joined = admin.join(&path);
            path = gix::path::realpath(&joined).unwrap_or(joined);
        }

        let locked_file = admin.join("locked");
        let locked = locked_file.is_file().then(|| {
            std::fs::read(&locked_file)
                .map(|b| String::from_utf8_lossy(rtrim(&b)).into_owned())
                .unwrap_or_default()
        });
        // `worktree_prune_reason()` (worktree.c:329-346) is `should_prune_worktree()`'s reason:
        // a locked worktree has none, and a missing checkout has one once its administrative
        // `index` is no newer than the expiry threshold.
        let prunable = match should_prune(&admin, expire) {
            PruneCheck::Prune(reason) => Some(reason),
            PruneCheck::Keep(_) => None,
        };

        // `get_worktree_ref_store()`'s files backend takes the shared refs from the
        // directory `get_common_dir_noenv()` reads out of `commondir` (setup.c:312-350),
        // `strbuf_add_real_path()` dying on a path whose inner component is missing; a
        // `commondir` naming anywhere but this repository's common directory leaves
        // `HEAD`'s branch unresolved at the null id.
        let wt_common = match linked_common_dir(&admin) {
            Ok(dir) => dir,
            Err(msg) => crate::git_fatal!("{msg}"),
        };
        let foreign_common = wt_common.as_ref().is_some_and(|dir| *dir != common);
        let head = match repo.worktree_proxy_by_id(BStr::new(id.as_str())) {
            _ if foreign_common => {
                let wt_common = wt_common.clone().unwrap_or_default();
                let store = gix::refs::file::Store::for_linked_worktree(
                    admin.clone(),
                    wt_common.clone(),
                    gix::refs::store::init::Options { object_hash: repo.object_hash(), ..Default::default() },
                );
                let find = |name: &gix::refs::FullNameRef| {
                    store.try_find(name).ok().flatten().and_then(|r| r.target.try_id().map(ObjectId::from))
                };
                head_info_of_store(repo, &admin, &wt_common, &find)
            }
            Some(proxy) => match proxy.into_repo_with_possibly_inaccessible_worktree() {
                Ok(wt_repo) => head_info(&wt_repo)?,
                Err(_) => head_info_of_git_dir(repo, &admin),
            },
            None => head_info_of_git_dir(repo, &admin),
        };

        linked.push(Wt {
            path,
            id: Some(id),
            is_bare: false,
            head,
            locked,
            prunable,
            is_current: this_git_dir
                == gix::path::realpath(&admin).unwrap_or_else(|_| admin.clone()),
        });
    }

    out.extend(linked);
    Ok(out)
}

// ---------------------------------------------------------------------------
// `git worktree list`
// ---------------------------------------------------------------------------

fn list(args: &[String]) -> Result<ExitCode> {
    let mut porcelain = false;
    let mut verbose = false;
    let mut nul = false;
    // `list` seeds the expiry at TIME_MAX, so every worktree whose `.git` entry
    // is gone counts as prunable unless `--expire` narrows the window.
    let mut expire = u64::MAX;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "vz") => {
                return Ok(super::show_usage(LIST_USAGE));
            }
            "--porcelain" => porcelain = true,
            "--no-porcelain" => porcelain = false,
            "-v" | "--verbose" => verbose = true,
            "--no-verbose" => verbose = false,
            "-z" => nul = true,
            // A bare `--no-expire` resets the threshold to 0, which suppresses
            // the annotation entirely — the same value `--expire=never` yields.
            "--no-expire" => expire = 0,
            "--expire" => {
                let Some(v) = args.get(i + 1) else {
                    return Ok(crate::parseopt::requires_value(crate::parseopt::OptName::Long("expire")));
                };
                let Some(parsed) = parse_expiry(v) else {
                    return die(&format!("malformed expiration date '{v}'"));
                };
                expire = parsed;
                i += 1;
            }
            _ if a.starts_with("--expire=") => {
                let v = &a["--expire=".len()..];
                let Some(parsed) = parse_expiry(v) else {
                    return die(&format!("malformed expiration date '{v}'"));
                };
                expire = parsed;
            }
            // `--` ends option parsing; `list` takes no positionals, so anything
            // after it is a usage error and a trailing `--` is simply ignored.
            "--" => {
                if i + 1 < args.len() {
                    return usage(None, LIST_USAGE);
                }
                break;
            }
            _ if a.starts_with("--") => {
                return usage(
                    Some(&format!("error: unknown option `{}'", &a[2..])),
                    LIST_USAGE,
                );
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                let c = a[1..].chars().next().unwrap_or('-');
                return usage(Some(&format!("error: unknown switch `{c}'")), LIST_USAGE);
            }
            // `list` takes no positionals; git prints the bare usage block.
            _ => return usage(None, LIST_USAGE),
        }
        i += 1;
    }

    // git checks these in this order, before touching the repository.
    if !porcelain && nul {
        return die("the option '-z' requires '--porcelain'");
    }
    if verbose && porcelain {
        return die("options '--verbose' and '--porcelain' cannot be used together");
    }

    let repo = crate::setup::discover()?;
    let worktrees = collect(&repo, expire)?;

    let out = if porcelain {
        render_porcelain(&worktrees, nul)
    } else {
        render_plain(&repo, &worktrees, verbose)
    };
    print!("{out}");
    Ok(ExitCode::SUCCESS)
}

fn render_porcelain(worktrees: &[Wt], nul: bool) -> String {
    let t = if nul { '\0' } else { '\n' };
    let mut out = String::new();
    for wt in worktrees {
        out.push_str(&format!("worktree {}{t}", path_to_string(&wt.path)));
        if wt.is_bare {
            out.push_str(&format!("bare{t}"));
        } else {
            out.push_str(&format!("HEAD {}{t}", wt.oid().to_hex()));
            match &wt.head {
                HeadInfo::Detached(_) => out.push_str(&format!("detached{t}")),
                HeadInfo::Branch { name, .. } => {
                    out.push_str(&format!("branch {}{t}", name.as_bstr().to_str_lossy()));
                }
                HeadInfo::Unknown(_) => {}
            }
        }
        if wt.is_linked() {
            if let Some(reason) = &wt.locked {
                if reason.is_empty() {
                    out.push_str(&format!("locked{t}"));
                } else if nul {
                    // Under -z git emits the reason verbatim.
                    out.push_str(&format!("locked {reason}{t}"));
                } else {
                    out.push_str(&format!("locked {}{t}", quote_c_style(reason)));
                }
            }
            if let Some(reason) = &wt.prunable {
                out.push_str(&format!("prunable {reason}{t}"));
            }
        }
        out.push(t);
    }
    out
}

fn render_plain(repo: &gix::Repository, worktrees: &[Wt], verbose: bool) -> String {
    // `measure_widths()` (builtin/worktree.c:1041-1062): the path column is the
    // widest path, the id column starts at `int abbrev = DEFAULT_ABBREV`
    // (builtin/worktree.c:1107) and only ever widens to a longer abbreviation:
    //
    //     sha1_len = strlen(repo_find_unique_abbrev(the_repository, &wt[i]->head_oid, *abbrev));
    //     if (sha1_len > *abbrev)
    //             *abbrev = sha1_len;
    //
    // So the configured width is a floor on the column even where it exceeds
    // every printed id: `core.abbrev=off` is `GIT_MAX_HEXSZ` (64), and
    // `show_worktree()`'s `"%-*s "` (builtin/worktree.c:1011) pads a 40-hex name
    // out to it.
    let default_abbrev = default_abbrev(repo);
    let paths: Vec<String> = worktrees.iter().map(|w| path_to_string(&w.path)).collect();
    let shas: Vec<String> = worktrees
        .iter()
        .map(|w| abbrev_hex(repo, w.oid(), default_abbrev))
        .collect();
    let path_max = paths.iter().map(|p| p.chars().count()).max().unwrap_or(0);
    let sha_max = shas
        .iter()
        .map(|s| s.len() as i64)
        .fold(default_abbrev, i64::max)
        .max(0) as usize;

    let mut out = String::new();
    for ((wt, path), sha) in worktrees.iter().zip(&paths).zip(&shas) {
        out.push_str(path);
        out.push_str(&" ".repeat(path_max.saturating_sub(path.chars().count()) + 1));

        if wt.is_bare {
            out.push_str("(bare)");
        } else {
            out.push_str(sha);
            out.push_str(&" ".repeat(sha_max.saturating_sub(sha.len()) + 1));
            match &wt.head {
                HeadInfo::Detached(_) => out.push_str("(detached HEAD)"),
                HeadInfo::Branch { name, .. } => {
                    // `refs_shorten_unambiguous_ref(…, wt->head_ref, 0)` (builtin/worktree.c
                    // `show_worktree()`): any ref, not just a branch, with the ambiguity rules.
                    let short = crate::refname::shorten_unambiguous(&repo, name.as_bstr(), false);
                    out.push_str(&format!("[{}]", String::from_utf8_lossy(&short)));
                }
                HeadInfo::Unknown(_) => out.push_str("(error)"),
            }
        }

        if wt.is_linked() {
            if verbose {
                match wt.locked.as_deref() {
                    Some(r) if !r.is_empty() => out.push_str(&format!("\n\tlocked: {r}")),
                    Some(_) => out.push_str(" locked"),
                    None => {}
                }
                if let Some(r) = &wt.prunable {
                    out.push_str(&format!("\n\tprunable: {r}"));
                }
            } else {
                if wt.locked.is_some() {
                    out.push_str(" locked");
                }
                if wt.prunable.is_some() {
                    out.push_str(" prunable");
                }
            }
        }
        out.push('\n');
    }
    out
}

/// git's `parse_expiry_date()`: two keyword pairs bracket the range before
/// approxidate sees the string. `never`/`false` expire nothing (threshold 0),
/// `all`/`now` expire everything (threshold TIME_MAX) — the latter reads
/// backwards but is deliberate, since the caller wants everything already in the
/// past. `None` means the date was malformed.
fn parse_expiry(text: &str) -> Option<u64> {
    // The shared port's "expire everything" is `i64::MAX`; this caller compares against `u64`
    // mtimes, so saturate to `u64::MAX` rather than truncating the sentinel.
    match crate::date::parse_expiry_date(text)? {
        i64::MAX => Some(u64::MAX),
        seconds => Some(seconds.max(0) as u64),
    }
}

/// git's `find_unique_abbrev()`: the shortest unambiguous prefix at least
/// `core.abbrev` long. A null id has no object to disambiguate against, so git
/// simply emits that many zeroes.
///
/// An id that names *no* object is truncated to that same length rather than
/// printed in full. `repo_find_unique_abbrev_r()` (object-name.c:586-599 at
/// v2.55.0) hands `odb_find_abbrev_len()` a starting length and lets it grow only
/// while something else shares the prefix (odb.c:918-971); nothing shares the
/// prefix of an id the object database has never seen, so the starting length is
/// the answer. [`crate::abbrev::unique_abbrev`] returns that starting length for a
/// missing object; gitoxide's `shorten_or_id()` printed the whole name, which is
/// what made `git worktree list` on a repository whose
/// `extensions.objectFormat` disagrees with its refs print all 64 hex characters
/// where git prints ten.
fn abbrev_hex(repo: &gix::Repository, oid: ObjectId, default_abbrev: i64) -> String {
    let hexsz = repo.object_hash().len_in_hex();
    // `repo_find_unique_abbrev_r()` (object-name.c:586-600): a negative length is
    // the automatic one, and a length at or past `hexsz` is the whole name.
    let len = if default_abbrev < 0 {
        crate::abbrev::auto_abbrev(repo, hexsz)
    } else {
        default_abbrev as usize
    };
    if oid.is_null() {
        return "0".repeat(len.min(hexsz));
    }
    crate::abbrev::unique_abbrev(repo, &oid, len)
}

/// git's `GIT_MAX_HEXSZ` (hash.h): the SHA-256 hex width, whatever this
/// repository's own hash is.
const GIT_MAX_HEXSZ: i64 = 64;

/// `DEFAULT_ABBREV`, which is `default_abbrev` (object-name.h:137) as
/// `git_default_core_config()` sets it (environment.c:349-363):
///
/// ```text
/// if (!strcasecmp(value, "auto"))
///         default_abbrev = -1;
/// else if (!git_parse_maybe_bool_text(value))
///         default_abbrev = GIT_MAX_HEXSZ;
/// else {
///         int abbrev = git_config_int(var, value, ctx->kvi);
///         ...
///         default_abbrev = abbrev;
/// }
/// ```
///
/// The raw value, not a width resolved against this repository: `-1` for
/// `auto` (and for no key at all), `64` for a false-y word even under SHA-1,
/// and a number past `hexsz` kept as written, because `measure_widths()` uses
/// it as the id column's starting width. An unreadable value never gets here —
/// the config reader has already died on it.
fn default_abbrev(repo: &gix::Repository) -> i64 {
    let Some(value) = repo.config_snapshot().string("core.abbrev") else {
        return -1;
    };
    let value = value.to_str_lossy();
    if value.eq_ignore_ascii_case("auto") {
        -1
    } else if crate::optint::maybe_bool_text(&value) == Some(false) {
        GIT_MAX_HEXSZ
    } else {
        crate::optint::config_int(&value).unwrap_or(-1)
    }
}

/// `quote_c_style()`: the name verbatim unless some byte needs escaping, in which
/// case the whole name double-quoted with C escapes. The table and the
/// `core.quotePath` flag it reads live in [`crate::quote`], shared with every
/// other verb that prints a path.
fn quote_c_style(text: &str) -> String {
    crate::quote::quoted_name_string(text.as_bytes())
}

// ---------------------------------------------------------------------------
// `git worktree lock` / `git worktree unlock`
// ---------------------------------------------------------------------------

fn lock(args: &[String]) -> Result<ExitCode> {
    // `const char *reason = "";` (worktree.c:1183); `--no-reason` is `OPT_STRING`'s unset
    // sense, which stores NULL.
    let mut reason: Option<String> = Some(String::new());
    let mut target: Option<&str> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--" => {
                for operand in &args[i + 1..] {
                    if target.is_some() {
                        return usage(None, LOCK_USAGE);
                    }
                    target = Some(operand.as_str());
                }
                break;
            }
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "") => {
                return Ok(super::show_usage(LOCK_USAGE));
            }
            "--reason" => {
                let Some(v) = args.get(i + 1) else {
                    return Ok(crate::parseopt::requires_value(crate::parseopt::OptName::Long(
                        "reason",
                    )));
                };
                reason = Some(v.clone());
                i += 1;
            }
            "--no-reason" => reason = None,
            _ if a.starts_with("--reason=") => reason = Some(a["--reason=".len()..].to_owned()),
            _ if a.starts_with('-') && a != "-" => return Ok(super::unknown_option(a, LOCK_USAGE)),
            _ if target.is_none() => target = Some(a),
            _ => return usage(None, LOCK_USAGE),
        }
        i += 1;
    }

    let Some(arg) = target else {
        return usage(None, LOCK_USAGE);
    };

    let repo = crate::setup::discover()?;
    let worktrees = collect(&repo, u64::MAX)?;
    let Some(wt) = find_worktree(&repo, &worktrees, arg) else {
        return die(&format!("'{arg}' is not a working tree"));
    };
    let Some(id) = &wt.id else {
        return die("The main working tree cannot be locked or unlocked");
    };
    if let Some(old) = &wt.locked {
        return if old.is_empty() {
            die(&format!("'{arg}' is already locked"))
        } else {
            die(&format!("'{arg}' is already locked, reason: {old}"))
        };
    }

    write_file(
        &repo.common_dir().join("worktrees").join(id).join("locked"),
        // `write_file(path, "%s", reason)` (worktree.c:1211): libc prints a NULL `%s` as `(null)`.
        reason.as_deref().unwrap_or("(null)"),
    )?;
    Ok(ExitCode::SUCCESS)
}

/// `write_file(path, "%s", text)` (wrapper.c:769-782): `strbuf_complete_line()` adds a
/// newline only to a non-empty payload that lacks one, so an empty reason is an empty file.
fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    let mut body = text.to_owned();
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    std::fs::write(path, body)
}

fn unlock(args: &[String]) -> Result<ExitCode> {
    let mut target: Option<&str> = None;
    let mut operands = false;
    for a in args {
        match a.as_str() {
            "--" if !operands => operands = true,
            s if operands && target.is_none() => target = Some(s),
            _ if operands => return usage(None, UNLOCK_USAGE),
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "") => {
                return Ok(super::show_usage(UNLOCK_USAGE));
            }
            s if s.starts_with('-') && s != "-" => return Ok(super::unknown_option(s, UNLOCK_USAGE)),
            s if target.is_none() => target = Some(s),
            _ => return usage(None, UNLOCK_USAGE),
        }
    }
    let Some(arg) = target else {
        return usage(None, UNLOCK_USAGE);
    };

    let repo = crate::setup::discover()?;
    let worktrees = collect(&repo, u64::MAX)?;
    let Some(wt) = find_worktree(&repo, &worktrees, arg) else {
        return die(&format!("'{arg}' is not a working tree"));
    };
    let Some(id) = &wt.id else {
        return die("The main working tree cannot be locked or unlocked");
    };
    if wt.locked.is_none() {
        return die(&format!("'{arg}' is not locked"));
    }
    std::fs::remove_file(repo.common_dir().join("worktrees").join(id).join("locked"))?;
    Ok(ExitCode::SUCCESS)
}

/// git's `find_worktree()` (worktree.c:264-279): try a unique path-suffix match first, then
/// compare the realpath of the argument against the realpath of each worktree
/// (`find_worktree_by_path()`, worktree.c:281-298). Both comparisons are `fspathcmp()`, which
/// folds case under `core.ignoreCase`.
fn find_worktree<'a>(repo: &gix::Repository, worktrees: &'a [Wt], arg: &str) -> Option<&'a Wt> {
    let ignore_case = repo.config_snapshot().boolean("core.ignoreCase").unwrap_or(false);
    if let Some(found) = find_by_suffix(worktrees, arg, ignore_case) {
        return Some(found);
    }
    let want = gix::path::realpath(arg).ok()?;
    worktrees.iter().find(|wt| {
        gix::path::realpath(&wt.path).is_ok_and(|p| fspathcmp(&path_to_string(&p), &path_to_string(&want), ignore_case))
    })
}

/// `fspathcmp()` (dir.c) as an equality test: `strcasecmp()` under `core.ignoreCase`,
/// `strcmp()` otherwise.
fn fspathcmp(a: &str, b: &str, ignore_case: bool) -> bool {
    match ignore_case {
        true => a.eq_ignore_ascii_case(b),
        false => a == b,
    }
}

/// `find_worktree_by_suffix()` (worktree.c:239-262): a suffix match only counts when it
/// starts on a directory boundary, and only when exactly one worktree matches.
fn find_by_suffix<'a>(worktrees: &'a [Wt], suffix: &str, ignore_case: bool) -> Option<&'a Wt> {
    if suffix.is_empty() {
        return None;
    }
    let mut found = None;
    let mut hits = 0usize;
    for wt in worktrees {
        let path = path_to_string(&wt.path);
        let Some(start) = path.len().checked_sub(suffix.len()) else {
            continue;
        };
        if !path.is_char_boundary(start) {
            continue;
        }
        let boundary = start == 0 || path.as_bytes()[start - 1] == b'/';
        if boundary && fspathcmp(&path[start..], suffix, ignore_case) {
            found = Some(wt);
            hits += 1;
            if hits > 1 {
                return None;
            }
        }
    }
    (hits == 1).then_some(found).flatten()
}

// ---------------------------------------------------------------------------
// Shared helpers for the administrative-bookkeeping subcommands.
// ---------------------------------------------------------------------------

/// The raw bytes of a path, as git stores them in `gitdir`/`.git` files. git
/// writes and compares the on-disk bytes; `path_to_string`'s lossy rendering is
/// only used for the human-facing `repair:`/`Removing` lines.
fn path_bytes(p: &Path) -> Vec<u8> {
    Vec::from(gix::path::into_bstr(p).into_owned())
}

/// Strip the `\n`/`\r` run off the end of a `(os error N)` suffix so an I/O
/// error reads like git's `strerror()` text rather than Rust's `Display`.
fn errno_str(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(idx) => s[..idx].to_owned(),
        None => s,
    }
}

/// git's `is_git_directory()`: gitoxide's `is_git` performs the same
/// HEAD/commondir/objects/refs probe, so a linked worktree's administrative
/// directory validates while a moved-away backlink does not.
fn is_git_dir(p: &Path) -> bool {
    gix::discover::is_git(p).is_ok()
}

/// Error codes from git's `read_gitfile_gently()` (setup.c), only the ones the
/// worktree callers branch on.
#[derive(PartialEq, Eq)]
enum GitfileErr {
    StatFailed,
    NotAFile,
    OpenFailed,
    ReadFailed,
    InvalidFormat,
    NoPath,
    NotARepo,
    TooLarge,
}

impl GitfileErr {
    /// The `READ_GITFILE_ERR_*` number (setup.h:31-40).
    fn code(&self) -> u8 {
        match self {
            GitfileErr::StatFailed => 1,
            GitfileErr::NotAFile => 2,
            GitfileErr::OpenFailed => 3,
            GitfileErr::ReadFailed => 4,
            GitfileErr::InvalidFormat => 5,
            GitfileErr::NoPath => 6,
            GitfileErr::NotARepo => 7,
            GitfileErr::TooLarge => 8,
        }
    }
}

/// Port of `read_gitfile_gently()`: read a `gitdir: <path>` gitfile and return
/// the realpath of the git directory it names, or the matching error code. A
/// relative `<path>` is resolved against the gitfile's own directory, then the
/// result is validated with `is_git_directory()` before it is realpath'd.
fn read_gitfile(path: &Path) -> Result<PathBuf, GitfileErr> {
    let raw = read_gitfile_raw(path)?;
    let named = gix::path::from_byte_slice(&raw);
    let dir = if named.is_absolute() {
        named.to_path_buf()
    } else {
        match path.parent() {
            Some(parent) => parent.join(named),
            None => named.to_path_buf(),
        }
    };
    if !is_git_dir(&dir) {
        return Err(GitfileErr::NotARepo);
    }
    gix::path::realpath(&dir).map_err(|_| GitfileErr::NotARepo)
}

/// Port of `read_gitfile_raw()` (setup.c:1005-1060, git 2.56.0): the bytes after
/// `gitdir: ` with trailing newlines removed, neither resolved against the
/// gitfile's directory nor validated with `is_git_directory()`.
fn read_gitfile_raw(path: &Path) -> Result<Vec<u8>, GitfileErr> {
    let st = std::fs::metadata(path).map_err(|_| GitfileErr::StatFailed)?;
    if !st.is_file() {
        return Err(GitfileErr::NotAFile);
    }
    // git rejects a > 1MB gitfile as READ_GITFILE_ERR_TOO_LARGE, whose number
    // `validate_worktree()` prints; the repair callers treat it as broken.
    if st.len() > (1 << 20) {
        return Err(GitfileErr::TooLarge);
    }
    let buf = std::fs::read(path).map_err(|_| GitfileErr::OpenFailed)?;
    if buf.len() as u64 != st.len() {
        return Err(GitfileErr::ReadFailed);
    }
    if !buf.starts_with(b"gitdir: ") {
        return Err(GitfileErr::InvalidFormat);
    }
    let mut len = buf.len();
    while len > 0 && (buf[len - 1] == b'\n' || buf[len - 1] == b'\r') {
        len -= 1;
    }
    if len < 9 {
        return Err(GitfileErr::NoPath);
    }
    Ok(buf[8..len].to_vec())
}

// ---------------------------------------------------------------------------
// `git worktree prune`
// ---------------------------------------------------------------------------

fn prune(args: &[String]) -> Result<ExitCode> {
    let mut show_only = false;
    let mut verbose = false;
    // git seeds `expire = TIME_MAX`, so every stale worktree prunes unless
    // `--expire` narrows the window.
    let mut expire = u64::MAX;
    let mut positional = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "nv") => {
                return Ok(super::show_usage(PRUNE_USAGE));
            }
            "-n" | "--dry-run" => show_only = true,
            "--no-dry-run" => show_only = false,
            "-v" | "--verbose" => verbose = true,
            "--no-verbose" => verbose = false,
            // `--no-expire` resets the threshold to 0 (expire nothing).
            "--no-expire" => expire = 0,
            "--expire" => {
                let Some(v) = args.get(i + 1) else {
                    return Ok(crate::parseopt::requires_value(crate::parseopt::OptName::Long("expire")));
                };
                let Some(parsed) = parse_expiry(v) else {
                    return die(&format!("malformed expiration date '{v}'"));
                };
                expire = parsed;
                i += 1;
            }
            _ if a.starts_with("--expire=") => {
                let v = &a["--expire=".len()..];
                let Some(parsed) = parse_expiry(v) else {
                    return die(&format!("malformed expiration date '{v}'"));
                };
                expire = parsed;
            }
            // `--` ends option parsing; anything after it is a leftover
            // positional, and `prune` accepts none.
            "--" => {
                if i + 1 < args.len() {
                    positional = true;
                }
                break;
            }
            _ if a.starts_with("--") => {
                return usage(
                    Some(&format!("error: unknown option `{}'", &a[2..])),
                    PRUNE_USAGE,
                );
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                let c = a[1..].chars().next().unwrap_or('-');
                return usage(Some(&format!("error: unknown switch `{c}'")), PRUNE_USAGE);
            }
            _ => positional = true,
        }
        i += 1;
    }

    // git: `if (ac) usage_with_options(...)` — any leftover positional prints
    // the bare usage block (no `error:` line) and exits 129.
    if positional {
        return usage(None, PRUNE_USAGE);
    }

    let repo = crate::setup::discover()?;
    prune_worktrees(&repo, show_only, verbose, expire);
    Ok(ExitCode::SUCCESS)
}

/// The verdict for one administrative directory, mirroring the `should_prune`
/// / `*wtpath` outputs of git's `should_prune_worktree()`.
enum PruneCheck {
    /// Prune the entry; the string is the reason shown under `-n`/`-v`.
    Prune(String),
    /// Keep it; `Some(bytes)` is the recorded `.git` path used for dup
    /// detection, `None` when the entry is locked (git leaves `*wtpath` NULL).
    Keep(Option<Vec<u8>>),
}

/// Port of `prune_worktrees()`: prune each stale administrative directory, then
/// `prune_dups()` over the survivors plus the main worktree, then drop an empty
/// `worktrees/` directory.
///
/// Shared with `gc`, which runs `git worktree prune --expire <gc.worktreePruneExpire>`.
pub(super) fn prune_worktrees(repo: &gix::Repository, show_only: bool, verbose: bool, expire: u64) {
    let common = repo.common_dir();
    let wt_dir = common.join("worktrees");

    let mut kept: Vec<(Vec<u8>, Option<String>)> = Vec::new();
    if let Ok(dir) = std::fs::read_dir(&wt_dir) {
        for entry in dir.flatten() {
            // git keys on the raw dirent name; a non-UTF-8 administrative id
            // never occurs (git mints ASCII basenames), so skipping it here is
            // safe.
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            match should_prune(&entry.path(), expire) {
                PruneCheck::Prune(reason) => {
                    prune_worktree(&wt_dir, &id, &reason, show_only, verbose)
                }
                PruneCheck::Keep(Some(path)) => kept.push((path, Some(id))),
                PruneCheck::Keep(None) => {}
            }
        }
    }

    // The main worktree can never be pruned; it participates in dup detection
    // only. git: absolute path of the common dir with a trailing `/.` removed.
    kept.push((main_worktree_path(common), None));
    prune_dups(&wt_dir, &kept, show_only, verbose);

    if !show_only {
        let _ = std::fs::remove_dir(&wt_dir); // rmdir; ignore failure, as git does
    }
}

/// Whether `should_prune_worktree()` would prune this administrative directory — the
/// question `gc`'s and `maintenance`'s auto-conditions ask without doing the pruning.
pub(super) fn is_prunable(admin: &Path, expire: u64) -> bool {
    matches!(should_prune(admin, expire), PruneCheck::Prune(_))
}

/// Port of `should_prune_worktree()` (worktree.c). Reason strings are verbatim.
fn should_prune(admin: &Path, expire: u64) -> PruneCheck {
    if !admin.is_dir() {
        return PruneCheck::Prune("not a valid directory".to_owned());
    }
    if admin.join("locked").exists() {
        return PruneCheck::Keep(None);
    }
    let gitdir = admin.join("gitdir");
    let st = match std::fs::metadata(&gitdir) {
        Ok(s) => s,
        Err(_) => return PruneCheck::Prune("gitdir file does not exist".to_owned()),
    };
    let content = match std::fs::read(&gitdir) {
        Ok(c) => c,
        Err(e) => {
            return PruneCheck::Prune(format!("unable to read gitdir file ({})", errno_str(&e)))
        }
    };
    if content.len() as u64 != st.len() {
        return PruneCheck::Prune(format!(
            "short read (expected {} bytes, read {})",
            st.len(),
            content.len()
        ));
    }
    let mut len = content.len();
    while len > 0 && (content[len - 1] == b'\n' || content[len - 1] == b'\r') {
        len -= 1;
    }
    if len == 0 {
        return PruneCheck::Prune("invalid gitdir file".to_owned());
    }
    let recorded = &content[..len];
    // git hands the *resolved* `.git` path back through `*wtpath`, so a relative recording takes
    // part in dup detection under the same name an absolute one would (worktree.c:995-1010).
    let target = recorded_dot_git(admin, recorded);
    let resolved = gix::path::into_bstr(target.as_path()).into_owned().into();
    if target.exists() {
        return PruneCheck::Keep(Some(resolved));
    }
    // A missing checkout only prunes once its administrative `index` has gone
    // stale: `stat()` failure, or mtime no newer than the expiry threshold.
    let stale = match std::fs::metadata(admin.join("index")).and_then(|m| m.modified()) {
        Err(_) => true,
        Ok(t) => t
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .map_or(true, |m| m <= expire),
    };
    if stale {
        PruneCheck::Prune("gitdir file points to non-existent location".to_owned())
    } else {
        PruneCheck::Keep(Some(resolved))
    }
}

/// `should_prune_worktree()`'s reading of a `worktrees/<id>/gitdir` file (worktree.c:995): an
/// absolute recording stands as it is, a relative one is joined onto the realpath of the
/// administrative directory and resolved as far as it can be. `worktree add --relative-paths` and
/// `worktree.useRelativePaths` write the relative spelling, and testing that string for existence
/// from wherever the process happens to stand reports a healthy worktree as prunable.
pub(super) fn recorded_dot_git(admin: &Path, recorded: &[u8]) -> PathBuf {
    let path = gix::path::from_byte_slice(recorded);
    if path.is_absolute() {
        return path.to_owned();
    }
    let base = gix::path::realpath(admin).unwrap_or_else(|_| admin.to_owned());
    let joined = base.join(path);
    gix::path::realpath(&joined).unwrap_or(joined)
}

/// Port of `prune_worktree()`: announce under `-n`/`-v`, delete unless dry-run.
fn prune_worktree(wt_dir: &Path, id: &str, reason: &str, show_only: bool, verbose: bool) {
    if show_only || verbose {
        eprintln!("Removing worktrees/{}: {}", id, reason);
    }
    if !show_only {
        delete_git_dir(wt_dir, id);
    }
}

/// Port of `delete_git_dir()`: recursively remove the administrative directory,
/// falling back to `unlink` for a stray non-directory entry (git's `ENOTDIR`
/// branch). `false` when the removal failed, which git has already reported.
fn delete_git_dir(wt_dir: &Path, id: &str) -> bool {
    let path = wt_dir.join(id);
    let res = if path.is_dir() {
        std::fs::remove_dir_all(&path)
    } else {
        std::fs::remove_file(&path)
    };
    if let Err(e) = res {
        eprintln!(
            "error: failed to delete '{}': {}",
            path_to_string(&path),
            errno_str(&e)
        );
        return false;
    }
    true
}

/// Port of `check_candidate_path()` (builtin/worktree.c:317-342), the viability test
/// `add` and `move` put their destination through. `shown` is the spelling git's
/// messages name — `add`'s `<path>`, `move`'s computed destination.
///
/// A non-empty directory (or anything else) at the path is refused whatever
/// `--force` says. A path that is empty or absent but still *registered* — a
/// worktree whose checkout was deleted without `prune` — is refused too, unless
/// `-f` (or `-f -f` for a locked one) was given, in which case its stale
/// administrative directory is deleted so the new registration can take its place:
///
/// ```c
/// locked = !!worktree_lock_reason(wt);
/// if ((!locked && force) || (locked && force > 1)) {
///         if (delete_git_dir(wt->id))
///             die(_("unusable worktree destination '%s'"), path);
///         return;
/// }
/// ```
///
/// `find_worktree_by_path()` (worktree.c:279-296) compares `real_pathdup(p, 0)` of
/// both sides, which tolerates a missing last component.
fn check_candidate_path(
    common: &Path,
    worktrees: &[Wt],
    path: &Path,
    shown: &str,
    force: usize,
    cmd: &str,
) -> Option<ExitCode> {
    let occupied = match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_some(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        // A plain file at the path is just as occupied as a full directory.
        Err(_) => path.exists(),
    };
    if occupied {
        eprintln!("fatal: '{shown}' already exists");
        return Some(ExitCode::from(128));
    }

    let want = crate::setup::realpath_or_die(path).ok()?;
    let wt = worktrees.iter().find(|wt| {
        crate::setup::realpath_or_die(&wt.path).is_ok_and(|have| have == want)
    })?;
    // The main worktree is never missing, so the non-empty test above caught it.
    let id = wt.id.as_deref()?;
    let locked = wt.locked.is_some();
    if (!locked && force > 0) || (locked && force > 1) {
        if !delete_git_dir(&common.join("worktrees"), id) {
            eprintln!("fatal: unusable worktree destination '{shown}'");
            return Some(ExitCode::from(128));
        }
        return None;
    }
    if locked {
        eprintln!(
            "fatal: '{shown}' is a missing but locked worktree;\n\
             use '{cmd} -f -f' to override, or 'unlock' and 'prune' or 'remove' to clear"
        );
    } else {
        eprintln!(
            "fatal: '{shown}' is a missing but already registered worktree;\n\
             use '{cmd} -f' to override, or 'prune' or 'remove' to clear"
        );
    }
    Some(ExitCode::from(128))
}

/// git's `strbuf_add_absolute_path(get_git_common_dir())` with a trailing `/.`
/// stripped — the path form the recorded `gitdir` content is compared against.
fn main_worktree_path(common: &Path) -> Vec<u8> {
    let abs = if common.is_absolute() {
        common.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(common))
            .unwrap_or_else(|_| common.to_path_buf())
    };
    let mut bytes = path_bytes(&abs);
    if bytes.ends_with(b"/.") {
        bytes.truncate(bytes.len() - 2);
    }
    bytes
}

/// Port of `prune_dups()`: sort by (path, main-first, id) and prune every entry
/// whose recorded path duplicates its predecessor's.
fn prune_dups(
    wt_dir: &Path,
    kept: &[(Vec<u8>, Option<String>)],
    show_only: bool,
    verbose: bool,
) {
    let mut sorted: Vec<&(Vec<u8>, Option<String>)> = kept.iter().collect();
    sorted.sort_by(|a, b| match a.0.cmp(&b.0) {
        std::cmp::Ordering::Equal => match (&a.1, &b.1) {
            // The main worktree (`util == NULL`) sorts above linked ones, so it
            // is never the entry chosen for pruning within a duplicate run.
            (None, _) => std::cmp::Ordering::Less,
            (_, None) => std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => x.cmp(y),
        },
        other => other,
    });
    for i in 1..sorted.len() {
        if sorted[i].0 == sorted[i - 1].0 {
            if let Some(id) = &sorted[i].1 {
                prune_worktree(wt_dir, id, "duplicate entry", show_only, verbose);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `git worktree repair`
// ---------------------------------------------------------------------------

fn repair(args: &[String]) -> Result<ExitCode> {
    // `repair`'s only option is `OPT_BOOL(0, "relative-paths", …)`; every other
    // dash-prefixed token is an unknown option.
    let mut paths: Vec<&str> = Vec::new();
    // `use_relative_paths` is a file-scope static seeded from
    // `worktree.useRelativePaths` by `git_worktree_config()`, which the option
    // then overrides.
    let mut relative: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "") => {
                return Ok(super::show_usage(REPAIR_USAGE));
            }
            "--relative-paths" => relative = Some(true),
            "--no-relative-paths" => relative = Some(false),
            "--" => {
                i += 1;
                while i < args.len() {
                    paths.push(args[i].as_str());
                    i += 1;
                }
                break;
            }
            _ if a.starts_with("--") => {
                return usage(
                    Some(&format!("error: unknown option `{}'", &a[2..])),
                    REPAIR_USAGE,
                );
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                let c = a[1..].chars().next().unwrap_or('-');
                return usage(Some(&format!("error: unknown switch `{c}'")), REPAIR_USAGE);
            }
            _ => paths.push(a),
        }
        i += 1;
    }

    let repo = crate::setup::discover()?;
    let common = repo.common_dir().to_path_buf();
    // `git_worktree_config()`: `worktree.useRelativePaths` is the default the
    // `--relative-paths` option overrides.
    let relative = relative.unwrap_or_else(|| {
        repo.config_snapshot()
            .boolean("worktree.useRelativePaths")
            .unwrap_or(false)
    });

    let ignore_case = repo.config_snapshot().boolean("core.ignoreCase").unwrap_or(false);
    let mut rc: i32 = 0;
    // git: `p = ac > 0 ? av : {"."}`.
    let targets: Vec<&str> = if paths.is_empty() { vec!["."] } else { paths };
    for p in targets {
        if let Err(code) = repair_worktree_at_path(&common, Path::new(p), &mut rc, relative, ignore_case) {
            return Ok(code);
        }
    }
    repair_worktrees(&repo, &common, &mut rc, relative)?;

    Ok(if rc != 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// Emit one repair report line, matching git's `report_repair()`:
/// `repair: <msg>: <path>` for a fix, `error: <msg>: <path>` (and exit 1) for a
/// failure.
fn report(rc: &mut i32, iserr: bool, path: &Path, msg: &str) {
    if iserr {
        eprintln!("error: {}: {}", msg, path_to_string(path));
        *rc = 1;
    } else {
        eprintln!("repair: {}: {}", msg, path_to_string(path));
    }
}

/// git's `write_file()` for the two worktree callers: `<prefix><value>\n`.
fn write_gitfile(path: &Path, prefix: &[u8], value: &Path) {
    let mut body = Vec::from(prefix);
    body.extend_from_slice(&path_bytes(value));
    body.push(b'\n');
    let _ = std::fs::write(path, body);
}

/// Port of `write_worktree_linking_files()`: rewrite the pair of files that link
/// a worktree to its administrative directory — `<wt>/.git` (`gitdir: <repo>`)
/// and `<repo>/gitdir` (`<wt>/.git`) — either side absolute or relative to the
/// other, per `worktree.useRelativePaths` / `--relative-paths`.
///
/// Relative linking needs the `relativeWorktrees` repository extension, because a
/// git that does not understand it would resolve the relative gitdir against the
/// wrong directory; git upgrades the format to 1 and sets the extension before
/// writing, and so does this.
fn write_worktree_linking_files(common: &Path, dotgit: &Path, gitdir: &Path, relative: bool) {
    // `strbuf_strip_suffix` + `strbuf_realpath` on both sides: `path` is the
    // worktree root, `repo` the administrative directory.
    let path = strip_suffix(dotgit, "/.git");
    let path = gix::path::realpath(&path).unwrap_or(path);
    let repo = strip_suffix(gitdir, "/gitdir");
    let repo = gix::path::realpath(&repo).unwrap_or(repo);

    if relative {
        enable_relative_worktrees(common);
        write_gitfile(gitdir, b"", &relative_path(&path.join(".git"), &repo));
        write_gitfile(dotgit, b"gitdir: ", &relative_path(&repo, &path));
    } else {
        write_gitfile(gitdir, b"", &path.join(".git"));
        write_gitfile(dotgit, b"gitdir: ", &repo);
    }
}

/// `upgrade_repository_format(1)` + `extensions.relativeWorktrees=true`, which
/// git performs before it first writes a relative link. Both land in the
/// *common* config, since the extension describes the repository, not a worktree.
fn enable_relative_worktrees(common: &Path) {
    use gix::config::{File as ConfigFile, Source};

    let path = common.join("config");
    let Ok(mut file) = ConfigFile::from_path_no_includes(path.clone(), Source::Local) else {
        return;
    };
    if file.boolean("extensions.relativeWorktrees").ok().flatten() == Some(true) {
        return;
    }
    if file
        .set_raw_value_by("core", None, "repositoryformatversion", "1")
        .is_err()
        || file
            .set_raw_value_by("extensions", None, "relativeWorktrees", "true")
            .is_err()
    {
        return;
    }
    let tmp = path.with_extension("zvcs-tmp");
    if std::fs::write(&tmp, file.to_bstring()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Remove a trailing `suffix` from a path's bytes (`strbuf_strip_suffix`).
fn strip_suffix(p: &Path, suffix: &str) -> PathBuf {
    let bytes = path_bytes(p);
    let trimmed = match bytes.strip_suffix(suffix.as_bytes()) {
        Some(rest) => rest,
        None => &bytes,
    };
    gix::path::from_byte_slice(trimmed).to_path_buf()
}

/// Port of `relative_path()`: `target` expressed relative to the directory
/// `base`, both already absolute. Components shared with `base` are dropped, each
/// remaining `base` component becomes a `../`, and a `base` that is not a prefix
/// of `target` still resolves because every unmatched component contributes one
/// `../`. git returns `./` when the two are the same path.
pub(super) fn relative_path(target: &Path, base: &Path) -> PathBuf {
    let t: Vec<_> = target.components().collect();
    let b: Vec<_> = base.components().collect();
    let shared = t.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in shared..b.len() {
        out.push("..");
    }
    for c in &t[shared..] {
        out.push(c);
    }
    if out.as_os_str().is_empty() {
        return PathBuf::from("./");
    }
    out
}

/// Port of `repair_worktrees()`: fix each linked worktree's `.git` gitfile
/// (skipping the main worktree, git's `worktrees + 1`).
fn repair_worktrees(repo: &gix::Repository, common: &Path, rc: &mut i32, relative: bool) -> Result<()> {
    // `get_worktrees_internal()` dies where `get_linked_worktree()` does (a `commondir`
    // `strbuf_add_real_path()` cannot resolve); anything else leaves nothing to repair.
    let worktrees = match collect_in_readdir_order(repo, u64::MAX) {
        Ok(worktrees) => worktrees,
        Err(e) if e.is::<crate::fatal::Fatal>() => return Err(e),
        Err(_) => return Ok(()),
    };
    for wt in worktrees.iter().filter(|w| w.is_linked()) {
        if let Some(id) = &wt.id {
            repair_gitfile(common, id, &wt.path, rc, relative);
        }
    }
    Ok(())
}

/// Port of `repair_gitfile()`: rewrite `<wt>/.git` when it is missing, broken,
/// or points somewhere other than `realpath(worktrees/<id>)`.
fn repair_gitfile(common: &Path, id: &str, wt_path: &Path, rc: &mut i32, relative: bool) {
    // A missing checkout can't be repaired.
    if !wt_path.exists() {
        return;
    }
    if !wt_path.is_dir() {
        report(rc, true, wt_path, "not a directory");
        return;
    }
    let admin = common.join("worktrees").join(id);
    let repo_dir = gix::path::realpath(&admin).unwrap_or(admin);
    let dotgit = wt_path.join(".git");

    // git 2.56.0 reads the gitfile with `read_gitfile_raw()` (worktree.c:671-
    // 693), so `dotgit_contents` is the recorded text rather than the resolved
    // directory: an absolute recording is compared as written, a relative one
    // is resolved against the worktree, and the absolute/relative check now
    // sees which form is on disk. A plain `worktree repair` therefore rewrites
    // a relative link as an absolute one, where 2.55.0 — handed an always-
    // absolute realpath — left it alone.
    let repair: Option<&str> = match read_gitfile_raw(&dotgit) {
        Err(GitfileErr::NotAFile) => {
            report(rc, true, wt_path, ".git is not a file");
            return;
        }
        Err(_) => Some(".git file broken"),
        Ok(contents) => {
            let recorded = gix::path::from_byte_slice(&contents);
            let backlink = if recorded.is_absolute() {
                recorded.to_path_buf()
            } else {
                crate::setup::realpath_forgiving(&wt_path.join(recorded))
            };
            if !is_git_dir(&backlink) {
                Some(".git file broken")
            } else if path_bytes(&backlink) != path_bytes(&repo_dir) {
                Some(".git file incorrect")
            } else if relative == recorded.is_absolute() {
                Some(".git file absolute/relative path mismatch")
            } else {
                None
            }
        }
    };
    if let Some(msg) = repair {
        report(rc, false, wt_path, msg);
        write_worktree_linking_files(common, &dotgit, &repo_dir.join("gitdir"), relative);
    }
}

/// Port of `repair_worktree_at_path()`: rewrite `worktrees/<id>/gitdir` when it
/// is unreadable or points somewhere other than `realpath(<path>/.git)`. `Err`
/// carries an exit code for the (rare) fatal case that git reaches via
/// `strbuf_add_real_path()` on a non-resolvable path argument.
fn repair_worktree_at_path(
    common: &Path,
    path: &Path,
    rc: &mut i32,
    relative: bool,
    ignore_case: bool,
) -> Result<(), ExitCode> {
    // is_main_worktree_path(): git realpaths the argument with die-on-error and
    // compares the `/.git`-stripped result against the common dir.
    let target = match gix::path::realpath(path) {
        Ok(t) => t,
        Err(_) => {
            let reason = std::fs::metadata(path)
                .err()
                .map(|e| errno_str(&e))
                .unwrap_or_else(|| "invalid path".to_owned());
            eprintln!("fatal: Invalid path '{}': {}", path_to_string(path), reason);
            return Err(ExitCode::from(128));
        }
    };
    if is_main_worktree(common, &target) {
        return Ok(());
    }

    let dotgit = path.join(".git");
    // `strbuf_realpath(&realdotgit, realdotgit.buf, 0)` tolerates a missing
    // *last* component and nothing before it, so a `<path>` that is not there at
    // all — a typo, or a worktree whose directory has been deleted — fails the
    // resolution and is reported as "not a valid path" rather than reaching the
    // gitfile read and being reported as a repository that could not be located.
    // `gix::path::realpath` resolves the missing parent happily, so the parent is
    // tested here.
    let realdotgit = match gix::path::realpath(&dotgit) {
        Ok(r) if std::fs::metadata(path).is_ok() => r,
        // strbuf_realpath(die_on_error=0): reported, not fatal.
        _ => {
            report(rc, true, path, "not a valid path");
            return Ok(());
        }
    };

    // `infer_backlink()` then `strbuf_realpath_forgiving()` (worktree.c:859-860): the
    // `worktrees/<id>` of *this* repository named by the id the `.git` file records.
    let inferred = infer_backlink(common, &realdotgit).map(|p| gix::path::realpath(&p).unwrap_or(p));
    let backlink = match read_gitfile(&realdotgit) {
        Err(GitfileErr::NotAFile) => {
            report(
                rc,
                true,
                &realdotgit,
                "unable to locate repository; .git is not a file",
            );
            return Ok(());
        }
        // Both trees moved: infer the backlink from the recorded id.
        Err(GitfileErr::NotARepo) => match inferred.clone() {
            Some(b) => b,
            None => {
                report(
                    rc,
                    true,
                    &realdotgit,
                    "unable to locate repository; .git file does not reference a repository",
                );
                return Ok(());
            }
        },
        Err(_) => {
            report(
                rc,
                true,
                &realdotgit,
                "unable to locate repository; .git file broken",
            );
            return Ok(());
        }
        Ok(b) => b,
    };

    // A main and linked worktree *copied* as a unit leave the copy's `.git` naming the
    // original repository; the inferred `worktrees/<id>` of this one wins (worktree.c:888-904).
    let backlink = match inferred {
        Some(inferred) if !fspathcmp(&path_to_string(&backlink), &path_to_string(&inferred), ignore_case) => inferred,
        _ => backlink,
    };
    let gitdir = backlink.join("gitdir");
    let repair: Option<&str> = match std::fs::read(&gitdir) {
        Err(_) => Some("gitdir unreadable"),
        // Unlike the `.git`-file side, this compares the *raw* recorded bytes
        // (`strbuf_read_file`), so `use_relative_paths == is_absolute_path(…)`
        // really does detect a link written the other way round.
        Ok(old) if relative == gix::path::from_byte_slice(rtrim(&old)).is_absolute() => {
            Some("gitdir absolute/relative path mismatch")
        }
        Ok(old) => {
            // A relative recording is resolved against the administrative
            // directory before it is compared.
            let recorded = gix::path::from_byte_slice(rtrim(&old)).to_path_buf();
            let resolved = if recorded.is_absolute() {
                recorded
            } else {
                let joined = backlink.join(&recorded);
                gix::path::realpath(&joined).unwrap_or(joined)
            };
            if !fspathcmp(&path_to_string(&resolved), &path_to_string(&realdotgit), ignore_case) {
                Some("gitdir incorrect")
            } else {
                None
            }
        }
    };
    if let Some(msg) = repair {
        report(rc, false, &gitdir, msg);
        write_worktree_linking_files(common, &realdotgit, &gitdir, relative);
    }
    Ok(())
}

/// Port of `is_main_worktree_path()`: compare the `/.git`-stripped realpaths of
/// the (already resolved) argument and the common dir.
fn is_main_worktree(common: &Path, target_realpath: &Path) -> bool {
    let main = gix::path::realpath(common).unwrap_or_else(|_| common.to_path_buf());
    strip_dotgit(target_realpath) == strip_dotgit(&main)
}

/// Remove a trailing `/.git` from a path's bytes, as `strbuf_strip_suffix()`.
fn strip_dotgit(p: &Path) -> Vec<u8> {
    let mut bytes = path_bytes(p);
    if bytes.ends_with(b"/.git") {
        bytes.truncate(bytes.len() - 5);
    }
    bytes
}

/// Port of `infer_backlink()`: read the `<id>` out of a `gitdir: …/<id>` file
/// and return `worktrees/<id>` when that administrative directory exists.
fn infer_backlink(common: &Path, gitfile: &Path) -> Option<PathBuf> {
    let actual = std::fs::read(gitfile).ok()?;
    if !actual.starts_with(b"gitdir:") {
        return None;
    }
    let last = actual.iter().rposition(|&b| b == b'/')?;
    let id = rtrim(&actual[last + 1..]);
    if id.is_empty() {
        return None;
    }
    let inferred = common.join("worktrees").join(gix::path::from_byte_slice(id));
    inferred.is_dir().then_some(inferred)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a unique scratch directory under the system temp dir.
    fn scratch(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        p.push(format!("zvcs-wt-{tag}-{nonce}-{}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    // Verified against git worktree.c `should_prune_worktree()`: an
    // administrative directory with no `gitdir` file prunes with this exact
    // reason.
    #[test]
    fn should_prune_missing_gitdir_file() {
        let dir = scratch("nogitdir");
        let admin = dir.join("wt");
        std::fs::create_dir_all(&admin).unwrap();
        match should_prune(&admin, u64::MAX) {
            PruneCheck::Prune(r) => assert_eq!(r, "gitdir file does not exist"),
            _ => panic!("expected prune"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    // An empty (all-whitespace) `gitdir` file is `invalid gitdir file`.
    #[test]
    fn should_prune_empty_gitdir_file() {
        let dir = scratch("emptygitdir");
        let admin = dir.join("wt");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("gitdir"), b"\n").unwrap();
        match should_prune(&admin, u64::MAX) {
            PruneCheck::Prune(r) => assert_eq!(r, "invalid gitdir file"),
            _ => panic!("expected prune"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    // A `gitdir` file naming a non-existent `.git` entry prunes with the
    // location reason once the (missing) index counts as stale under the default
    // TIME_MAX threshold.
    #[test]
    fn should_prune_dangling_gitdir_target() {
        let dir = scratch("dangling");
        let admin = dir.join("wt");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("gitdir"), b"/no/such/place/.git\n").unwrap();
        match should_prune(&admin, u64::MAX) {
            PruneCheck::Prune(r) => {
                assert_eq!(r, "gitdir file points to non-existent location")
            }
            _ => panic!("expected prune"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    // A `gitdir` file whose `.git` target still exists is kept, and the recorded
    // path is surfaced for duplicate detection.
    #[test]
    fn should_keep_live_gitdir_target() {
        let dir = scratch("live");
        let admin = dir.join("wt");
        std::fs::create_dir_all(&admin).unwrap();
        let live = dir.join("checkout.git");
        std::fs::create_dir_all(&live).unwrap();
        let recorded = path_bytes(&live);
        let mut file = recorded.clone();
        file.push(b'\n');
        std::fs::write(admin.join("gitdir"), &file).unwrap();
        match should_prune(&admin, u64::MAX) {
            PruneCheck::Keep(Some(p)) => assert_eq!(p, recorded),
            _ => panic!("expected keep with recorded path"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    // read_gitfile classifies a file lacking the `gitdir: ` prefix as an invalid
    // format, and a bare `gitdir: ` with no payload as having no path — the two
    // error codes git's `read_gitfile_gently()` returns before any repo probe.
    #[test]
    fn read_gitfile_format_errors() {
        let dir = scratch("gitfile");
        let bad = dir.join("bad");
        std::fs::write(&bad, b"garbage\n").unwrap();
        assert!(read_gitfile(&bad) == Err(GitfileErr::InvalidFormat));

        let empty = dir.join("empty");
        std::fs::write(&empty, b"gitdir: \n").unwrap();
        assert!(read_gitfile(&empty) == Err(GitfileErr::NoPath));

        let missing = dir.join("missing");
        assert!(read_gitfile(&missing) == Err(GitfileErr::StatFailed));
        std::fs::remove_dir_all(&dir).ok();
    }

    // strbuf_strip_suffix("/.git") and the main-worktree "/." trim.
    #[test]
    fn path_suffix_trims_match_git() {
        assert_eq!(strip_dotgit(Path::new("/a/b/.git")), b"/a/b".to_vec());
        assert_eq!(strip_dotgit(Path::new("/a/b")), b"/a/b".to_vec());
    }
}

// ---------------------------------------------------------------------------
// `git worktree add`
// ---------------------------------------------------------------------------

/// What `add_worktree()` was asked to attach.
enum Start {
    /// Check out an existing branch, attaching the new worktree's `HEAD` to it. The string is
    /// the operand as typed, which the `Preparing worktree` line quotes.
    Branch(FullName, ObjectId, String),
    /// `-b`/`-B`, or the DWIM branch named after the directory. `from` is the start
    /// point as the caller spelled it (`HEAD` when none was given), which is what the
    /// branch's `branch: Created from <x>` reflog line names.
    NewBranch { name: FullName, oid: ObjectId, force: bool, from: String },
    /// `--detach`, or a commit-ish that is not a branch.
    Detached(ObjectId),
    /// `--orphan`: `HEAD` names a branch that does not exist yet, and nothing is checked out.
    /// git creates no ref here — the branch comes into being with the worktree's first commit.
    Orphan(FullName),
}

impl Start {
    fn oid(&self) -> ObjectId {
        match self {
            Start::Branch(_, oid, _) | Start::Detached(oid) => *oid,
            Start::NewBranch { oid, .. } => *oid,
            // An unborn `HEAD` has no commit; every use of this value is skipped for `Orphan`.
            Start::Orphan(_) => ObjectId::null(gix::hash::Kind::Sha1),
        }
    }

    /// The parenthesised text of the `Preparing worktree (…)` line.
    fn preparing(&self, repo: &gix::Repository) -> String {
        match self {
            // `"checking out '%s'", branch`: the operand as typed, so `@{-1}` stays `@{-1}`
            // (builtin/worktree.c:651-655).
            Start::Branch(_, _, typed) => format!("checking out '{typed}'"),
            // `print_preparing_worktree_line()`: `-B` looks the branch up, and an existing one is
            // announced as a reset naming the commit it is about to leave
            // (builtin/worktree.c:640-647).
            Start::NewBranch { name, force, .. } => {
                let short = name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/").to_string();
                let existing = force
                    .then(|| repo.try_find_reference(name.as_ref()).ok().flatten())
                    .flatten()
                    .and_then(|mut r| r.peel_to_id_in_place().ok().map(|id| id.detach()));
                match existing {
                    Some(oid) => format!("resetting branch '{short}'; was at {}", abbrev(repo, oid)),
                    None => format!("new branch '{short}'"),
                }
            }
            Start::Detached(oid) => format!("detached HEAD {}", abbrev(repo, *oid)),
            // `--orphan` reaches `print_preparing_worktree_line()` with `new_branch` set and no
            // force, so it prints the same line `-b` does (builtin/worktree.c:648).
            Start::Orphan(name) => format!(
                "new branch '{}'",
                name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/")
            ),
        }
    }
}

/// Port of `worktree_basename()` (builtin/worktree.c:296): trailing separators are dropped and
/// what follows the last remaining one is the name. It is plain text, not a path component —
/// `worktree add .` therefore asks for a branch called `.`, which the `git branch` child refuses,
/// where `Path::file_name()` answers `None` and would silently ask for an empty name.
fn worktree_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(std::path::is_separator);
    match trimmed.rfind(std::path::is_separator) {
        Some(sep) => &trimmed[sep + 1..],
        None => trimmed,
    }
}

/// `find_unique_abbrev()` for the two messages that carry one.
fn abbrev(repo: &gix::Repository, oid: ObjectId) -> String {
    oid.attach(repo)
        .shorten()
        .map(|p| p.to_string())
        .unwrap_or_else(|_| oid.to_hex_with_len(7).to_string())
}

/// `git worktree add [-f] [--detach] [--[no-]checkout] [(-b|-B) <branch>] <path> [<commit-ish>]`
///
/// Ported from `builtin/worktree.c`'s `add()` / `add_worktree()`. The steps are
/// git's, in git's order, because the messages interleave with them: the
/// `Preparing worktree (…)` line is printed *before* the branch-in-use check, so a
/// refused add still announces what it was about to do.
fn add(args: &[String]) -> Result<ExitCode> {
    let mut new_branch: Option<String> = None;
    let mut force_branch = false;
    // git keeps `-b` and `-B` in two `OPT_STRING` slots (`new_branch` and
    // `new_branch_force`) and only merges them after the conflict check below, so
    // whether each *spelling* was seen is what that check reads — `-b x -b y` is
    // last-one-wins while `-b x -B y` is fatal.
    let mut saw_new_branch = false;
    let mut saw_new_branch_force = false;
    let mut detach = false;
    // `OPT__FORCE(&opts.force, …)`: a count, since `check_candidate_path()` wants `-f -f` for a
    // missing but locked destination.
    let mut force_count = 0usize;
    let mut checkout = true;
    let mut quiet = false;
    let mut lock_it = false;
    let mut lock_reason: Option<String> = None;
    // `--track` / `--no-track`; `None` when neither was given.
    let mut opt_track: Option<bool> = None;
    let mut orphan = false;
    // `worktree.guessRemote`, which `--[no-]guess-remote` then overrides
    // (worktree.c:131, :138-139, :823).
    let mut guess_remote: Option<bool> = None;
    // `--[no-]relative-paths` over `worktree.useRelativePaths`, resolved once the repository is
    // open below.
    let mut relative_paths: Option<bool> = None;
    let mut positional: Vec<&str> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "fdq") => {
                return Ok(super::show_usage(ADD_USAGE));
            }
            "-b" | "-B" => {
                let Some(v) = args.get(i + 1) else {
                    return Ok(crate::parseopt::requires_value(crate::parseopt::OptName::Short(a[1..].chars().next().unwrap_or('-'))));
                };
                new_branch = Some(v.clone());
                force_branch = a == "-B";
                if force_branch {
                    saw_new_branch_force = true;
                } else {
                    saw_new_branch = true;
                }
                i += 1;
            }
            "-d" | "--detach" => detach = true,
            "--no-detach" => detach = false,
| "--detach" => detach = true,
            "-f" | "--force" => force_count += 1,
            "--no-force" => force_count = 0,
            "--checkout" => checkout = true,
            "--no-checkout" => checkout = false,
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "--lock" => lock_it = true,
            "--no-lock" => lock_it = false,
            // `OPT_STRING`'s unset sense clears the value (parse-options.c `get_value()`).
            "--no-reason" => lock_reason = None,
| "--quiet" => quiet = true,
            "--lock" => lock_it = true,
            "--reason" => {
                let Some(v) = args.get(i + 1) else {
                    return Ok(crate::parseopt::requires_value(crate::parseopt::OptName::Long("reason")));
                };
                lock_reason = Some(v.clone());
                i += 1;
            }
            // `OPT_PASSTHRU(0, "track", …, PARSE_OPT_NOARG | PARSE_OPT_OPTARG)`
            // (worktree.c:819-821): the spelling is captured and pushed onto the
            // child `git branch`'s command line verbatim. `NOARG` is what makes
            // `--track=direct` an error rather than a mode selector, so only the
            // two bare forms reach the child.
            "--track" => opt_track = Some(true),
            "--no-track" => opt_track = Some(false),
            s if s.starts_with("--track=") => {
                // parse-options answers this one itself, with no usage block.
                eprintln!("error: option `track' takes no value");
                return Ok(ExitCode::from(129));
            }
            // Deferred rather than refused here: git checks `--orphan` against
            // `--track` first (worktree.c:839-841) and reports the *combination*,
            // so the refusal for `--orphan` alone has to wait until both are known.
            "--orphan" => orphan = true,
            "--no-orphan" => orphan = false,
            // `OPT_BOOL(0, "guess-remote", &guess_remote, …)` (worktree.c:823)
            // writes the same variable `worktree.guessRemote` initialised, so
            // the command line is simply the last word.
            "--guess-remote" => guess_remote = Some(true),
            "--no-guess-remote" => guess_remote = Some(false),
            // `OPT_BOOL(0, "relative-paths", &opts.relative_paths, …)` (worktree.c:824), which
            // `worktree.useRelativePaths` initialises.
            "--relative-paths" => relative_paths = Some(true),
            "--no-relative-paths" => relative_paths = Some(false),
            // `add()` calls `parse_options()` without `PARSE_OPT_KEEP_DASHDASH`,
            // so `--` is consumed and everything after it is a non-option
            // argument. Three of those is `ac > 2`, which is the usage block —
            // not an unknown option named by the empty string.
            "--" => {
                positional.extend(args[i + 1..].iter().map(String::as_str));
                break;
            }
            // Named as parse-options names it: a long one keeps whatever
            // followed its `=`, a short one is reported as a switch by its first
            // character alone.
            s if s.starts_with('-') && s.len() > 1 => {
                return Ok(super::unknown_option(s, ADD_USAGE))
            }
            s => positional.push(s),
        }
        i += 1;
    }

    let force = force_count > 0;

    // `if (!!opts.detach + !!new_branch + !!new_branch_force > 1)` (worktree.c:836),
    // the very first check `add()` makes — ahead of every `--orphan` combination,
    // measured against git 2.50.1: `worktree add --orphan --detach -b x p` reports
    // this one, not the `--orphan`/`--detach` pair below.
    if u8::from(detach) + u8::from(saw_new_branch) + u8::from(saw_new_branch_force) > 1 {
        eprintln!("fatal: options '-b', '-B', and '--detach' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // worktree.c:839-841, ahead of every other check and of the `Preparing
    // worktree` line: the combination is reported even when `--no-track` was the
    // spelling given, because the message names the option, not the mode.
    if orphan && opt_track.is_some() {
        eprintln!("fatal: options '--orphan' and '--track' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // worktree.c:836-847, in git's order and with git's wording. `--detach` is checked before
    // `--track` (which was answered above), then `--no-checkout`, then a `<commit-ish>`: an
    // unborn branch has nothing to detach from, nothing to withhold from the worktree, and no
    // start point to accept.
    if orphan && detach {
        eprintln!("fatal: options '--orphan' and '--detach' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    if orphan && !checkout {
        eprintln!("fatal: options '--orphan' and '--no-checkout' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    if orphan && positional.len() == 2 {
        eprintln!("fatal: option '--orphan' and commit-ish cannot be used together");
        return Ok(ExitCode::from(128));
    }

    // worktree.c:848-849, after every `--orphan` pairing and before the argument
    // count is looked at: `--reason` is only ever the text `--lock` writes into
    // the administrative `locked` file, so on its own it is refused rather than
    // quietly dropped.
    if lock_reason.is_some() && !lock_it {
        eprintln!("fatal: the option '--reason' requires '--lock'");
        return Ok(ExitCode::from(128));
    }

    // `if (ac < 1 || ac > 2) usage_with_options(…)` (worktree.c:643) — the block
    // alone, no `error:` line, for either side of the range.
    if positional.len() > 2 {
        return usage(None, ADD_USAGE);
    }
    let Some(path_arg) = positional.first().copied() else {
        return usage(None, ADD_USAGE);
    };
    // `if (!strcmp(branch, "-")) branch = "@{-1}";` (builtin/worktree.c:891-892).
    let commit_ish = positional.get(1).map(|b| if *b == "-" { "@{-1}" } else { *b });

    let repo = crate::setup::discover()?;
    let common = gix::path::realpath(repo.common_dir())?;
    let path = PathBuf::from(path_arg);

    // `add()`: with no `<commit-ish>` and no `-b`, git invents a branch named
    // after the final path component.
    let dwim_name = worktree_basename(path_arg).to_owned();

    // `add()` puts the `<commit-ish>` through `lookup_commit_reference_by_name()`
    // — and so through `get_oid_basic()` — at four points, each of which warns:
    // builtin/worktree.c:904 (the `ac == 2` arm, which `--detach` skips), :918,
    // `print_preparing_worktree_line()`:641/:657, and `add_worktree()`:490. Stock
    // prints `warning: refname 'dup' is ambiguous.` three times for
    // `git worktree add <path> dup`, whichever of `--detach`/`-b` is in play.
    // ```c
    // if (new_branch_force) {
    //         new_branch = new_branch_force;
    //         if (!opts.force && !strbuf_check_branch_ref(&symref, new_branch) &&
    //             ref_exists(symref.buf))
    //                 die_if_checked_out(symref.buf, 0);
    // }
    // ```
    // worktree.c:659-666 — `-B` is the one spelling that would *reset* a branch
    // another worktree has checked out, so it is refused here, before the DWIM
    // lookups and before `print_preparing_worktree_line()`. `-b` needs no such
    // check: it refuses an existing branch outright.
    if force_branch && !force {
        if let Some(name) = new_branch.as_deref() {
            if let Ok(full) = FullName::try_from(format!("refs/heads/{name}")) {
                if repo.try_find_reference(full.as_bstr()).ok().flatten().is_some() {
                    if let Some(other) = checked_out_in(&repo, &full)? {
                        eprintln!(
                            "fatal: '{name}' is already used by worktree at '{}'",
                            path_to_string(&other)
                        );
                        return Ok(ExitCode::from(128));
                    }
                }
            }
        }
    }

    // ```c
    // } else if (ac == 2 && new_branch) {
    //         if (!strcmp(branch, "HEAD"))
    //                 can_use_local_refs(&opts);
    // } else if (ac == 2) {
    //         commit = lookup_commit_reference_by_name(branch);
    //         if (!commit) {
    //                 remote = unique_tracking_name(branch, &oid, &num_matches,
    //                                               &matched_remote_names);
    //                 if (remote) {
    //                         new_branch = branch;
    //                         branch = new_branch_to_free = remote;
    //                 } else if (num_matches > 1) {
    //                         … advise_disambiguating_remotes(path, branch, …);
    //                         die(_("'%s' matched multiple (%d) remote tracking branches"), …);
    //                 }
    //         }
    // ```
    //
    // (git 2.56.0 builtin/worktree.c:928-956.) A `<commit-ish>` that names no commit
    // but a branch on one remote becomes `-b <name> <remote-tracking ref>`, which the
    // child `git branch` then sets up to track. 2.56 split off the `new_branch` arm:
    // through 2.55 the guess also ran under an explicit `-b`/`-B` and replaced the
    // name given there with the guessed one. Two remotes carrying it, with
    // `checkout.defaultRemote` naming neither, is now refused rather than left to
    // fail as `invalid reference`.
    let remote_start = match commit_ish {
        Some(spec) if new_branch.is_none() && !detach && !orphan && !names_a_commit(&repo, spec) => {
            let found = unique_tracking_name(&repo, spec)?;
            if found.dst.is_none() && found.remote_names.len() > 1 {
                return Ok(ambiguous_remote_branch(&repo, quiet, path_arg, spec, &found.remote_names));
            }
            found.dst
        }
        _ => None,
    };
    let (new_branch, commit_ish) = match (remote_start.as_deref(), commit_ish) {
        (Some(dst), Some(spec)) => (Some(spec.to_owned()), Some(dst)),
        _ => (new_branch, commit_ish),
    };

    // `dwim_branch()` (builtin/worktree.c:765-778) hands back the basename itself when
    // `refs/heads/<basename>` exists, and `add()` makes it `branch` (worktree.c:890-892): every
    // later `lookup_commit_reference_by_name(branch)` asks about that name, not `HEAD`.
    let dwim_existing = commit_ish.is_none()
        && new_branch.is_none()
        && !detach
        && !orphan
        && super::branch::valid_branch_name(&dwim_name)
        && repo.try_find_reference(format!("refs/heads/{dwim_name}").as_str()).ok().flatten().is_some();
    let branch_arg = if dwim_existing { dwim_name.as_str() } else { commit_ish.unwrap_or("HEAD") };
    if commit_ish.is_some() && !detach {
        crate::objname::warn_ambiguous_refname(&repo, branch_arg);
    }
    crate::objname::warn_ambiguous_refname(&repo, branch_arg);

    // `dwim_branch()` (worktree.c:767-789), the `ac < 2` arm's guess. With no
    // `<commit-ish>`, no `-b` and no `--detach`, git names the new branch after
    // the directory — and if **`worktree.guessRemote`** (or `--guess-remote`) is
    // on and no local branch of that name exists, it starts that branch from the
    // one remote-tracking branch whose name matches, making it the upstream:
    //
    // ```c
    // *new_branch = branchname;
    // if (guess_remote) {
    //         remote = unique_tracking_name(*new_branch, &oid, &num_matches,
    //                                       &matched_remote_names);
    //         if (!remote && num_matches > 1) {
    //                 … advise_disambiguating_remotes(path, *new_branch, …);
    //                 die(_("'%s' matched multiple (%d) remote tracking branches"), …);
    //         }
    //         return remote;
    // }
    // ```
    //
    // (git 2.56.0 builtin/worktree.c:798-818.) The setting only reaches this one
    // decision. It cannot move an explicit `<commit-ish>` (the `ac == 2` arm above
    // guesses unconditionally) and it cannot apply once `-b` named the branch, or
    // under `--orphan`, whose arm comes first in `add()`'s chain.
    let guess_remote = guess_remote.unwrap_or_else(|| {
        repo.config_snapshot().boolean("worktree.guessRemote").unwrap_or(false)
    });
    let guessed_start = if guess_remote
        && commit_ish.is_none()
        && new_branch.is_none()
        && !detach
        && !orphan
        && !dwim_name.is_empty()
        && repo
            .try_find_reference(format!("refs/heads/{dwim_name}").as_str())
            .ok()
            .flatten()
            .is_none()
    {
        let found = unique_tracking_name(&repo, &dwim_name)?;
        if found.dst.is_none() && found.remote_names.len() > 1 {
            return Ok(ambiguous_remote_branch(&repo, quiet, path_arg, &dwim_name, &found.remote_names));
        }
        found.dst
    } else {
        None
    };

    // worktree.c:877-912, `add()`'s DWIM chain. Every arm that can end up with no
    // start point consults `can_use_local_refs()` — the two `ac < 2` arms through
    // `dwim_orphan()`, `--detach` and an explicit `HEAD` directly — so the
    // `HEAD points to an invalid (or orphaned) reference.` warning is emitted
    // here, once, ahead of the `Preparing worktree` line. The explicit `--orphan`
    // arms (worktree.c:877-882) ask nothing, which is why this whole block is
    // skipped for them.
    if !orphan {
        if detach {
            // worktree.c:883-885.
            if branch_arg == "HEAD" {
                can_use_local_refs(&repo, quiet)?;
            }
        } else if commit_ish.is_none() {
            // worktree.c:886-898. `-b` takes `dwim_orphan(…, remote = 0)`
            // unconditionally; the bare form runs `dwim_branch()` first and only
            // asks when that found nothing — an existing local branch of the
            // path's name, or the remote-tracking branch `--guess-remote` picked,
            // is a source branch and settles it.
            let dwim_branch_found = new_branch.is_none()
                && (guessed_start.is_some()
                    || repo
                        .try_find_reference(format!("refs/heads/{dwim_name}").as_str())
                        .ok()
                        .flatten()
                        .is_some());
            if !dwim_branch_found {
                match dwim_orphan(
                    &repo,
                    quiet,
                    force,
                    guess_remote,
                    opt_track.is_some(),
                    checkout,
                    new_branch.is_none(),
                )? {
                    DwimOrphan::No => {}
                    DwimOrphan::Yes => orphan = true,
                    DwimOrphan::Fatal => return Ok(ExitCode::from(128)),
                }
            }
        } else if branch_arg == "HEAD" {
            // worktree.c:910-911: the `ac == 2` arm asks the same question when
            // the `<commit-ish>` spelled out is `HEAD`.
            can_use_local_refs(&repo, quiet)?;
        }
    }

    // worktree.c:919-930, the floor every `add` passes through before anything is
    // created: `if (!opts.orphan && !lookup_commit_reference_by_name(branch))` is
    // `die(_("invalid reference: %s"), branch)`, and `attempt_hint = !opts.quiet &&
    // (ac < 2)` decides whether the `advice.worktreeAddOrphan` hint is offered
    // first. The hint is for the DWIM forms only: with an explicit `<commit-ish>`
    // that does not resolve, the user named something that does not exist rather
    // than reaching for an unborn branch.
    // The branch this add will ask `git branch` to create, if it asks for one at all: `-b`/`-B`,
    // or — with no `<commit-ish>` and no `--detach` — the DWIM name taken from the path. A name
    // the child would refuse is reported by the child, after the `Preparing worktree` line that
    // `add()` prints before running it, so `git worktree add .` announces the branch `.` and only
    // then says it is not a valid one.
    let intended_new_branch = new_branch
        .clone()
        .or_else(|| (commit_ish.is_none() && !detach).then(|| dwim_name.clone()));
    if let Some(name) = intended_new_branch.as_deref() {
        if !super::branch::valid_branch_name(name) {
            if !quiet {
                eprintln!("Preparing worktree (new branch '{name}')");
            }
            // `--orphan` runs no `git branch` child: `make_worktree_orphan()` calls
            // `validate_new_branchname()` in-process, whose `validate_branchname()` exits
            // with `die_message()`'s 128 (worktree.c:409-415, branch.c:373-382).
            if orphan {
                eprintln!("fatal: '{name}' is not a valid branch name");
                crate::advice::Advice::RefSyntax.advise_in(&repo, "See 'git help check-ref-format'");
                return Ok(ExitCode::from(128));
            }
            // The child `git branch <name> <start>` parses an option-shaped name as an option
            // before it could validate it as a branch name.
            if let Some(code) = super::branch::child_branch_option_rejection(&repo, name) {
                return Ok(code);
            }
            if let Some(code) = super::branch::child_branch_invalid_name(&repo, name) {
                return Ok(code);
            }
        }
    }

    // `--orphan` names a branch that does not exist yet — `-b`'s name, or the path's last
    // component (worktree.c:877-882) — and skips the `lookup_commit_reference_by_name()` floor
    // below, which is what `!opts.orphan &&` in the C guard says.
    let orphan_start = if orphan {
        let name = new_branch.clone().unwrap_or_else(|| dwim_name.clone());
        Some(Start::Orphan(FullName::try_from(format!("refs/heads/{name}"))?))
    } else {
        None
    };
    let start = match orphan_start {
        Some(start) => start,
        None => match resolve_start(&repo, new_branch.as_deref(), force_branch, detach, commit_ish, &dwim_name, guessed_start.as_deref()) {
            Ok(start) => start,
            // worktree.c:919-930 is unconditional once `--orphan` was neither
            // given nor inferred: whatever the start point was meant to be, it
            // does not resolve.
            Err(_) => {
                return invalid_reference(
                    &repo,
                    branch_arg,
                    path_arg,
                    new_branch.as_deref(),
                    quiet,
                    commit_ish.is_none(),
                )
            }
        },
    };

    // `print_preparing_worktree_line()` looks a name up only on the two arms that
    // need an id for the message — `-B` (the branch being reset) and the detached
    // one. `-b`, and the "checking out '<branch>'" arm `check_branch_ref()` takes
    // when `refs/heads/<branch>` exists and `--detach` was not asked for, print a
    // name they already have:
    //
    // ```c
    // if (force_new_branch)  { commit = lookup_commit_reference_by_name(new_branch); … }
    // else if (new_branch)   { … }
    // else {
    //         if (!detach && !check_branch_ref(&s, branch) && refs_ref_exists(…, s.buf))
    //                 … /* "checking out '%s'" */
    //         else { commit = lookup_commit_reference_by_name(branch); … }
    // }
    // ```
    // `check_branch_ref()` is `strbuf_check_branch_ref()`, which *returns* non-zero
    // for a name `refs/heads/<name>` may not be built from — the `!check_branch_ref(…)`
    // guard then simply falls through to the detached arm. A `<commit-ish>` that is a
    // revision expression (`HEAD~1`, `main@{1}`) is exactly that case, so the invalid
    // ref name has to answer "no branch", never propagate as an error.
    let branch_ref_exists = check_branch_ref(&repo, branch_arg)?
        .is_some_and(|full| repo.try_find_reference(full.as_str()).ok().flatten().is_some());
    if force_branch {
        if let Some(name) = new_branch.as_deref() {
            crate::objname::warn_ambiguous_refname(&repo, name);
        }
    } else if new_branch.is_none() && (detach || !branch_ref_exists) {
        crate::objname::warn_ambiguous_refname(&repo, branch_arg);
    }

    if !quiet {
        eprintln!("Preparing worktree ({})", start.preparing(&repo));
    }

    // worktree.c:951-952. The `--[no-]track` passthru only means anything to the
    // child `git branch`, so with no branch to create there is nothing to hand it
    // to. This sits *after* the `Preparing worktree` line, which is where stock
    // prints it — the DWIM branch named after the path counts as a new branch, so
    // this fires only when a `<commit-ish>` named an existing branch or a commit.
    if opt_track.is_some() && !matches!(start, Start::NewBranch { .. }) {
        eprintln!("fatal: --[no-]track can only be used if a new branch is created");
        return Ok(ExitCode::from(128));
    }

    // The `-b` branch is created by a child `git branch <name> <commit>`, so an
    // option-shaped name is refused by that child — after the line above has
    // already been printed, and with `git branch`'s usage block. The child's
    // failure surfaces as 255 and nothing is left behind. Without this,
    // `git worktree add -b --zzbogus <path>` created `refs/heads/--zzbogus`
    // *and* a checked-out worktree from a typo.
    if let Start::NewBranch { name, .. } = &start {
        let short = name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/").to_string();
        if let Some(code) = super::branch::child_branch_option_rejection(&repo, &short) {
            return Ok(code);
        }
        // That child is `git branch <new> <branch>`, so `create_branch()` →
        // `dwim_branch_start()` (branch.c:552,562-582) resolves the start-point
        // once more — another `warning: refname … is ambiguous.` — and refuses a
        // name more than one ref answers to. `run_command()` failing here is
        // `return -1`, which `git` reports as 255.
        crate::objname::warn_ambiguous_refname(&repo, branch_arg);
        if super::rev_parse::dwim_ref_matches(&repo, branch_arg).len() > 1 {
            eprintln!("fatal: ambiguous object name: '{branch_arg}'");
            return Ok(ExitCode::from(255));
        }
    }

    // `validate_new_branchname()` runs before a single directory is made, so a
    // `-b` naming an existing branch leaves nothing behind. git reports it through
    // a failed child process, which is why the status is 255 rather than `die()`'s
    // 128.
    if let Start::NewBranch { name, force, .. } = &start {
        let exists = repo.try_find_reference(name.as_bstr())?.is_some();
        let short = name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/").to_string();
        if !force && exists {
            eprintln!("fatal: a branch named '{short}' already exists");
            return Ok(ExitCode::from(255));
        }
        // The child's `git branch --force` reaches the same `validate_new_branchname()`,
        // which refuses a branch any worktree holds (branch.c:515-518). `add()` itself
        // ran `die_if_checked_out()` for `-B` only without `-f` (worktree.c:897-904).
        if *force && exists {
            if let Some(path) = branch_checked_out(&repo, &name.as_bstr().to_str_lossy())? {
                eprintln!(
                    "fatal: cannot force update the branch '{short}' used by worktree at '{}'",
                    path_to_string(&path)
                );
                return Ok(ExitCode::from(255));
            }
        }
    }

    // `-b`/`-B` creates the branch through a child `git branch` in `add()` (worktree.c:936-950),
    // which runs *before* `add_worktree()` looks at the destination — so a `worktree add <name>`
    // that dies on an occupied path still leaves `refs/heads/<name>` behind, and repeating the
    // command then fails on the branch instead.
    if let Start::NewBranch { name, oid, force, from } = &start {
        // The child starts where `add()` stands, at the top of the work tree, so its
        // `setup_git_directory()` exports an empty `GIT_PREFIX` (setup.c:2117-2124).
        let branch_child = crate::setup::ChildSetup { setup: None, prefix: Vec::new() };
        crate::setup::as_child(repo.git_dir(), branch_child, || create_branch(&repo, name, *oid, *force, from))?;
        // The child `git branch <new> <start> [<opt_track>]` sets the upstream after
        // it writes the ref, and its `branch '<n>' set up to track '<u>'.` lands on
        // stdout between the `Preparing worktree` line and the checkout's
        // `HEAD is now at …`. `super::branch` owns the decision so this cannot
        // drift from `git branch`'s own.
        //
        // Unconditional, not gated on `opt_track`: with no passthru the child still
        // runs, and `branch.autoSetupMerge = always` makes it track the start point.
        // Skipping this when no flag was given left `worktree add -b` under that
        // config with no upstream where git writes one.
        {
            let track = opt_track;
            let short = name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/").to_string();
            // The start point as a ref, which is what tracking is derived from:
            // `HEAD` resolves through the symref, anything else has to name a ref
            // for there to be an upstream at all.
            let start_ref: Option<gix::bstr::BString> = if from == "HEAD" {
                repo.head_name()?.map(|n| n.as_bstr().to_owned())
            } else {
                repo.try_find_reference(from.as_str())
                    .ok()
                    .flatten()
                    .map(|r| r.name().as_bstr().to_owned())
            };
            if let Some(code) = super::branch::worktree_tracking(
                &repo,
                &short,
                start_ref.as_ref().map(|b| b.as_ref()),
                from,
                track,
                quiet,
            )? {
                return Ok(code);
            }
        }
    }

    // `add_worktree()` (worktree.c:478-488): `check_candidate_path()` first — whose opening
    // `file_exists() && !is_empty_dir()` refusal no `--force` overrides — then, for a
    // `<commit-ish>` that is a branch, `die_if_checked_out()`. An occupied destination is
    // therefore reported ahead of a branch that is checked out elsewhere.
    let worktrees = collect(&repo, u64::MAX)?;
    if let Some(code) = check_candidate_path(&common, &worktrees, &path, path_arg, force_count, "add") {
        return Ok(code);
    }
    // `is_branch` (worktree.c:482-487) holds for `--orphan` too when the branch it names
    // already exists: the checked-out test runs before `make_worktree_orphan()` refuses it.
    let existing = match &start {
        Start::Branch(name, _, _) => Some(name),
        Start::Orphan(name) if crate::refname::ref_exists(&repo, name.as_bstr()) => Some(name),
        _ => None,
    };
    if let Some(name) = existing {
        if !force {
            if let Some(other) = checked_out_in(&repo, name)? {
                eprintln!(
                    "fatal: '{}' is already used by worktree at '{}'",
                    name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/"),
                    path_to_string(&other)
                );
                return Ok(ExitCode::from(128));
            }
        }
    }

    // `add_worktree()`:490 — the fourth and last lookup, after
    // `check_candidate_path()` above has had its say.
    crate::objname::warn_ambiguous_refname(&repo, branch_arg);

    // The administrative directory, named after the path's last component with
    // git's `<name>N` de-duplication when that name is taken.
    let id = unique_admin_id(&common, &dwim_name);
    let admin = common.join("worktrees").join(&id);
    let reftable = crate::refstore::is_reftable(&repo);
    if reftable {
        std::fs::create_dir_all(&admin)?;
    } else {
        // `files_ref_store_create_on_disk()` with `REF_STORE_CREATE_ON_DISK_IS_WORKTREE`
        // makes only `refs/` (refs/files-backend.c:3678-3686); `logs/` appears with the
        // first reflog, which an `--orphan` worktree's unborn `HEAD` never writes.
        std::fs::create_dir_all(admin.join("refs"))?;
    }
    std::fs::create_dir_all(&path)?;
    let worktree_abs = gix::path::realpath(&path)?;

    // `<path>/.git` points at the administrative directory, and `gitdir` points
    // back at that file — the two halves `repair` checks against each other. With
    // `--relative-paths` (or `worktree.useRelativePaths`) each side names the other relatively and
    // the repository declares `extensions.relativeWorktrees`, which is what
    // `write_worktree_linking_files()` (worktree.c:1092) does for both `add` and `repair`.
    let relative = relative_paths.unwrap_or_else(|| {
        repo.config_snapshot().boolean("worktree.useRelativePaths").unwrap_or(false)
    });
    write_worktree_linking_files(&common, &path.join(".git"), &admin.join("gitdir"), relative);
    std::fs::write(admin.join("commondir"), "../..\n")?;

    let head = match &start {
        Start::Branch(name, _, _) | Start::NewBranch { name, .. } | Start::Orphan(name) => {
            StateRef::Symbolic(name.as_bstr().to_owned())
        }
        Start::Detached(oid) => StateRef::Object(*oid),
    };
    // builtin/worktree.c:551-563: the worktree's own ref store is created and `HEAD` written
    // through it — `ref_store_create_on_disk(wt_refs, REF_STORE_CREATE_ON_DISK_IS_WORKTREE)`,
    // then `refs_update_ref(wt_refs, NULL, "HEAD", …)` for a commit or
    // `refs_update_symref(wt_refs, "HEAD", symref, NULL)` for a branch. For reftable that is
    // `reftable/` plus the `HEAD` and `refs/heads` stubs (refs.c:2226-2244, no alternate-refs
    // payload) and a stack in the administrative directory holding `HEAD`; the files backend
    // writes the `HEAD` file.
    let wt_repo = if reftable {
        gix::refs::reftable::Backend::create_on_disk(&admin)?;
        let wt_repo = gix::open_opts(&admin, repo.open_options().clone())?;
        crate::refstore::state_ref_write(&wt_repo, "HEAD", &head, "")?;
        Some(wt_repo)
    } else {
        crate::refstore::write_ref_file_with_hook(&repo, "HEAD", &head, &admin.join("HEAD"))?;
        None
    };

    // builtin/worktree.c:570-583, in this order and at this point — after `HEAD`
    // exists and before the checkout child runs, because the child reads both
    // files out of the administrative directory it is handed as `GIT_DIR`.
    //
    // ```c
    //      if (cfg->apply_sparse_checkout)
    //              copy_sparse_checkout(sb_repo.buf);
    //      …
    //      if (the_repository->repository_format_worktree_config)
    //              copy_filtered_worktree_config(sb_repo.buf);
    // ```
    //
    // `info/sparse-checkout` is per-worktree (path.c:103 lists it with
    // `is_common = 0`), so without the copy the new worktree has no definition at
    // all and checks the whole tree out — which is what this port used to do.
    // The child's `unpack_trees()` only applies sparse patterns it can read: with no
    // `info/sparse-checkout` to copy, `get_sparse_checkout_patterns()` fails and
    // `skip_sparse_checkout` is set, so the whole tree is written out.
    let sparse = super::sparse_checkout::load_sparsity_if_enabled(&repo)?.is_some()
        && repo.git_dir().join("info").join("sparse-checkout").exists();
    if sparse {
        copy_sparse_checkout(&repo, &admin);
    }
    if repo.config_snapshot().boolean("extensions.worktreeConfig").unwrap_or(false) {
        copy_filtered_worktree_config(&repo, &admin);
    }

    // `--orphan` stops here. `add_worktree()` writes no reflog for it (there is no id to log),
    // `make_worktree_orphan()` only points `HEAD` at the unborn branch, and the `reset --hard`
    // that follows leaves an empty index and an empty worktree — no `ORIG_HEAD`, no
    // `HEAD is now at` line, and no ref: the branch is born with the first commit.
    if let Start::Orphan(name) = &start {
        // `make_worktree_orphan()` calls validate_new_branchname(ref, &symref, 0) in this
        // process (worktree.c:409-416), which dies when the branch exists, `-f` or not
        // (branch.c:505-514); the atexit remove_junk() then deletes the administrative
        // directory and the new work tree (worktree.c:273-288, :512-514).
        if crate::refname::ref_exists(&repo, name.as_bstr()) {
            std::fs::remove_dir_all(&admin).ok();
            std::fs::remove_dir_all(&path).ok();
            eprintln!("fatal: a branch named '{}' already exists", name.shorten());
            return Ok(ExitCode::from(128));
        }
        // `make_worktree_orphan()` (builtin/worktree.c:411-423) runs `symbolic-ref HEAD
        // refs/heads/<branch>` in the new worktree, `refs_update_symref(…, NULL)` once more.
        let orphan_child = add_child_setup(&repo, &admin, path_arg, false);
        crate::setup::as_child(&admin, orphan_child, || -> Result<()> {
            match &wt_repo {
                Some(wt_repo) => crate::refstore::state_ref_write(wt_repo, "HEAD", &head, ""),
                None => {
                    let wt_repo = gix::open_opts(&admin, repo.open_options().clone())?;
                    crate::refstore::write_ref_file_with_hook(&wt_repo, "HEAD", &head, &admin.join("HEAD"))
                }
            }
        })?;
        let mut empty = gix::index::State::new(repo.object_hash());
        // The `reset --hard` over an unborn `HEAD` unpacks the empty tree, so its cache-tree names
        // that tree over zero entries. git records the id whether or not the object was ever
        // written — a fresh orphan worktree's index is `DIRC` + `TREE` + `0 0\n` + the empty tree.
        empty.set_tree(Some(gix::index::extension::Tree {
            name: Default::default(),
            id: gix::ObjectId::empty_tree(repo.object_hash()),
            num_entries: Some(0),
            children: Vec::new(),
        }));

        // The `reset --hard` over the unborn `HEAD` moves no ref, and ends in
        // `remove_branch_state()` (builtin/reset.c:542-543) all the same.
        let wt_repo = gix::open_opts(&admin, repo.open_options().clone())?;
        let reset_child = add_child_setup(&repo, &admin, path_arg, true);
        crate::setup::as_child(&admin, reset_child, || {
            write_reset_index(&wt_repo, empty)?;
            super::reset::remove_branch_state(&wt_repo, false)
        })?;
        if lock_it {
            let reason = lock_reason.unwrap_or_else(|| "added with --lock".to_string());
            write_file(&admin.join("locked"), &reason)?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    // `ORIG_HEAD` and the `reset: moving to HEAD` reflog line are both written by the
    // `reset --hard` child `checkout_worktree()` runs (builtin/worktree.c:400), so `--no-checkout`
    // leaves neither behind. That reset only logs when `HEAD` is symbolic: the branch it
    // dereferences to already names the same commit, so the branch update is a no-op while the
    // symref's own log-only entry is still appended. A detached `HEAD` updates itself to the value
    // it already holds and logs nothing.
    if wt_repo.is_none() {
        // The creation of `HEAD` is logged first; the reset's own `HEAD` line is the
        // transaction's, appended below.
        write_worktree_reflog(&repo, &admin, start.oid())?;
    }
    if checkout {
        // The reset is a child process (builtin/worktree.c:400), so it reads the
        // `config.worktree` `copy_filtered_worktree_config()` just wrote; the repository
        // opened for the `HEAD` write predates that copy. It writes the work tree and the
        // index ahead of the refs (builtin/reset.c:489-541).
        let wt_repo = gix::open_opts(&admin, repo.open_options().clone())?;
        let reset_child = add_child_setup(&repo, &admin, path_arg, true);
        crate::setup::as_child(&admin, reset_child, || {
            checkout_into(&repo, &wt_repo, &path, start.oid(), sparse)?;
            reset_ref_updates(&wt_repo, start.oid())
        })?;
    }

    // `add_worktree()` writes `initializing` into `locked` for the duration of the setup and
    // removes it at the end; `--lock` keeps the file, and its content is the `--reason` or, with
    // none, git's own `added with --lock` (builtin/worktree.c:529, :853).
    if lock_it {
        let reason = lock_reason.unwrap_or_else(|| "added with --lock".to_string());
        write_file(&admin.join("locked"), &reason)?;
    }


    // The `HEAD is now at …` line comes from the checkout itself, so
    // `--no-checkout` has nothing to report.
    if !quiet && checkout {
        let subject = repo
            .find_commit(start.oid())
            .ok()
            .and_then(|c| c.message().ok().map(|m| m.summary().to_string()))
            .unwrap_or_default();
        // `reset --hard`'s line, which the child writes to stdout — unlike the
        // `Preparing worktree` line above it.
        println!("HEAD is now at {} {subject}", abbrev(&repo, start.oid()));
    }
    // "Hook failure does not warrant worktree deletion, so run hook after is_junk is
    // cleared, but do return appropriate code when hook fails." (builtin/worktree.c:605-621)
    if checkout {
        return run_post_checkout(&repo, &path, start.oid());
    }
    Ok(ExitCode::SUCCESS)
}

/// The `post-checkout` hook `add_worktree()` runs once the new worktree is complete
/// (builtin/worktree.c:609-620): `run_hooks_opt()` with `opt.dir = path`, so the hook is
/// spawned by its absolute path (hook.c:101-104) in the new worktree, with `GIT_DIR` and
/// `GIT_WORK_TREE` unset, `<null-oid> <oid> 1` as arguments and its stdout on stderr
/// (`RUN_HOOKS_OPT_INIT_FORCE_SERIAL`). Its exit status becomes the command's.
fn run_post_checkout(repo: &gix::Repository, dir: &Path, oid: ObjectId) -> Result<ExitCode> {
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;
    // `list_hooks()` (hook.c:536-553): the configured hooks, then the hookdir one.
    let configured = crate::porcelain::hook::configured_commands(repo, "post-checkout")?;
    let traditional = crate::hooks::find(repo, "post-checkout")?.map(|hook| crate::hooks::absolutize(&hook));
    let null = ObjectId::null(repo.object_hash()).to_hex().to_string();
    let new = oid.to_hex().to_string();
    let args = [null.as_str(), new.as_str(), "1"];
    let mut rc = 0;
    let hooks = configured
        .iter()
        .map(|command| (command.as_slice(), None))
        .chain(traditional.iter().map(|path| (&b""[..], Some(path))));
    for (command, hook) in hooks {
        // `pick_next_hook()` (hook.c:611-626): a configured one-liner through the
        // shell, the hookdir script as argv[0].
        let mut cmd = match hook {
            Some(hook) => {
                let mut cmd = std::process::Command::new(hook);
                cmd.args(args);
                cmd
            }
            None => crate::external::prepare_shell_cmd(std::ffi::OsStr::from_bytes(command), args),
        };
        crate::setup::export_to_child(repo, None, &mut cmd);
        cmd.current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(std::io::stderr().as_fd().try_clone_to_owned()?))
            .stderr(std::process::Stdio::inherit());
        crate::cstdio::before_spawn();
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            // `notify_start_failure()` ORs 1 into the result and stops the run
            // (hook.c:638-647).
            Err(e) => {
                match hook {
                    Some(hook) => eprintln!(
                        "fatal: cannot exec '{}': {}",
                        path_to_string(hook),
                        crate::external::strerror(&e)
                    ),
                    None => crate::porcelain::hook::report_start_failure(command, false, &e),
                }
                rc |= 1;
                break;
            }
        };
        let status = child.wait()?;
        // `finish_command()` reports a signal as `128 + signo` (run-command.c `wait_or_whine()`).
        rc |= status.code().unwrap_or_else(|| {
            use std::os::unix::process::ExitStatusExt;
            128 + status.signal().unwrap_or(0)
        });
    }
    Ok(ExitCode::from((rc & 0xff) as u8))
}


/// worktree.c:919-930 — the report for a `<commit-ish>` (or a `HEAD`) that names
/// no commit, and the `advice.worktreeAddOrphan` hint that precedes it.
///
/// `ac_lt_2` is git's `ac < 2`: no `<commit-ish>` was given, so `branch` is the
/// literal `HEAD` and the add is one of the DWIM forms. Those are the only forms
/// that reach `dwim_orphan()` (worktree.c:888-899), and therefore the only ones
/// where "there is nothing to start from" can mean the user wanted an unborn
/// branch. `attempt_hint` is that condition ANDed with `!opts.quiet`, and
/// `used_new_branch_options` (`new_branch || new_branch_force`) picks between the
/// two hint texts so the suggested command keeps the `-b <name>` the user typed.
///
/// Returns `Ok(None)` when git would not have died here at all: `dwim_orphan()`
/// infers `--orphan` when the repository has no local refs whatsoever, so
/// worktree.c:919 is never reached and neither the warning nor the hint is
/// printed. That unborn-worktree floor is not built here, so the caller reports
/// the resolver's own failure rather than inventing output stock never emits.
fn invalid_reference(
    repo: &gix::Repository,
    branch: &str,
    path: &str,
    new_branch: Option<&str>,
    quiet: bool,
    ac_lt_2: bool,
) -> Result<ExitCode> {
    // `can_use_local_refs()` has already been asked by whichever arm of the DWIM
    // chain ran (worktree.c:883-911); this floor only reports, after the
    // `!lookup_commit_reference_by_name(branch)` that got here has reported a
    // non-commit itself (worktree.c:962).
    names_a_commit(repo, branch);
    if !quiet && ac_lt_2 {
        // Both texts end in a newline, so `vadvise()` emits a blank `hint:` line
        // between the block and its `Disable this message with …` trailer.
        match new_branch {
            Some(name) => crate::advice::Advice::WorktreeAddOrphan.advise_in(
                repo,
                &format!(
                    "If you meant to create a worktree containing a new unborn branch\n\
                     (branch with no commits) for this repository, you can do so\n\
                     using the --orphan flag:\n\
                     \n\
                     \x20   git worktree add --orphan -b {name} {path}\n"
                ),
            ),
            None => crate::advice::Advice::WorktreeAddOrphan.advise_in(
                repo,
                &format!(
                    "If you meant to create a worktree containing a new unborn branch\n\
                     (branch with no commits) for this repository, you can do so\n\
                     using the --orphan flag:\n\
                     \n\
                     \x20   git worktree add --orphan {path}\n"
                ),
            ),
        };
    }
    eprintln!("fatal: invalid reference: {branch}");
    Ok(ExitCode::from(128))
}

/// What `dwim_orphan()` (builtin/worktree.c:746-763) concluded.
enum DwimOrphan {
    /// A source branch exists, so `--orphan` is not inferred.
    No,
    /// Nothing to start from: `--orphan` is inferred.
    Yes,
    /// `die()`, either because the inferred `--orphan` contradicts an option that
    /// was given or because `can_use_remote_refs()` found a remote but no refs.
    Fatal,
}

/// Port of `dwim_orphan()` (builtin/worktree.c:746-763). Reached by both `ac < 2`
/// arms of `add()`; `remote` distinguishes them, since only the bare
/// `worktree add <path>` form lets `--guess-remote` supply a start point.
///
/// The order matters: `can_use_remote_refs()`'s own `die()` comes out *before*
/// the `No possible source branch` line, and the two option-conflict refusals
/// come out after it.
fn dwim_orphan(
    repo: &gix::Repository,
    quiet: bool,
    force: bool,
    guess_remote: bool,
    opt_track: bool,
    checkout: bool,
    remote: bool,
) -> Result<DwimOrphan> {
    if can_use_local_refs(repo, quiet)? {
        return Ok(DwimOrphan::No);
    }
    if remote {
        match can_use_remote_refs(repo, force, guess_remote)? {
            RemoteRefs::Usable => return Ok(DwimOrphan::No),
            RemoteRefs::Stop => {
                eprintln!(
                    "fatal: No local or remote refs exist despite at least one remote\n\
                     present, stopping; use 'add -f' to override or fetch a remote first"
                );
                return Ok(DwimOrphan::Fatal);
            }
            RemoteRefs::None => {}
        }
    }
    if !quiet {
        eprintln!("No possible source branch, inferring '--orphan'");
    }
    // The inferred `--orphan` is then checked against the same two options the
    // explicit spelling is (worktree.c:842-847), and reported the same way: the
    // message names `--orphan` even though the user never typed it.
    if opt_track {
        eprintln!("fatal: options '--orphan' and '--track' cannot be used together");
        return Ok(DwimOrphan::Fatal);
    }
    if !checkout {
        eprintln!("fatal: options '--orphan' and '--no-checkout' cannot be used together");
        return Ok(DwimOrphan::Fatal);
    }
    Ok(DwimOrphan::Yes)
}

/// What `can_use_remote_refs()` (builtin/worktree.c:716-770) found.
enum RemoteRefs {
    /// `--guess-remote` is on and at least one remote-tracking ref resolves.
    Usable,
    /// Nothing usable, and nothing worth stopping over.
    None,
    /// No refs at all but a remote is configured — git stops rather than invent
    /// an unborn branch on top of a repository that was probably just not
    /// fetched yet. `-f` overrides.
    Stop,
}

/// Port of `can_use_remote_refs()` (builtin/worktree.c:716-770).
fn can_use_remote_refs(repo: &gix::Repository, force: bool, guess_remote: bool) -> Result<RemoteRefs> {
    if !guess_remote {
        return Ok(RemoteRefs::None);
    }
    // `refs_for_each_remote_ref()` with `first_valid_ref`: any `refs/remotes/*`
    // that actually resolves.
    let any = repo
        .references()?
        .prefixed("refs/remotes/")?
        .filter_map(std::result::Result::ok)
        .any(|mut r| r.peel_to_id_in_place().is_ok());
    if any {
        return Ok(RemoteRefs::Usable);
    }
    if !force && default_remote_is_configured(repo) {
        return Ok(RemoteRefs::Stop);
    }
    Ok(RemoteRefs::None)
}

/// `remote_get(NULL)` (remote.c:793-824, :832-836) reduced to the one bit
/// `can_use_remote_refs()` reads: whether it answers with a remote at all.
///
/// `remotes_remote_for_branch()` (remote.c:666-680) picks the name —
/// `branch.<current>.remote` if it is set, otherwise the sole configured remote
/// when there is exactly one, otherwise `origin` — and reports whether the name
/// came from configuration (`explicit`). `remotes_remote_get_1()` then keeps the
/// result only if `valid_remote()` holds, meaning a URL was configured …
/// except that an *explicit* name that names nothing gets `add_url_alias()`
/// applied to it (remote.c:816-817), which installs the name itself as the URL
/// and so makes it valid. That is why `branch.main.remote = other` counts as a
/// remote even with no `remote.other.*` section at all, while a bare defaulted
/// `origin` in a repository with no remotes does not.
fn default_remote_is_configured(repo: &gix::Repository) -> bool {
    let snapshot = repo.config_snapshot();
    let explicit = repo
        .head_name()
        .ok()
        .flatten()
        .and_then(|n| snapshot.string(&format!("branch.{}.remote", n.shorten())))
        .map(|v| v.to_string());
    if explicit.is_some() {
        return true;
    }
    let names = repo.remote_names();
    let name = match names.len() {
        1 => names.iter().next().map(|n| n.to_string()).unwrap_or_default(),
        _ => "origin".to_string(),
    };
    repo.find_remote(name.as_str()).is_ok()
}

/// Port of `can_use_local_refs()` (worktree.c:691-701): whether the repository
/// has anything a worktree could be started from. `HEAD` resolving is enough;
/// otherwise any `refs/heads/*` that resolves counts, and git warns that `HEAD`
/// is pointing somewhere it should not be. Only when neither holds does
/// `dwim_orphan()` conclude that an unborn branch is the only possibility.
///
/// The warning's message ends in a newline of its own, so `warning()` prints it
/// followed by a blank line — which is why stock's output has one before the
/// hint block.
fn can_use_local_refs(repo: &gix::Repository, quiet: bool) -> Result<bool> {
    if repo.head_id().is_ok() {
        return Ok(true);
    }
    let any_branch = repo
        .references()?
        .prefixed("refs/heads/")?
        .filter_map(std::result::Result::ok)
        .any(|mut r| r.peel_to_id_in_place().is_ok());
    if any_branch {
        if !quiet {
            eprintln!("warning: HEAD points to an invalid (or orphaned) reference.\n");
        }
        return Ok(true);
    }
    Ok(false)
}

/// What `unique_tracking_name()` (git 2.56.0 checkout.c:54-84) found for a name.
struct TrackingName {
    /// The remote-tracking ref to start from: the one match, or the
    /// `checkout.defaultRemote` match among several. `None` otherwise.
    dst: Option<String>,
    /// `dwim_remote_names`: every remote that has the branch, in
    /// `for_each_remote()` order. Its length is `dwim_remotes_matched`.
    remote_names: Vec<String>,
}

/// `unique_tracking_name()` (git 2.56.0 checkout.c:54-84) with
/// `check_tracking_name()` (checkout.c:26-52): the remote-tracking ref that
/// `refs/heads/<name>` would be fetched into, asked of every remote.
///
/// `remote_find_tracking()` runs the remote's *fetch refspecs* over
/// `refs/heads/<name>` and takes the first one that maps it, so the answer
/// follows a rewritten refspec rather than assuming `refs/remotes/<remote>/<name>`;
/// a negative refspec that matches the source leaves that remote out. A `*` in
/// the source matches by prefix and suffix, and whatever it captured is substituted
/// into the destination's `*`. A remote counts only once that destination resolves.
fn unique_tracking_name(repo: &gix::Repository, name: &str) -> Result<TrackingName> {
    // `repo_config_get_string_tmp(…, "checkout.defaultremote", …)`, read before any
    // remote is looked at.
    let default_remote = crate::config::config_get_string(Some(repo), "checkout.defaultremote");
    let src_ref = format!("refs/heads/{name}");
    let glob_match = |pattern: &str| -> Option<String> {
        match pattern.split_once('*') {
            Some((prefix, suffix)) => src_ref
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .filter(|_| src_ref.len() >= prefix.len() + suffix.len())
                .map(str::to_owned),
            None => (pattern == src_ref).then(String::new),
        }
    };

    let mut first_dst: Option<String> = None;
    let mut default_dst: Option<String> = None;
    let mut remote_names = Vec::new();
    for remote_name in super::fetch::remotes_in_config_order(repo) {
        let Ok(remote) = repo.find_remote(remote_name.as_str()) else { continue };
        let mut dst_ref: Option<String> = None;
        let mut excluded = false;
        for spec in remote.refspecs(gix::remote::Direction::Fetch) {
            match spec.to_ref().instruction() {
                gix::refspec::Instruction::Fetch(gix::refspec::instruction::Fetch::Exclude { src }) => {
                    if glob_match(&src.to_str_lossy()).is_some() {
                        excluded = true;
                    }
                }
                gix::refspec::Instruction::Fetch(gix::refspec::instruction::Fetch::AndUpdate {
                    src,
                    dst,
                    ..
                }) if dst_ref.is_none() => {
                    let (src, dst) = (src.to_str_lossy(), dst.to_str_lossy());
                    if let Some(matched) = glob_match(&src) {
                        dst_ref = Some(match dst.split_once('*') {
                            Some((dp, ds)) => format!("{dp}{matched}{ds}"),
                            None => dst.into_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        let Some(dst_ref) = dst_ref.filter(|_| !excluded) else { continue };
        if repo.rev_parse_single(dst_ref.as_str()).is_err() {
            continue;
        }
        if default_remote.as_deref() == Some(remote_name.as_str()) {
            default_dst = Some(dst_ref.clone());
        }
        remote_names.push(remote_name);
        first_dst.get_or_insert(dst_ref);
    }
    let dst = if remote_names.len() == 1 { first_dst } else { default_dst };
    Ok(TrackingName { dst, remote_names })
}

/// The `die()` `add()` and `dwim_branch()` end on once `unique_tracking_name()`
/// found the branch on more than one remote and `checkout.defaultRemote` named
/// none of them (git 2.56.0 builtin/worktree.c:807-813, :946-953): the
/// `advise_disambiguating_remotes()` block unless `--quiet` or the advice is off,
/// then the count.
fn ambiguous_remote_branch(
    repo: &gix::Repository,
    quiet: bool,
    path_arg: &str,
    branch: &str,
    remote_names: &[String],
) -> ExitCode {
    if !quiet {
        // `advise_disambiguating_remotes()` (git 2.56.0 builtin/worktree.c:766-783),
        // `git worktree`'s own wording of the block `parse_remote_branch()` prints for
        // `checkout` and `switch`: `advice_enabled()` is checked by the caller and each
        // part goes through plain `advise()`, so there is no `Disable this message`
        // trailer, and one `advise()` over the joined parts splits into the same
        // `hint:` lines.
        let path = crate::setup::prefix_filename(crate::setup::startup_prefix(repo).as_deref(), path_arg);
        let mut body = format!("Branch name '{branch}' appears in multiple remotes:\n");
        for remote in remote_names {
            body.push_str(&format!("  {remote}\n"));
        }
        body.push_str(&format!(
            "If you meant to create a worktree from a remote tracking branch on\n\
             <remote>, you can do so by:\n\
             \n\
             \x20   git worktree add -b {branch} {path} <remote>/{branch}\n\
             \n\
             If you'd like to always prefer some remote, e.g. 'origin',\n\
             consider setting checkout.defaultRemote=origin in your config."
        ));
        crate::advice::Advice::CheckoutAmbiguousRemoteBranchName.advise_plain_in(repo, &body);
    }
    eprintln!("fatal: '{branch}' matched multiple ({}) remote tracking branches", remote_names.len());
    ExitCode::from(128)
}

/// `lookup_commit_reference_by_name()` (commit.c): whether `spec` resolves, through any tags,
/// to a commit. `lookup_commit_reference()` is not quiet, so a name that resolves to some other
/// object reports `error: object <id> is a <type>, not a commit` on every lookup.
fn names_a_commit(repo: &gix::Repository, spec: &str) -> bool {
    let Ok(id) = repo.rev_parse_single(spec) else {
        return false;
    };
    let found = crate::objname::lookup_commit_reference(repo, id.detach());
    if let Some(msg) = found.type_error() {
        eprintln!("error: {msg}");
    }
    matches!(found, crate::objname::CommitRef::Commit(_))
}

/// `check_branch_ref()` (refs.c:761-781): `refs/heads/<name>` once `copy_branchname()` has
/// expanded `@{-<n>}` and `<branch>@{upstream}`, or `None` for a name no branch can carry.
/// The mark `copy_branchname()` cannot resolve dies, as `interpret_branch_mark()` does.
fn check_branch_ref(repo: &gix::Repository, name: &str) -> Result<Option<String>> {
    let interpreted = super::branch::copy_branchname(repo, name, super::branch::Interpret::Local)
        .map_err(|e| anyhow::anyhow!(e))?;
    let full = format!("refs/heads/{interpreted}");
    let valid = !name.starts_with('-')
        && full != "refs/heads/HEAD"
        && gix::validate::reference::name(BStr::new(full.as_bytes())).is_ok();
    Ok(valid.then_some(full))
}

/// Which of `<commit-ish>`, `-b`/`-B` and the DWIM branch this add starts from.
fn resolve_start(
    repo: &gix::Repository,
    new_branch: Option<&str>,
    force_branch: bool,
    detach: bool,
    commit_ish: Option<&str>,
    dwim_name: &str,
    guessed_start: Option<&str>,
) -> Result<Start> {
    let peel = |spec: &str| -> Result<ObjectId> {
        let id = repo
            .rev_parse_single(spec)
            .map_err(|_| anyhow::anyhow!("invalid reference: {spec}"))?;
        Ok(id.object()?.peel_to_commit()?.id)
    };

    if let Some(name) = new_branch {
        let oid = peel(commit_ish.unwrap_or("HEAD"))?;
        return Ok(Start::NewBranch {
            name: FullName::try_from(format!("refs/heads/{name}"))?,
            oid,
            force: force_branch,
            from: commit_ish.unwrap_or("HEAD").to_string(),
        });
    }
    match commit_ish {
        Some(spec) => {
            let oid = peel(spec)?;
            // A `<commit-ish>` that names a branch attaches `HEAD` to it, unless
            // `--detach` asked otherwise. `check_branch_ref()` builds
            // `refs/heads/<name>` and asks whether *that* ref exists, so an
            // ambiguous name whose tag wins the rev-parse rules is still a branch
            // here — `git worktree add <path> dup` checks `refs/heads/dup` out
            // rather than detaching at `refs/tags/dup`.
            let branch = match detach {
                true => None,
                false => check_branch_ref(repo, spec)?
                    .and_then(|full| repo.try_find_reference(full.as_str()).ok().flatten())
                    .map(|r| r.name().to_owned()),
            };
            Ok(match branch {
                Some(name) => Start::Branch(name, oid, spec.to_owned()),
                None => Start::Detached(oid),
            })
        }
        // No commit-ish: `-b $(basename <path>)` off HEAD, or a detached HEAD.
        None => {
            // `dwim_branch()` (builtin/worktree.c:765-778): when `refs/heads/<basename>`
            // already exists, that branch *is* the `<commit-ish>` — `return branchname`
            // leaves `new_branch` NULL, so `add()` checks the existing branch out
            // ("checking out '<name>'") instead of asking `git branch` to create it.
            if !detach {
                if let Some(existing) = FullName::try_from(format!("refs/heads/{dwim_name}"))
                    .ok()
                    .and_then(|full| repo.try_find_reference(full.as_bstr()).ok().flatten())
                {
                    let oid = peel(existing.name().as_bstr().to_str_lossy().as_ref())?;
                    return Ok(Start::Branch(existing.name().to_owned(), oid, dwim_name.to_owned()));
                }
            }
            // `dwim_branch()`'s remote guess, when `worktree.guessRemote` found
            // exactly one remote-tracking branch of that name: the *start point*
            // becomes that ref, so the new branch begins at the remote's tip and
            // the `git branch` below records it as the upstream.
            let from = guessed_start.unwrap_or("HEAD");
            let oid = peel(from)?;
            if detach {
                Ok(Start::Detached(oid))
            } else {
                Ok(Start::NewBranch {
                    name: FullName::try_from(format!("refs/heads/{dwim_name}"))?,
                    oid,
                    force: false,
                    from: from.to_string(),
                })
            }
        }
    }
}

/// `branch_checked_out()` (branch.c): the path of the worktree that holds
/// `refname`, or `None` when no worktree does. `git branch -d` reports it as
/// `used by worktree at '<path>'`, so the path is git's `wt->path` —
/// `get_main_worktree()`'s `real_path(get_git_common_dir())` with a trailing
/// `/.git` cut off for the main worktree, and the (realpath'd, `/.git`-stripped)
/// content of `worktrees/<id>/gitdir` for a linked one. Both are absolute
/// regardless of how the repository was discovered, which is what `collect()`
/// already computes for `git worktree list`.
///
/// `prepare_checked_out_branches()` fills the map from three sources per
/// worktree — the branch `HEAD` names, the branch an interrupted rebase will
/// return to, and the branch a bisect started from — and skips a bare worktree
/// entirely, which is why deleting the branch a bare repository's `HEAD` names
/// is allowed. Later worktrees overwrite earlier ones for the same branch
/// (`strmap_put()`), so the last match wins.
///
/// Not covered: the sequencer's `update-refs` state, git's fourth source, which
/// would need `rebase --update-refs`' file format parsed.
pub(super) fn branch_checked_out(repo: &gix::Repository, refname: &str) -> Result<Option<PathBuf>> {
    Ok(checked_out_branches(repo)?
        .into_iter()
        .filter(|c| c.refname == refname)
        .last()
        .map(|c| c.path))
}

/// `branch_bisecting()` (branch.c:488-497, new in 2.56): the worktree whose
/// in-progress bisect started from `refname`, scanning the registrations in
/// order and taking the *first* bisect entry — unlike [`branch_checked_out`],
/// whose map keeps the last writer.
pub(super) fn branch_bisecting(repo: &gix::Repository, refname: &str) -> Result<Option<PathBuf>> {
    Ok(checked_out_branches(repo)?
        .into_iter()
        .find(|c| c.refname == refname && c.kind == CheckoutKind::Bisect)
        .map(|c| c.path))
}

/// `enum branch_checkout_kind` (branch.c:388-393): which of the per-worktree
/// sources registered a branch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckoutKind {
    Checkout,
    Rebase,
    Bisect,
    UpdateRef,
}

/// The worktree [`find_shared_head`] found: where it is checked out, its
/// `get_worktree_git_dir()`, and whether its `HEAD` names no commit
/// (`is_null_oid(&worktree->head_oid)`).
pub(super) struct SharedHead {
    pub(super) path: PathBuf,
    pub(super) git_dir: PathBuf,
    pub(super) head_unborn: bool,
}

/// The branch a worktree's git dir records as being rebased and the one it
/// records a bisect as started from: `state.branch` after
/// `wt_status_check_rebase()` (wt-status.c:1847-1875) and `state.bisecting_from`
/// after `wt_status_check_bisect()` (:1877-1891). `rebase-apply` with `applying`
/// is an `am`, which records no branch; `rebase-merge` is a rebase either way.
/// `BISECT_LOG` marks a bisect and `BISECT_START` names what it started from.
fn rebased_and_bisected(wt_gitdir: &Path) -> (Option<String>, Option<String>) {
    let rebase_head_name = if wt_gitdir.join("rebase-apply").is_dir() {
        (!wt_gitdir.join("rebase-apply/applying").exists()).then(|| wt_gitdir.join("rebase-apply/head-name"))
    } else if wt_gitdir.join("rebase-merge").is_dir() {
        Some(wt_gitdir.join("rebase-merge/head-name"))
    } else {
        None
    };
    let rebased = rebase_head_name.and_then(|p| state_branch(&p));
    let bisected = wt_gitdir
        .join("BISECT_LOG")
        .exists()
        .then(|| state_branch(&wt_gitdir.join("BISECT_START")))
        .flatten();
    (rebased, bisected)
}

/// `reject_rebase_or_bisect_branch()` (builtin/branch.c:555-573), which
/// `copy_or_rename_branch()` runs once both names are validated (:661): the
/// `die()` message for the first detached worktree in which `target` is being
/// rebased (`is_worktree_being_rebased()`, worktree.c:462-477) or bisected
/// (`is_worktree_being_bisected()`, :479-492).
pub(super) fn rebase_or_bisect_refusal(repo: &gix::Repository, target: &str) -> Result<Option<String>> {
    let Some(branch) = target.strip_prefix("refs/heads/") else {
        return Ok(None);
    };
    let common = gix::path::realpath(repo.common_dir())?;
    for wt in collect(repo, u64::MAX)? {
        if !matches!(wt.head, HeadInfo::Detached(_)) {
            continue;
        }
        let wt_gitdir = match &wt.id {
            Some(id) => common.join("worktrees").join(id),
            None => common.clone(),
        };
        let (rebased, bisected) = rebased_and_bisected(&wt_gitdir);
        let path = wt.path.display();
        if rebased.as_deref() == Some(branch) {
            return Ok(Some(format!("branch {target} is being rebased at {path}")));
        }
        if bisected.as_deref() == Some(branch) {
            return Ok(Some(format!("branch {target} is being bisected at {path}")));
        }
    }
    Ok(None)
}

/// `find_shared_symref(get_worktrees(), "HEAD", target)` (worktree.c:500-537):
/// the first non-bare worktree whose `HEAD` is a symref to `target`, or whose
/// detached `HEAD` is a rebase of `target` (`is_worktree_being_rebased()`,
/// :462-477) or a bisect started from it (`is_worktree_being_bisected()`,
/// :479-492). Linked worktrees count as well as the main one.
pub(super) fn find_shared_head(repo: &gix::Repository, target: &str) -> Option<SharedHead> {
    let common = gix::path::realpath(repo.common_dir()).ok()?;
    let branch = target.strip_prefix("refs/heads/");
    for wt in collect(repo, u64::MAX).ok()? {
        if wt.is_bare {
            continue;
        }
        let wt_gitdir = match &wt.id {
            Some(id) => common.join("worktrees").join(id),
            None => common.clone(),
        };
        let shared = match &wt.head {
            HeadInfo::Branch { name, .. } => name.as_bstr() == target.as_bytes(),
            HeadInfo::Detached(_) => {
                let (rebased, bisected) = rebased_and_bisected(&wt_gitdir);
                branch.is_some() && (rebased.as_deref() == branch || bisected.as_deref() == branch)
            }
            HeadInfo::Unknown(_) => false,
        };
        if shared {
            let head_unborn = match &wt.head {
                HeadInfo::Branch { oid, .. } => oid.is_null(),
                HeadInfo::Detached(oid) | HeadInfo::Unknown(oid) => oid.is_null(),
            };
            return Some(SharedHead { path: wt.path, git_dir: wt_gitdir, head_unborn });
        }
    }
    None
}

/// `find_shared_symref(get_worktrees(), symref, target)` (worktree.c:527-537)
/// for a per-worktree symref other than `HEAD`, which `is_shared_symref()`
/// (:500-525) reads from each non-bare worktree's own ref store and matches
/// when it is a symref to `target`: the path of the first such worktree, the
/// current one included.
pub(super) fn find_shared_symref(repo: &gix::Repository, symref: &str, target: &str) -> Option<PathBuf> {
    let common = gix::path::realpath(repo.common_dir()).ok()?;
    for wt in collect(repo, u64::MAX).ok()? {
        if wt.is_bare {
            continue;
        }
        let wt_gitdir = match &wt.id {
            Some(id) => common.join("worktrees").join(id),
            None => common.clone(),
        };
        let Ok(store) = gix::open_opts(&wt_gitdir, repo.open_options().clone()) else {
            continue;
        };
        if let Ok(Some(crate::refstore::StateRef::Symbolic(t))) = crate::refstore::state_ref_read(&store, symref) {
            if t == target.as_bytes() {
                return Some(wt.path);
            }
        }
    }
    None
}

/// `struct checked_out_branch` (branch.c:395-399).
struct CheckedOut {
    refname: String,
    path: PathBuf,
    kind: CheckoutKind,
}

/// `prepare_checked_out_branches()` (branch.c:421-479): every
/// `register_checked_out_branch()` call, in registration order.
fn checked_out_branches(repo: &gix::Repository) -> Result<Vec<CheckedOut>> {
    let common = gix::path::realpath(repo.common_dir())?;
    let mut out = Vec::new();
    for wt in collect(repo, u64::MAX)? {
        if wt.is_bare {
            continue;
        }
        let mut register = |refname: String, kind: CheckoutKind| {
            out.push(CheckedOut {
                refname,
                path: wt.path.clone(),
                kind,
            });
        };
        // `get_worktree_git_dir()`: the common dir for the main worktree, the
        // administrative directory for a linked one.
        let wt_gitdir = match &wt.id {
            Some(id) => common.join("worktrees").join(id),
            None => common.clone(),
        };

        if let HeadInfo::Branch { name, .. } = &wt.head {
            register(name.as_bstr().to_str_lossy().into_owned(), CheckoutKind::Checkout);
        }
        // `wt_status_check_rebase()`: `rebase-apply` without `applying` is a
        // rebase (with it, an `am`, which records no branch), `rebase-merge` is
        // one either way. Both keep the original branch in `head-name`.
        let rebase_head_name = if wt_gitdir.join("rebase-apply").is_dir() {
            (!wt_gitdir.join("rebase-apply/applying").exists())
                .then(|| wt_gitdir.join("rebase-apply/head-name"))
        } else if wt_gitdir.join("rebase-merge").is_dir() {
            Some(wt_gitdir.join("rebase-merge/head-name"))
        } else {
            None
        };
        if let Some(branch) = rebase_head_name.and_then(|p| state_branch(&p)) {
            register(format!("refs/heads/{branch}"), CheckoutKind::Rebase);
        }
        // `wt_status_check_bisect()`: `BISECT_LOG` marks a bisect in progress and
        // `BISECT_START` names what it started from.
        if wt_gitdir.join("BISECT_LOG").exists() {
            if let Some(branch) = state_branch(&wt_gitdir.join("BISECT_START")) {
                register(format!("refs/heads/{branch}"), CheckoutKind::Bisect);
            }
        }
        // `sequencer_get_update_refs_state(wt_gitdir, &update_refs)`
        // (branch.c:463-472): every ref a running `rebase --update-refs` will
        // move is held like a checked-out branch, so `branch -f` refuses it.
        for refname in update_refs_state(&wt_gitdir, repo.object_hash().len_in_hex()) {
            register(refname, CheckoutKind::UpdateRef);
        }
    }
    Ok(out)
}

/// `sequencer_get_update_refs_state()` (sequencer.c:7000-7049): the refnames of
/// `<wt_gitdir>/rebase-merge/update-refs`, each followed by a `before` and an
/// `after` object id line, in `string_list_insert()`'s sorted, de-duplicated
/// order. A missing file is an empty list; a record cut short, or holding a line
/// `get_oid_hex()` refuses, warns and yields nothing, since the caller registers
/// only on success.
fn update_refs_state(wt_gitdir: &Path, hexsz: usize) -> Vec<String> {
    let path = wt_gitdir.join("rebase-merge").join("update-refs");
    let Ok(raw) = std::fs::read(&path) else {
        return Vec::new();
    };
    // `strbuf_getline()`: one line per call, its `\n` and a `\r` before it gone.
    let mut lines = raw.split_inclusive(|&b| b == b'\n').map(|l| {
        let l = l.strip_suffix(b"\n").unwrap_or(l);
        l.strip_suffix(b"\r").unwrap_or(l)
    });
    // `get_oid_hex()` reads exactly `hexsz` hex digits and ignores what follows.
    let oid_hex = |l: Option<&[u8]>| {
        l.is_some_and(|l| l.len() >= hexsz && l[..hexsz].iter().all(u8::is_ascii_hexdigit))
    };
    let mut refs = std::collections::BTreeSet::new();
    while let Some(name) = lines.next() {
        if !oid_hex(lines.next()) || !oid_hex(lines.next()) {
            eprintln!("warning: update-refs file at '{}' is invalid", path.display());
            return Vec::new();
        }
        refs.insert(String::from_utf8_lossy(name).into_owned());
    }
    refs.into_iter().collect()
}

/// `get_branch()` (wt-status.c): read a state file naming a branch, trim its
/// trailing newlines and shorten a `refs/heads/` target. An empty file, or the
/// `detached HEAD` a rebase off a detached `HEAD` records, names no branch;
/// anything else (another `refs/` ref, an object id, a bisect's free-form start)
/// is returned as-is, which simply fails to match a `refs/heads/` name later.
fn state_branch(path: &Path) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(raw.as_slice())
        .trim_end_matches('\n')
        .to_owned();
    if text.is_empty() || text == "detached HEAD" {
        return None;
    }
    Some(text.strip_prefix("refs/heads/").unwrap_or(&text).to_owned())
}

/// `copy_or_rename_branch()`'s own worktree scan (builtin/branch.c:599-608),
/// which is narrower than [`branch_checked_out`]: it asks only whether some
/// worktree's `HEAD` *symref* names `refname`, with no rebase or bisect state
/// consulted, and stops at the first hit.
///
/// ```c
/// for (int i = 0; worktrees[i]; i++) {
///         struct worktree *wt = worktrees[i];
///
///         if (wt->head_ref && !strcmp(oldref.buf, wt->head_ref)) {
///                 oldref_usage |= IS_HEAD;
///                 if (is_null_oid(&wt->head_oid))
///                         oldref_usage |= IS_ORPHAN;
///                 break;
///         }
/// }
/// ```
///
/// `Some(true)` is `IS_HEAD | IS_ORPHAN` — the branch is checked out but has no
/// commit yet, so `git branch -m` re-points `HEAD` without renaming any ref.
/// Unlike `branch_checked_out()` this does *not* skip a bare worktree, because
/// git's loop does not: a bare worktree simply has no `head_ref` to match.
pub(super) fn head_ref_usage(repo: &gix::Repository, refname: &str) -> Result<Option<bool>> {
    for wt in collect(repo, u64::MAX)? {
        if let HeadInfo::Branch { oid, name } = &wt.head {
            if name.as_bstr() == refname {
                return Ok(Some(oid.is_null()));
            }
        }
    }
    Ok(None)
}

/// `die_if_checked_out(branch, ignore_current_worktree = 1)` (branch.c:394): the
/// *other* worktree whose `HEAD` is on `branch`, if any.
///
/// ```c
/// wt = find_shared_symref(worktrees, "HEAD", branch);
/// if (wt && (!ignore_current_worktree || !wt->is_current)) {
///         skip_prefix(branch, "refs/heads/", &branch);
///         die(_("'%s' is already used by worktree at '%s'"), branch, wt->path);
/// }
/// ```
///
/// This is the check `checkout`/`switch` make before moving `HEAD` onto a branch
/// and before `-B`/`-C` resets one: a branch belongs to one worktree at a time,
/// and moving it from another would pull the ref out from under a checked-out
/// tree. `wt->is_current` is the worktree this command is running in, which is
/// why `git checkout -B <current-branch>` is not a refusal.
pub(super) fn used_by_other_worktree(repo: &gix::Repository, branch: &str) -> Option<PathBuf> {
    let full = format!("refs/heads/{branch}");
    for wt in collect(repo, u64::MAX).ok()? {
        // `die_if_checked_out(branch, ignore_current_worktree = 1)` (branch.c:847-862):
        // ```c
        //         if (worktrees[i]->is_current && ignore_current_worktree)
        //                 continue;
        // ```
        // — `wt->is_current`, not "the checkout is where I am". See [`Wt::is_current`].
        if wt.is_current {
            continue;
        }
        // `is_shared_symref()` (worktree.c:494-518) never answers for a bare one.
        if wt.is_bare {
            continue;
        }
        let HeadInfo::Branch { name, .. } = &wt.head else {
            continue;
        };
        if name.as_bstr() != full.as_bytes() {
            continue;
        }
        return Some(wt.path);
    }
    None
}

/// The worktree whose `HEAD` already points at `branch`, if any — git's
/// `find_shared_symref()`, which is what `die_if_checked_out()` reports: `is_shared_symref()`
/// also counts a detached worktree rebasing or bisecting `branch` (worktree.c:500-525,
/// branch.c:881-897).
fn checked_out_in(repo: &gix::Repository, branch: &FullName) -> Result<Option<PathBuf>> {
    Ok(find_shared_head(repo, &branch.as_bstr().to_str_lossy()).map(|shared| shared.path))
}

/// `refs/heads/<name>` at `oid`, refusing to clobber unless `-B` was given.
fn create_branch(
    repo: &gix::Repository,
    name: &FullName,
    oid: ObjectId,
    force: bool,
    from: &str,
) -> Result<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
    let expected = if force { PreviousValue::Any } else { PreviousValue::MustNotExist };
    // `create_branch()` (branch.c:615-631): `forcing` is set by the validation that finds the
    // branch already there, so `-B` over an existing branch logs `Reset to`, and `-B` that creates
    // one logs `Created from` like `-b` does.
    let forcing = force && repo.try_find_reference(name.as_ref()).ok().flatten().is_some();
    let message = match forcing {
        true => format!("branch: Reset to {from}"),
        false => format!("branch: Created from {from}"),
    };
    let edit = RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            expected,
            new: gix::refs::Target::Object(oid),
        },
        name: name.clone(),
        deref: false,
    };
    repo.edit_references([edit]).map_err(|e| {
        anyhow::anyhow!(
            "a branch named '{}' already exists: {e}",
            name.as_bstr().to_str_lossy().trim_start_matches("refs/heads/")
        )
    })?;
    Ok(())
}

/// The setup of a child git `add_worktree()` runs with `GIT_DIR=<path>/.git` and
/// `GIT_WORK_TREE=<path>` in `child_env` and no `cp.dir` (builtin/worktree.c:584-585), `<path>`
/// being `prefix_filename()` of the argument. `setup_explicit_git_dir()` replaces the gitfile
/// with the administrative directory it names (setup.c:1162-1166), which it exports, and the
/// child starts where `add()` stands, outside the new work tree, so its prefix is NULL. The
/// `reset --hard` of `checkout_worktree()` needs a work tree: `setup_work_tree()` moves it to
/// `<path>` and sets `GIT_WORK_TREE` to `.` (setup.c:494-514). `make_worktree_orphan()`'s
/// `symbolic-ref` does not, and keeps both where they were.
fn add_child_setup(
    repo: &gix::Repository,
    admin: &std::path::Path,
    path_arg: &str,
    need_work_tree: bool,
) -> crate::setup::ChildSetup {
    let path = crate::setup::prefix_filename(crate::setup::startup_prefix(repo).as_deref(), path_arg);
    let git_dir = crate::setup::realpath(admin);
    let setup = match need_work_tree {
        true => crate::setup::AfterSetup {
            cwd: crate::setup::realpath(std::path::Path::new(path_arg)),
            git_dir,
            export_git_dir: true,
            work_tree_env: Some(".".into()),
        },
        false => crate::setup::AfterSetup {
            cwd: crate::setup::setup_cwd(repo).unwrap_or_else(|| crate::setup::realpath(std::path::Path::new("."))),
            git_dir,
            export_git_dir: true,
            work_tree_env: Some(path.into()),
        },
    };
    crate::setup::ChildSetup { setup: Some(setup), prefix: Vec::new() }
}

/// The ref updates of the `reset --hard` child `checkout_worktree()` runs (builtin/worktree.c:396-406)
/// in a worktree whose `HEAD` names `oid`, through the worktree's ref store: `reset_refs()`
/// (builtin/reset.c:283-311) sets `ORIG_HEAD` to the old `HEAD`, logged as `updating ORIG_HEAD`
/// only where a reflog asks for it, then `HEAD` — dereferenced — to the same commit with
/// `reset: moving to HEAD`. Which of the two the backend logs, and that the unchanged branch
/// behind a symbolic `HEAD` is left alone, is the backend's `prepare_single_update()`.
fn reset_ref_updates(wt_repo: &gix::Repository, oid: ObjectId) -> Result<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
    crate::refstore::state_ref_write(
        wt_repo,
        "ORIG_HEAD",
        &StateRef::Object(oid),
        &reset_reflog_message("updating ORIG_HEAD", None),
    )?;
    wt_repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: reset_reflog_message("updating HEAD", Some("HEAD")).into(),
            },
            expected: PreviousValue::MustExistAndMatch(gix::refs::Target::Object(oid)),
            new: gix::refs::Target::Object(oid),
        },
        name: "HEAD".try_into()?,
        deref: true,
    })?;
    // `reset_refs()` is followed by `remove_branch_state()` (builtin/reset.c:542-543), whose
    // two `AUTO_MERGE` deletions are transactions of the new worktree too.
    super::reset::remove_branch_state(wt_repo, false)?;
    Ok(())
}

/// The reflog message `set_reflog_message()` (builtin/reset.c:225-237) builds for the `reset --hard`
/// child: `$GIT_REFLOG_ACTION: <action>` when the environment names one, else `reset: moving to
/// <rev>` for the `HEAD` update and `reset: <action>` for the `ORIG_HEAD` one.
fn reset_reflog_message(action: &str, rev: Option<&str>) -> String {
    match (std::env::var_os("GIT_REFLOG_ACTION"), rev) {
        (Some(rla), _) => format!("{}: {action}", rla.to_string_lossy()),
        (None, Some(rev)) => format!("reset: moving to {rev}"),
        (None, None) => format!("reset: {action}"),
    }
}

/// The reflog `add_worktree()` writes in the files backend: in `logs/HEAD` the creation of the new
/// `HEAD`. The `reset --hard` that checks the worktree out logs its own updates through its
/// transactions ([`reset_ref_updates`]).
fn write_worktree_reflog(repo: &gix::Repository, admin: &Path, oid: ObjectId) -> Result<()> {
    let now = gix::date::Time::now_local_or_utc().format_or_unix(gix::date::time::Format::Raw);
    let sig = match repo.committer() {
        Some(Ok(sig)) => sig,
        _ => gix::actor::SignatureRef {
            name: b"zvcs".as_bstr(),
            email: b"zvcs@localhost".as_bstr(),
            time: &now,
        },
    };
    let sig = format!("{} <{}> {}", sig.name, sig.email, sig.time);
    let zero = ObjectId::null(repo.object_hash());
    // `log_ref_write_fd()` (refs/files-backend.c) adds the tab *with* the message and nothing at
    // all without one, so the first line — `add_worktree()` creates `HEAD` with no message — ends
    // right after the committer.
    let text = format!("{} {} {sig}\n", zero.to_hex(), oid.to_hex());
    // `log_ref_setup()` (refs/files-backend.c) resolves an unset `core.logAllRefUpdates` to
    // `LOG_REFS_NORMAL` in a non-bare repository, which logs `HEAD`
    // (`should_autocreate_reflog()`, refs.c:1064-1078); an explicit `false`, or no setting in a
    // command run without a work tree, leaves the new `HEAD` unlogged.
    let config = repo.config_snapshot();
    let never = match config.string("core.logAllRefUpdates") {
        Some(v) => !v.eq_ignore_ascii_case(b"always") && config.boolean("core.logAllRefUpdates") == Some(false),
        None => repo.workdir().is_none(),
    };
    if never {
        return Ok(());
    }
    std::fs::create_dir_all(admin.join("logs"))?;
    std::fs::write(admin.join("logs").join("HEAD"), text)?;
    Ok(())
}

/// `<name>`, or `<name>1`, `<name>2`, … when that administrative directory is
/// taken — `add()`'s `worktree_id` loop.
fn unique_admin_id(common: &Path, base: &str) -> String {
    let base = if base.is_empty() { "worktree" } else { base };
    let dir = common.join("worktrees");
    if !dir.join(base).exists() {
        return base.to_owned();
    }
    for n in 1u32.. {
        let candidate = format!("{base}{n}");
        if !dir.join(&candidate).exists() {
            return candidate;
        }
    }
    unreachable!("the loop returns")
}

/// Populate the new worktree: build its index from the commit's tree, write it as
/// the administrative `index`, and lay the files down.
/// Port of `copy_sparse_checkout()` (builtin/worktree.c:345-359).
///
/// ```c
///         char *from_file = repo_git_path(the_repository, "info/sparse-checkout");
///         char *to_file = xstrfmt("%s/info/sparse-checkout", worktree_git_dir);
///         if (file_exists(from_file)) {
///                 if (safe_create_leading_directories(the_repository, to_file) ||
///                         copy_file(to_file, from_file, 0666))
///                         error(_("failed to copy '%s' to '%s'; sparse-checkout may not work correctly"), …);
///         }
/// ```
///
/// `repo_git_path` is the *current* worktree's git directory, not the common one,
/// because `info/sparse-checkout` is per-worktree (path.c:103). The failure is an
/// `error:` line and nothing more — `add_worktree()` never looks at the result, so
/// a worktree whose patterns could not be copied is still created.
fn copy_sparse_checkout(repo: &gix::Repository, admin: &Path) {
    let from = repo.git_dir().join("info").join("sparse-checkout");
    if !from.exists() {
        return;
    }
    let to = admin.join("info").join("sparse-checkout");
    let copied = std::fs::create_dir_all(admin.join("info")).and_then(|()| std::fs::copy(&from, &to));
    if copied.is_err() {
        eprintln!(
            "error: failed to copy '{}' to '{}'; sparse-checkout may not work correctly",
            path_to_string(&from),
            path_to_string(&to)
        );
    }
}

/// Port of `copy_filtered_worktree_config()` (builtin/worktree.c:361-397).
///
/// The copy is verbatim except for two keys the new worktree must not inherit:
/// a `core.bare = true` is unset (`repo_config_set_multivar_in_file_gently` with a
/// NULL value and the pattern `true`), and `core.worktree` is unset outright —
/// both would point the new checkout at the old one's tree.
fn copy_filtered_worktree_config(repo: &gix::Repository, admin: &Path) {
    let from = repo.git_dir().join("config.worktree");
    if !from.exists() {
        return;
    }
    let to = admin.join("config.worktree");
    if std::fs::create_dir_all(admin).and_then(|()| std::fs::copy(&from, &to)).is_err() {
        eprintln!(
            "error: failed to copy worktree config from '{}' to '{}'",
            path_to_string(&from),
            path_to_string(&to)
        );
        return;
    }
    // `git_configset_add_file(&cs, from_file)`: the questions are asked of the source file.
    let Ok(file) = gix::config::File::from_path_no_includes(from.clone(), gix::config::Source::Local)
    else {
        return;
    };
    // The two unsets go through the same `repo_config_set_multivar_in_file_gently()` as
    // `git config --unset`, so a section they empty is removed with its last key
    // (builtin/worktree.c:377-387).
    let unset = |key: &str, pattern: crate::config_store::ValuePattern<'_>| {
        let stored = crate::config_store::set_multivar_in_file(
            &to,
            key,
            key,
            key.rfind('.').expect("the key has a section"),
            None,
            pattern,
            None,
            false,
        );
        if stored.is_err() {
            eprintln!("error: failed to unset '{key}' in '{}'", path_to_string(&to));
        }
    };
    if matches!(file.boolean("core.bare"), Ok(Some(true))) {
        unset("core.bare", crate::config_store::ValuePattern::Regex("true"));
    }
    if file.raw_value("core.worktree").is_ok() {
        unset("core.worktree", crate::config_store::ValuePattern::Any);
    }
}

/// The index write of the `reset --hard` that fills a new worktree (builtin/worktree.c:397-407),
/// `post-index-change` hook and all. There is no index to read before it, which
/// `tweak_split_index()` splits all the same under `core.splitIndex` (read-cache.c:1945-1960).
fn write_reset_index(wt_repo: &gix::Repository, state: gix::index::State) -> Result<()> {
    use gix::index::file::split::Request;
    let mut index = gix::index::File::from_state(state, wt_repo.index_path());
    let request = match crate::config::split_index(wt_repo) {
        Some(true) => Request::NewShared,
        _ => Request::Keep,
    };
    crate::index_racy::mark_updated_workdir();
    crate::index_racy::write_split(wt_repo, &mut index, crate::config::index_write_options(wt_repo), request)?;
    Ok(())
}

fn checkout_into(
    repo: &gix::Repository,
    wt_repo: &gix::Repository,
    path: &Path,
    oid: ObjectId,
    sparse: bool,
) -> Result<()> {
    let tree = repo.find_commit(oid)?.tree_id()?.detach();
    let mut index = repo.index_from_tree(&tree)?;
    // The checkout child runs with `GIT_DIR` pointing at the administrative
    // directory the copy above just populated, so `unpack_trees()` runs with
    // `o->internal.cfg.apply_sparse_checkout` set and `apply_sparse_checkout()`
    // (unpack-trees.c:523-568) marks every excluded path `SKIP_WORKTREE` rather
    // than writing it out. `EXTENDED` is what carries the bit through
    // serialization, and forces index version 3 — the same widening git's own
    // index gets.
    //
    // `populate_from_existing_patterns()` loads the copied file in the child's dialect
    // (unpack-trees.c:1832-1840, dir.c:3512-3523), and a file cone mode cannot read draws
    // `add_pattern_to_hashsets()`'s warnings and is matched as a non-cone list
    // (dir.c:798-936).
    let patterns = match sparse {
        true => {
            let cone = wt_repo.config_snapshot().boolean("core.sparseCheckoutCone").unwrap_or(false);
            super::sparse_checkout::UnpackPatterns::load_with_warnings(wt_repo, cone)
        }
        false => None,
    };
    if let Some((pl, warnings)) = &patterns {
        eprint!("{warnings}");
        pl.mark_new_skip_worktree(&mut index, &|_| true, false)?;
    }
    // `checkout_entry_ca()` reads the attributes of the first regular file it writes
    // (`convert_attrs()`, entry.c:584-587), and `read_attr_from_index()` asks
    // `path_in_cone_mode_sparse_checkout()` of the result index (attr.c:821), whose own
    // `init_sparse_checkout_patterns()` loads the file a second time (dir.c:1557-1574).
    if let Some((_, warnings)) = &patterns {
        let writes_a_file = index.entries().iter().any(|e| {
            use gix::index::entry::{Flags, Mode};
            matches!(e.mode, Mode::FILE | Mode::FILE_EXECUTABLE) && !e.flags.contains(Flags::SKIP_WORKTREE)
        });
        if writes_a_file {
            eprint!("{warnings}");
        }
    }
    // `add_worktree()` checks out through `unpack_trees()`, which ends in
    // `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`; the index it writes
    // therefore carries a fully valid `TREE` extension. An index built straight from a tree is
    // exactly what `prime_cache_tree()` (cache-tree.c:897) describes, so prime it from the same
    // tree rather than leaving the extension out — a later `write-tree` or `status` would
    // otherwise have to rebuild what git had already recorded.
    index.prime_cache_tree(&repo.objects, &tree)?;
    //
    // Primed, like the write options, ahead of the checkout: `check_updates()` is followed
    // at once by the index write (builtin/reset.c:522-530), and a file written in the second
    // the index is dated by stays racily clean (`is_racy_timestamp()`, read-cache.c:355-373),
    // so a later `ie_match_stat()` compares its content — through the attribute lookup that
    // loads the sparse patterns (attr.c:821) — as it does after stock git's checkout.
    let opts = repo.checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)?;
    let odb = repo.objects.clone().into_arc()?;
    crate::worktree::checkout_subset(
        &mut index,
        path,
        odb,
        &gix::progress::Discard,
        &gix::progress::Discard,
        &std::sync::atomic::AtomicBool::default(),
        opts,
    )?;
    write_reset_index(wt_repo, index.into())
}

// ---------------------------------------------------------------------------
// remove / move
// ---------------------------------------------------------------------------

/// `git worktree remove [-f] <worktree>` — port of `remove_worktree()`.
///
/// The checkout goes first and its administrative directory second, so an
/// interrupted removal leaves a prunable entry rather than a live worktree with no
/// bookkeeping. A locked worktree needs `-f -f`, and a dirty one `-f`: git counts
/// the `--force`s and treats the second as "override the lock too".
fn remove(args: &[String]) -> Result<ExitCode> {
    let mut force = 0usize;
    let mut target: Option<&str> = None;
    // `--` (or `--end-of-options`, which [`canonical_args`] respells) ends the options.
    let mut operands = false;
    for a in args {
        match a.as_str() {
            "--" if !operands => operands = true,
            s if operands && target.is_none() => target = Some(s),
            _ if operands => return usage(None, REMOVE_USAGE),
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "f") => {
                return Ok(super::show_usage(REMOVE_USAGE));
            }
            "-f" | "--force" => force += 1,
            "--no-force" => force = 0,
            s if s.starts_with('-') && s != "-" => return Ok(super::unknown_option(s, REMOVE_USAGE)),
            s if target.is_none() => target = Some(s),
            _ => return usage(None, REMOVE_USAGE),
        }
    }
    let Some(arg) = target else {
        return usage(None, REMOVE_USAGE);
    };

    let repo = crate::setup::discover()?;
    let worktrees = collect(&repo, u64::MAX)?;
    let Some(wt) = find_worktree(&repo, &worktrees, arg) else {
        return die(&format!("'{arg}' is not a working tree"));
    };
    let Some(id) = wt.id.clone() else {
        return die(&format!("'{arg}' is a main working tree"));
    };
    if force < 2 {
        if let Some(reason) = &wt.locked {
            return die(&if reason.is_empty() {
                "cannot remove a locked working tree;\nuse 'remove -f -f' to override or unlock first"
                    .to_string()
            } else {
                format!(
                    "cannot remove a locked working tree, lock reason: {reason}\nuse 'remove -f -f' to override or unlock first"
                )
            });
        }
    }
    // `if (validate_worktree(wt, &errmsg, WT_VALIDATE_WORKTREE_MISSING_OK))
    //         die(_("validation failed, cannot remove working tree: %s"), errmsg.buf);`
    // (builtin/worktree.c:1458-1460), `-f` or not.
    if let Some(errmsg) = validate_worktree(&repo, wt, true) {
        return die(&format!("validation failed, cannot remove working tree: {errmsg}"));
    }

    // `check_clean_worktree()`: git runs `status --porcelain` inside the worktree and
    // refuses on any output at all, tracked or not. A checkout that is already gone
    // (`WT_VALIDATE_WORKTREE_MISSING_OK`) skips straight to the bookkeeping.
    //
    // `delete_git_work_tree()` and `delete_git_dir()` report a failure with `error_errno()` and
    // `remove_worktree()` carries on: "there's no going back from here" (builtin/worktree.c:
    // 1463-1477, :149-162, :1411-1423). Either failure makes the status `-1`, git's 255.
    let mut failed = false;
    if wt.path.exists() {
        if force == 0 {
            // `check_clean_worktree()` starts with `validate_no_submodules()`
            // (builtin/worktree.c:1336): "all submodules are \"dirty\"".
            if let Some(code) = validate_no_submodules(&repo, wt) {
                return Ok(code);
            }
            match worktree_is_dirty(&wt.path, arg)? {
                Ok(Some(true)) => {
                    return die(&format!(
                        "'{arg}' contains modified or untracked files, use --force to delete it"
                    ));
                }
                Ok(_) => {}
                Err(code) => return Ok(code),
            }
        }
        if let Err(e) = std::fs::remove_dir_all(&wt.path) {
            eprintln!("error: failed to delete '{}': {}", path_to_string(&wt.path), errno_str(&e));
            failed = true;
        }
    }
    let worktrees_dir = repo.common_dir().join("worktrees");
    let admin = worktrees_dir.join(&id);
    let removed = match std::fs::remove_dir_all(&admin) {
        // `if (ret < 0 && errno == ENOTDIR) ret = unlink(sb.buf);`
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => std::fs::remove_file(&admin),
        other => other,
    };
    if let Err(e) = removed {
        eprintln!("error: failed to delete '{}': {}", path_to_string(&admin), errno_str(&e));
        failed = true;
    }
    // `delete_worktrees_dir_if_empty()` (builtin/worktree.c:164, called at :1427): removing the
    // last linked worktree takes `worktrees/` with it, so the repository is left as it was before
    // any worktree existed. `rmdir` fails harmlessly while other worktrees remain.
    let _ = std::fs::remove_dir(&worktrees_dir);
    Ok(ExitCode::from(if failed { 255 } else { 0 }))
}

/// Port of `validate_worktree()` (worktree.c:362-431): `None` when the worktree's `.git` file
/// names its administrative directory, else the message `move` and `remove` die with. With
/// `missing_ok` (`WT_VALIDATE_WORKTREE_MISSING_OK`) a checkout that is gone passes.
/// `read_gitfile_gently()` validates the directory the file names with `is_git_directory()`,
/// which reads its `commondir` (setup.c:312-350), so a junk `commondir` is error code 7.
fn validate_worktree(repo: &gix::Repository, wt: &Wt, missing_ok: bool) -> Option<String> {
    let wt_path = wt.path.join(".git");
    let Some(id) = &wt.id else {
        return match wt_path.is_dir() {
            true => None,
            false => Some(format!(
                "'{}' at main working tree is not the repository directory",
                path_to_string(&wt_path)
            )),
        };
    };
    // `repo_common_path_replace(wt->repo, &buf, "worktrees/%s…", wt->id)`: the common
    // directory as this process holds it, `.git` from the main worktree's top.
    let common_path = |name: String| match repo.common_dir() == repo.git_dir() {
        true => crate::setup::git_path_spelled(repo, &name),
        false => crate::hooks::absolutize(repo.common_dir()).join(name),
    };
    if !wt.path.is_absolute() {
        return Some(format!(
            "'{}' file does not contain absolute path to the working tree location",
            path_to_string(&common_path(format!("worktrees/{id}/gitdir")))
        ));
    }
    if missing_ok && std::fs::symlink_metadata(&wt.path).is_err() {
        return None;
    }
    if std::fs::symlink_metadata(&wt_path).is_err() {
        return Some(format!("'{}' does not exist", path_to_string(&wt_path)));
    }
    let path = match read_gitfile(&wt_path) {
        Ok(path) => path,
        Err(err) => {
            return Some(format!(
                "'{}' is not a .git file, error code {}",
                path_to_string(&wt_path),
                err.code()
            ));
        }
    };
    let admin = common_path(format!("worktrees/{id}"));
    let real = gix::path::realpath(crate::hooks::absolutize(&admin)).unwrap_or_else(|_| admin.clone());
    let ignore_case = repo.config_snapshot().boolean("core.ignoreCase").unwrap_or(false);
    match fspathcmp(&path_to_string(&path), &path_to_string(&real), ignore_case) {
        true => None,
        false => Some(format!(
            "'{}' does not point back to '{}'",
            path_to_string(&wt.path),
            path_to_string(&admin)
        )),
    }
}

/// Port of `validate_no_submodules()` (builtin/worktree.c:1203-1242): `move`, and `remove`
/// through `check_clean_worktree()`, refuse a worktree that holds a submodule. It does if its
/// administrative directory has a `modules/` (a submodule's absorbed git directory), or if
/// its index names a gitlink whose checkout is populated — `is_submodule_populated_gently()`
/// (submodule.c:295-305), i.e. `<wt>/<path>/.git` resolves through
/// `resolve_gitdir_gently()` as a git directory or a valid gitfile. `Some` is the refusal.
fn validate_no_submodules(repo: &gix::Repository, wt: &Wt) -> Option<ExitCode> {
    let admin = repo.common_dir().join("worktrees").join(wt.id.as_deref()?);
    let found = admin.join("modules").is_dir()
        || gix::index::File::at(
            admin.join("index"),
            repo.object_hash(),
            false,
            gix::index::decode::Options::default(),
        )
        .is_ok_and(|index| {
            index.entries().iter().any(|e| {
                if e.mode != gix::index::entry::Mode::COMMIT {
                    return false;
                }
                let dotgit = wt.path.join(gix::path::from_bstr(e.path(&index))).join(".git");
                is_git_dir(&dotgit) || read_gitfile(&dotgit).is_ok()
            })
        });
    found.then(|| {
        eprintln!("fatal: working trees containing submodules cannot be moved or removed");
        ExitCode::from(128)
    })
}

/// `git worktree move <worktree> <new-path>` — port of `move_worktree()`.
///
/// The directory is renamed first, then the two files that point at each other are
/// rewritten: `worktrees/<id>/gitdir` (which names the checkout's `.git` file) and
/// the checkout's own `.git` file (which names the administrative directory).
fn move_worktree(args: &[String]) -> Result<ExitCode> {
    // `OPT__FORCE(&force, …)` counts: one `-f` overrides a missing registered destination,
    // a locked worktree (or a missing *locked* destination) needs two.
    let mut force = 0usize;
    // `OPT_BOOL(0, "relative-paths", &use_relative_paths, …)` (worktree.c:1253).
    let mut relative: Option<bool> = None;
    let mut positionals: Vec<&str> = Vec::new();
    let mut operands = false;
    for a in args {
        match a.as_str() {
            "--" if !operands => operands = true,
            s if operands => positionals.push(s),
            // `--help-all` renders `USAGE_FULL`, the same block: no hidden entry.
            s if s == "--help" || super::asks_for_help(s, "f") => {
                return Ok(super::show_usage(MOVE_USAGE));
            }
            "-f" | "--force" => force += 1,
            "--no-force" => force = 0,
            "--relative-paths" => relative = Some(true),
            "--no-relative-paths" => relative = Some(false),
            s if s.starts_with('-') && s != "-" => return Ok(super::unknown_option(s, MOVE_USAGE)),
            s => positionals.push(s),
        }
    }
    if positionals.len() != 2 {
        return usage(None, MOVE_USAGE);
    }
    let (arg, dest_arg) = (positionals[0], positionals[1]);

    let repo = crate::setup::discover()?;
    let worktrees = collect(&repo, u64::MAX)?;
    let Some(wt) = find_worktree(&repo, &worktrees, arg) else {
        return die(&format!("'{arg}' is not a working tree"));
    };
    let Some(id) = wt.id.clone() else {
        return die(&format!("'{arg}' is a main working tree"));
    };
    // `git worktree move a b` where `b` is a directory moves the checkout *into* it,
    // keeping its own name — the same rule `mv` follows.
    let mut dest = PathBuf::from(dest_arg);
    if dest.is_dir() {
        let Some(name) = wt.path.file_name() else {
            return die(&format!(
                "could not figure out destination name from '{}'",
                path_to_string(&wt.path)
            ));
        };
        dest = dest.join(name);
    }
    // `check_candidate_path()` (builtin/worktree.c:317), which runs *before* the lock check and
    // names the destination it computed: `worktree move wt .` refuses `'./wt' already exists`,
    // not the `.` the caller typed. An empty directory there is not in the way, and a missing but
    // registered one is cleared by `-f` (`-f -f` when locked).
    if let Some(code) =
        check_candidate_path(repo.common_dir(), &worktrees, &dest, &path_to_string(&dest), force, "move")
    {
        return Ok(code);
    }
    if let Some(code) = validate_no_submodules(&repo, wt) {
        return Ok(code);
    }

    // `if (force < 2) reason = worktree_lock_reason(wt);` (worktree.c:1291-1292).
    if force < 2 {
        if let Some(reason) = &wt.locked {
            return die(&if reason.is_empty() {
                "cannot move a locked working tree;\nuse 'move -f -f' to override or unlock first"
                    .to_string()
            } else {
                format!(
                    "cannot move a locked working tree, lock reason: {reason}\nuse 'move -f -f' to override or unlock first"
                )
            });
        }
    }
    // ```c
    // if (validate_worktree(wt, &errmsg, 0))
    //         die(_("validation failed, cannot move working tree: %s"), errmsg.buf);
    // ```
    //
    // (`move_worktree()`, builtin/worktree.c:1346-1347.) `validate_worktree()` checks that
    // the checkout is still where the administrative directory says it is, and
    // its own message names the `.git` link that is missing. Without it a
    // worktree whose directory has been deleted reported the failed `rename(2)`
    // instead — a different message, and one that leaks the destination.
    if let Some(errmsg) = validate_worktree(&repo, wt, false) {
        return die(&format!("validation failed, cannot move working tree: {errmsg}"));
    }

    if let Err(e) = std::fs::rename(&wt.path, &dest) {
        return die(&format!(
            "failed to move '{}' to '{}': {}",
            path_to_string(&wt.path),
            path_to_string(&dest),
            errno_str(&e)
        ));
    }

    // `update_worktree_location(wt, dst.buf, use_relative_paths)` (worktree.c:432-457):
    // both halves of the link go through `write_worktree_linking_files()`, so they come out
    // relative when `--relative-paths` (or `worktree.useRelativePaths`, which
    // `git_worktree_config()` reads into the same variable at builtin/worktree.c:141-142)
    // asks for it, and absolute otherwise — whatever form `add` first wrote.
    let relative = relative.unwrap_or_else(|| {
        repo.config_snapshot().boolean("worktree.useRelativePaths").unwrap_or(false)
    });
    let gitdir = gix::path::realpath(repo.common_dir().join("worktrees").join(&id).join("gitdir"))?;
    let dest_abs = gix::path::realpath(&dest)?;
    if wt.path != dest_abs {
        write_worktree_linking_files(repo.common_dir(), &dest_abs.join(".git"), &gitdir, relative);
    }
    Ok(ExitCode::SUCCESS)
}

/// `check_clean_worktree()`'s question, asked of the worktree at `path`: does
/// `status --porcelain --ignore-submodules=none` have anything to say? git runs it as a
/// child with `GIT_DIR` and `GIT_WORK_TREE` pointing at the worktree
/// (builtin/worktree.c:1336-1355), so the worktree's own configuration is parsed by that
/// child, and a child that dies makes `remove` die too:
///
/// ```c
/// if (ret)
///         die_errno(_("failed to run 'git status' on '%s', code %d"), ...);
/// ```
///
/// `die_errno()` appends whatever `errno` holds, which nothing on that path sets, so the
/// tail is the text of errno 0. `Ok(None)` when the checkout cannot be opened at all, which
/// git treats as nothing to protect; `Err` is the exit code once the message is out.
fn worktree_is_dirty(path: &Path, name: &str) -> Result<std::result::Result<Option<bool>, ExitCode>> {
    if gix::open(path).is_err() {
        return Ok(Ok(None));
    }
    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["status", "--porcelain", "--ignore-submodules=none"])
        .current_dir(path)
        .env("GIT_DIR", path.join(".git"))
        .env("GIT_WORK_TREE", path)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let tail = errno_str(&std::io::Error::from_raw_os_error(0));
        eprintln!("fatal: failed to run 'git status' on '{name}', code {code}: {tail}");
        return Ok(Err(ExitCode::from(128)));
    }
    Ok(Ok(Some(!output.stdout.is_empty())))
}
