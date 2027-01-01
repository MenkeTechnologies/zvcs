//! `git read-tree` — read tree information into the index.
//!
//! Served natively through the vendored gitoxide crates, so tools on `PATH` observe
//! the same index. Every index/worktree mutation is serialized through
//! [`crate::lock::RepoLock`].
//!
//! `read-tree` prints nothing on success, so fidelity here is entirely about the
//! resulting index (entry set, stage, object id, mode, and the stat cache) and the
//! exit code / stderr text on the failure paths.
//!
//! ## Supported forms
//!
//! * `read-tree <tree-ish>...` — plain read: the index is replaced by the union of
//!   the named trees, later trees winning per path. Entries land at stage 0 with a
//!   zeroed stat cache, matching stock git.
//! * `read-tree` (no trees) — emits git's deprecation warning and empties the index.
//! * `read-tree --empty` — empty the index.
//! * `read-tree -m <tree-ish>` — one-way merge: like the plain read, except an index
//!   entry whose id and mode already match the tree keeps its stat cache and its
//!   sticky flags (skip-worktree, assume-valid, intent-to-add), because
//!   `oneway_merge()` re-adds the existing entry rather than the tree's. Refuses to
//!   run on an unmerged index, and refuses to clobber a modified tracked file.
//! * `read-tree --reset <tree-ish>` — as `-m`, but unmerged entries are discarded and
//!   the safety checks are skipped.
//! * `read-tree --prefix=<p>/ <tree-ish>` — keep the index and bind the tree under
//!   `<p>/`, refusing paths that already exist. `--prefix` is the *traversal base*,
//!   not a mode: it selects `bind_merge` only at one tree, and with two or three it
//!   runs the same `twoway_merge`/`threeway_merge` those counts always run, reading
//!   every tree path under `<p>/`. A prefix with no trailing `/` gains one, an empty
//!   prefix adds no separator at all (so `--prefix=` overlaps the index immediately),
//!   and one starting with `/` is refused before the repository is opened.
//! * `-u` (with `-m`/`--reset`/`--prefix`) — update the worktree for the paths whose
//!   index entry actually changed, and delete files the read drops. `--reset -u`
//!   additionally restores tracked files that are dirty or missing.
//! * `-i`, `-n`/`--dry-run`, `-q`/`--quiet`, `-v`/`--verbose`,
//!   `--index-output=<file>`, `--exclude-per-directory=<file>`,
//!   `--[no-]sparse-checkout`, `--[no-]recurse-submodules`, `--[no-]debug-unpack`.
//! * `--[no-]super-prefix=<p>` — the hidden `OPT__SUPER_PREFIX` that
//!   `submodule_move_head()` hands the `read-tree` it runs inside a submodule.
//!   `super_prefixed()` (unpack-trees.c:85-115) puts it in front of the path in every
//!   `ERRORMSG()` the read emits, and a nested move carries it one level deeper.
//!   `--super-prefix` with no value is stock's own
//!   `` error: option `super-prefix' requires a value `` (129, no usage block).
//!
//! Up-to-dateness is decided the way `ie_match_stat()` decides it: from the entry's
//! cached `stat` data, not from content. A file whose mtime, size, inode or owner
//! moved is "not uptodate" even when its bytes are unchanged — that is what makes
//! `read-tree -m` refuse and what makes `--reset -u` rewrite the file. Content is
//! only consulted for a racily-clean entry, exactly as `ce_modified_check_fs` does.
//! `core.trustCTime` and `core.checkStat` select the fields compared, and
//! `core.fileMode` whether the executable bit counts.
//!
//! ## Configuration honoured
//!
//! * `core.maxTreeDepth` — the tree-recursion fail-safe. A tree deeper than the
//!   limit stops the read with `error: exceeded maximum allowed tree depth` and
//!   exit 128, leaving the index untouched; the limit defaults to 2048, is read
//!   through `git_config_int` (so an unparseable value is fatal and a negative
//!   one rejects every tree), and is not charged for a `--prefix`.
//! * `core.fsync` / `core.fsyncMethod` — the index write is hardened when the
//!   `index` component is in the set.
//!
//! Options are parsed the way `parse-options` does: short switches cluster (`-mu`),
//! value-taking options accept both `--name=<v>` and `--name <v>`, every boolean has
//! its `--no-` form, `--` ends the option scan, and a usage error prints git's usage
//! block and exits 129.
//!
//! * `read-tree -m <old> <new>` — two-tree merge (`twoway_merge`), the "carry
//!   forward" table of `git-read-tree(1)`.
//! * `read-tree -m <base> <ours> <theirs>` — three-tree merge (`threeway_merge`),
//!   leaving unresolvable paths at stages 1/2/3. `--aggressive` resolves the
//!   trivial delete/delete and identical-add cases; `--trivial` refuses the whole
//!   merge (`Merge requires file-level merging`) if any path needed file-level
//!   merging. Four or more trees also run `threeway_merge`, with the last two trees
//!   as head and remote and the rest as ancestors; the ninth tree is refused
//!   (`I cannot read more than 8 trees`).
//!
//! ## Known deviations
//!
//! * The multi-tree merges decide per path over the union of the index's and the
//!   trees' paths rather than through `traverse_trees()`'s simultaneous walk. The
//!   merge functions themselves are ported verbatim; what the walk adds on top is
//!   sparse-directory handling. Directory/file-conflict detection *is* reproduced:
//!   a slot whose path is a directory in that tree, or whose parent directory is a
//!   file there, is marked the way `unpack_nondirectories()` substitutes
//!   `o->df_conflict_entry` for it, so `threeway_merge()`'s two rules that ask
//!   whether an absence was a real deletion (#14/#2ALT and #13/#3ALT) decline it.
//!   Because no sparse directory entry is ever built here, the index this verb
//!   writes is never sparse, so `prime_cache_tree()`'s sparse-directory branch
//!   (cache-tree.c:872-891) cannot be reached through `read-tree`.
//! * The `-u` untracked-collision check rejects any existing file at a path the read
//!   adds; git additionally permits it when the file is `.gitignore`d.
//! * `--[no-]sparse-checkout` gates the real filter: a `-u` read under
//!   `core.sparseCheckout` runs `unpack_trees()`'s two `mark_new_skip_worktree()`
//!   loops (unpack-trees.c:1974-1976, :2035-2043) over the finished index and
//!   then `apply_sparse_checkout()`'s worktree effects — `CE_WT_REMOVE` for a
//!   path that left the checkout area, `CE_UPDATE` for one that entered it. What
//!   is not reproduced is `verify_uptodate_sparse()`/`verify_absent_sparse()`,
//!   whose failures git downgrades to warnings inside that loop
//!   (unpack-trees.c:2064-2072). `--recurse-submodules` (and `submodule.recurse`) *does*
//!   descend, through `submodule_move_head()`: the merge functions dry-run the move
//!   of every gitlink they touch (`check_submodule_move_head()`), and a `-u` read
//!   then moves each gitlink it writes and removes each one it drops
//!   (see [`super::submodule_move`]).
//! * `--exclude-per-directory` reproduces git's "meaningless unless -u" and
//!   "must be .gitignore" gates, but the ignore file it names is not consulted,
//!   since `-u` here never overwrites an existing untracked file in the first place.
//! * `--debug-unpack` is accepted and silent; there is no `unpack-trees` to trace.
//! * `read-tree --help` renders a man page under stock git and is not reproduced.

use anyhow::Result;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice};
use gix::hash::ObjectId;
use gix::index::entry::stat::Options;
use gix::index::entry::{Flags, Mode, Stat};

use super::{Arg, LongOpt};

/// `cmd_read_tree()`'s `struct option read_tree_options[]`
/// (builtin/read-tree.c:130-170), in table order, as [`super::resolve_long`]
/// reads it. `--index-output`, `--prefix` and `--exclude-per-directory` carry
/// `PARSE_OPT_NONEG`; `--no-sparse-checkout` is an `OPT_BOOL` whose name already
/// carries the `no-`, so `--sparse-checkout` is that same entry unset.
pub(super) const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "super-prefix", neg: true, arg: Arg::Required },
    LongOpt { name: "index-output", neg: false, arg: Arg::Required },
    LongOpt { name: "empty", neg: true, arg: Arg::None },
    LongOpt { name: "verbose", neg: true, arg: Arg::None },
    LongOpt { name: "trivial", neg: true, arg: Arg::None },
    LongOpt { name: "aggressive", neg: true, arg: Arg::None },
    LongOpt { name: "reset", neg: true, arg: Arg::None },
    LongOpt { name: "prefix", neg: false, arg: Arg::Required },
    LongOpt { name: "exclude-per-directory", neg: false, arg: Arg::Required },
    LongOpt { name: "dry-run", neg: true, arg: Arg::None },
    LongOpt { name: "no-sparse-checkout", neg: true, arg: Arg::None },
    LongOpt { name: "debug-unpack", neg: true, arg: Arg::None },
    LongOpt { name: "recurse-submodules", neg: true, arg: Arg::Optional },
    LongOpt { name: "quiet", neg: true, arg: Arg::None },
];

/// The `ce_flags` bits `copy_cache_entry()` carries when a merge re-uses the old
/// entry outright (unpack-trees.c:2606) — every bit but the stage, of the ones
/// this port models.
const STICKY: Flags = Flags::ASSUME_VALID
    .union(Flags::EXTENDED)
    .union(Flags::INTENT_TO_ADD)
    .union(Flags::SKIP_WORKTREE);

/// The narrower set `merged_entry()` migrates when the content moved:
/// `old->ce_flags & (CE_SKIP_WORKTREE | CE_NEW_SKIP_WORKTREE)` (unpack-trees.c:2614).
/// `CE_EXTENDED` rides along because `Entry::write_to` only serialises the
/// extended flag word when it is set.
const MIGRATED: Flags = Flags::EXTENDED.union(Flags::SKIP_WORKTREE);

/// Parsed command line for a single `read-tree` invocation.
#[derive(Default)]
pub(super) struct Opts {
    merge: bool,               // -m
    reset: bool,               // --reset
    update: bool,              // -u
    /// `-v`/`--verbose`: `OPT__VERBOSE(&opts.verbose_update)` (builtin/read-tree.c:129),
    /// the `Updating files` meter of a `-u` unpack.
    verbose_update: bool,
    index_only: bool,          // -i
    dry_run: bool,             // -n/--dry-run
    read_empty: bool,          // --empty
    prefix: Option<String>,    // --prefix=<p>
    aggressive: bool,          // --aggressive
    trivial: bool,             // --trivial
    index_output: Option<PathBuf>, // --index-output=<file>
    /// `-q`/`--quiet`: `OPT__QUIET(&opts.quiet, ...)` (builtin/read-tree.c:163), which
    /// silences `add_rejected_path()` (unpack-trees.c:246-247).
    quiet: bool,
    /// `--no-sparse-checkout`: `o->skip_sparse_checkout`
    /// (builtin/read-tree.c, `OPT_BOOL(0, "no-sparse-checkout", ...)`), which
    /// `unpack_trees()` tests before it ever reads `info/sparse-checkout`
    /// (unpack-trees.c:1928-1934).
    skip_sparse_checkout: bool,
    /// `--[no-]recurse-submodules`; `None` falls back to `submodule.recurse`.
    recurse_submodules: Option<bool>,
    /// `--super-prefix=<p>`: `o->super_prefix`, which `submodule_move_head()` passes to
    /// the `read-tree` it runs inside a submodule (submodule.c:2187-2188) and
    /// `super_prefixed()` puts in front of every path an unpack-trees message names.
    super_prefix: Option<String>,
    trees: Vec<String>,
}

impl Opts {
    /// Whether git would set `opts.merge` internally: `--reset` and `--prefix` both
    /// imply it, which is what gates `-u`/`-i` and the "at least one tree" check.
    fn merge_like(&self) -> bool {
        self.merge || self.reset || self.prefix.is_some()
    }

    /// Whether the merge safety checks apply. `--reset` explicitly opts out of them.
    fn checked(&self) -> bool {
        (self.merge || self.prefix.is_some()) && !self.reset && !self.index_only
    }
}

/// The index-write options for a `read-tree`, which differ from every other
/// command's in one respect: the version.
///
/// ```c
/// if (opts.reset || opts.merge || opts.prefix) {
///         if (repo_read_index_unmerged(the_repository) && (opts.prefix || opts.merge))
///                 die(_("You need to resolve your current index first"));
///         stage = opts.merge = 1;
/// }
/// ```
///
/// (builtin/read-tree.c:236-241.) Only those three modes read the index they are
/// about to replace; the plain read and `--empty` leave `the_repository->index`
/// untouched, so `unpack_trees()` copies a *zero* version into its result and
/// `do_write_index()` has a version to choose — which is the one and only place
/// `GIT_INDEX_VERSION` / `index.version` reach an ordinary command.
fn write_options(repo: &gix::Repository, o: &Opts) -> gix::index::write::Options {
    if o.merge_like() {
        crate::config::index_write_options(repo)
    } else {
        crate::config::index_write_options_fresh(repo)
    }
}

/// `write_locked_index()` for the result: with `--index-output=<file>` the lock is `<file>.lock`,
/// and a lock that cannot be created (the directory is missing, say) ends the command with
/// `fatal: unable to write new index file` where the default index would have been locked
/// ahead of the read. A lock that already exists is left for the writer's own diagnostic.
fn write_index(repo: &gix::Repository, index: &mut gix::index::File, o: &Opts) -> Result<()> {
    if let Some(out) = &o.index_output {
        let mut lock = out.clone().into_os_string();
        lock.push(".lock");
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(_) => {
                let _ = std::fs::remove_file(&lock);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => crate::git_fatal!("unable to write new index file"),
        }
    }
    // Every shape, `--empty` included, is an `unpack_trees()` into the index
    // (builtin/read-tree.c:275), which marks it `updated_workdir` (unpack-trees.c:2096)
    // for the `post-index-change` hook.
    crate::index_racy::mark_updated_workdir();
    if o.update && !o.dry_run {
        crate::unpack_sparse::check_updates();
    }
    crate::index_racy::write_with(repo, index, write_options(repo, o))?;
    Ok(())
}

/// `o->internal.result.version = o->src_index->version` (unpack-trees.c:1940): the
/// result of a merge-like read is written in the version of the index it replaces,
/// so `GIT_INDEX_VERSION` / `index.version` only decide when that index was never on
/// disk (a version of zero, which `do_write_index()` resolves at read-cache.c:2865).
fn carry_version(result: &mut gix::index::File, src: &gix::index::File) {
    if !src.version_is_unset() {
        result.set_version(src.version());
    }
}

/// git's own `read-tree` usage block, byte for byte (`git read-tree -h`).
///
/// Reproduced verbatim because `parse-options` prints it on every usage error, and
/// parity compares stderr bytes. The trailing blank line is part of git's output.
const USAGE: &str = "\
usage: git read-tree [(-m [--trivial] [--aggressive] | --reset | --prefix=<prefix>)
                     [-u | -i]] [--index-output=<file>] [--no-sparse-checkout]
                     (--empty | <tree-ish1> [<tree-ish2> [<tree-ish3>]])

    --index-output <file> write resulting index to <file>
    --[no-]empty          only empty the index
    -v, --[no-]verbose    be verbose

Merging
    -m                    perform a merge in addition to a read
    --[no-]trivial        3-way merge if no file level merging required
    --[no-]aggressive     3-way merge in presence of adds and removes
    --[no-]reset          same as -m, but discard unmerged entries
    --prefix <subdirectory>/
                          read the tree into the index under <subdirectory>/
    -u                    update working tree with merge result
    --exclude-per-directory <gitignore>
                          allow explicitly ignored files to be overwritten
    -i                    don't check the working tree after merging
    -n, --[no-]dry-run    don't update the index or the work tree
    --no-sparse-checkout  skip applying sparse checkout filter
    --sparse-checkout     opposite of --no-sparse-checkout
    --[no-]debug-unpack   debug unpack-trees
    --[no-]recurse-submodules[=<checkout>]
                          control recursive updating of submodules
    -q, --[no-]quiet      suppress feedback messages

";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]super-prefix`.
/// Captured byte-for-byte from stock git 2.55.0's `git read-tree --help-all`.
const USAGE_ALL: &str = r#"usage: git read-tree [(-m [--trivial] [--aggressive] | --reset | --prefix=<prefix>)
                     [-u | -i]] [--index-output=<file>] [--no-sparse-checkout]
                     (--empty | <tree-ish1> [<tree-ish2> [<tree-ish3>]])

    --[no-]super-prefix <prefix>
                          prefixed path to initial superproject
    --index-output <file> write resulting index to <file>
    --[no-]empty          only empty the index
    -v, --[no-]verbose    be verbose

Merging
    -m                    perform a merge in addition to a read
    --[no-]trivial        3-way merge if no file level merging required
    --[no-]aggressive     3-way merge in presence of adds and removes
    --[no-]reset          same as -m, but discard unmerged entries
    --prefix <subdirectory>/
                          read the tree into the index under <subdirectory>/
    -u                    update working tree with merge result
    --exclude-per-directory <gitignore>
                          allow explicitly ignored files to be overwritten
    -i                    don't check the working tree after merging
    -n, --[no-]dry-run    don't update the index or the work tree
    --no-sparse-checkout  skip applying sparse checkout filter
    --sparse-checkout     opposite of --no-sparse-checkout
    --[no-]debug-unpack   debug unpack-trees
    --[no-]recurse-submodules[=<checkout>]
                          control recursive updating of submodules
    -q, --[no-]quiet      suppress feedback messages

"#;

/// Report a git-style fatal and return git's exit code for it.
fn fatal(msg: impl std::fmt::Display) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    Ok(ExitCode::from(128))
}

/// An unrecognised option: an `error:` line, the usage block, and 129.
fn usage_err(msg: impl std::fmt::Display) -> Result<ExitCode> {
    eprintln!("error: {msg}");
    eprint!("{USAGE}");
    Ok(ExitCode::from(129))
}

/// A malformed value for a *known* option. Still 129, but `parse-options` prints only
/// the `error:` line here — the usage block is reserved for unrecognised options.
fn opt_err(msg: impl std::fmt::Display) -> Result<ExitCode> {
    eprintln!("error: {msg}");
    Ok(ExitCode::from(129))
}

/// git's `git_parse_maybe_bool` spelling set, used by `--recurse-submodules=<v>`.
/// The empty string is false, matching `git_parse_maybe_bool_text`.
fn parse_maybe_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "yes" | "on" | "true" | "1" => Some(true),
        "no" | "off" | "false" | "0" | "" => Some(false),
        _ => None,
    }
}

/// `o->super_prefix`, set once from `--super-prefix` before the unpack runs.
static SUPER_PREFIX: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `super_prefixed()` (unpack-trees.c:85-115): the path an unpack-trees message
/// names, spelled from the top of the outermost superproject.
fn shown(path: &gix::bstr::BStr) -> String {
    format!("{}{}", SUPER_PREFIX.get().map_or("", String::as_str), path)
}

/// Report a git-style `error:` line and return git's exit code for it.
fn rejected(msg: impl std::fmt::Display) -> Result<ExitCode> {
    eprintln!("error: {msg}");
    Ok(ExitCode::from(128))
}

/// git's `core.maxTreeDepth`: the recursion fail-safe `read_tree_at()` checks on
/// entry, defaulting to 2048 off Windows (`git-config(1)`, git 2.55.0).
///
/// Read through `git_config_int`, so a value it cannot parse is fatal and a
/// *negative* one is a perfectly good number that simply rejects every tree —
/// both reproduced here (`Err` carries git's `die_bad_number` line).
fn max_tree_depth(repo: &gix::Repository) -> std::result::Result<i64, String> {
    Ok(crate::config::config_int(repo, "core.maxTreeDepth")?.unwrap_or(2048))
}

/// git's `error("exceeded maximum allowed tree depth")` — an `error:` line, but
/// exit 128, because `read_tree_at()`'s failure propagates out of `read_tree()`
/// as a die rather than as a warning.
const TOO_DEEP: &str = "exceeded maximum allowed tree depth";

/// Whether every path `index` took from a tree stays inside `max` levels of tree
/// recursion.
///
/// `read_tree_at()` enters the root tree at depth 0 and checks `depth >
/// max_allowed_tree_depth` on each recursive call, so a blob at `a/b/c/d/f.txt`
/// is reached from a tree at depth 4 and needs `core.maxTreeDepth >= 4` — which
/// is exactly the number of `/` in its path, and is how the depth is counted
/// here. Measuring the paths rather than re-walking the trees keeps the check
/// free: the entries are already in memory, and reading them again would double
/// the cost of every `read-tree` for a fail-safe that essentially never fires.
///
/// The one divergence: a tree whose deepest branch ends in an *empty* tree
/// contributes no index entry, so git counts one level that this does not.
fn within_tree_depth(index: &gix::index::File, max: i64) -> bool {
    let backing = index.path_backing();
    index.entries().iter().all(|e| {
        let depth = e.path_in(backing).iter().filter(|b| **b == b'/').count();
        i64::try_from(depth).is_ok_and(|d| d <= max)
    })
}

pub fn read_tree(args: &[String]) -> Result<ExitCode> {
    // Tolerate the subcommand being present at index 0 (dispatch strips it today).
    let argv: &[String] = match args.first() {
        Some(a) if a == "read-tree" => &args[1..],
        _ => args,
    };

    let o = match parse_args(argv)? {
        Ok(o) => o,
        Err(code) => return Ok(code),
    };
    finish(o)
}

/// `parse_options()` over git's `read-tree` option table.
///
/// Split out from [`read_tree`] because `git-merge-resolve.sh` runs
/// `git read-tree -u -m --aggressive $bases $head $remotes` with the operand
/// list interpolated *unquoted*, so an operand that looks like an option is one:
/// `git cherry-pick -Xtheirs --strategy=resolve` reaches here as `--theirs` and
/// dies as an unknown option. `super::merge_resolve` runs this scan for exactly
/// that reason, so the refusal is read-tree's own rather than a second opinion
/// about which operands are acceptable.
///
/// `Err(code)` means git already printed the diagnosis.
pub(super) fn parse_args(argv: &[String]) -> Result<std::result::Result<Opts, ExitCode>> {
    /// The scan's early exits go through `read_tree`'s own helpers, which return
    /// `Result<ExitCode>`; lift them into this function's shape.
    macro_rules! reject {
        ($e:expr) => {
            return Ok(Err($e?))
        };
    }

    let mut o = Opts::default();
    let mut only_positionals = false;
    let mut i = 0usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        i += 1;

        if only_positionals || a == "-" || !a.starts_with('-') {
            o.trees.push(a.to_string());
            continue;
        }
        if a == "--" {
            only_positionals = true;
            continue;
        }

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): an exact match, tested after the `--` break
        // above and before any table lookup, so it never abbreviates and never
        // takes an `=<value>`. It renders `USAGE_FULL`, which for `read-tree`
        // is `USAGE` plus the hidden `--super-prefix`.
        if a == "--help-all" {
            return Ok(Err(super::show_usage(USAGE_ALL)));
        }

        // ---- Short option clusters (`-mu` is accepted by parse-options). ----
        if !a.starts_with("--") {
            for c in a[1..].chars() {
                match c {
                    'm' => o.merge = true,
                    'u' => o.update = true,
                    'i' => o.index_only = true,
                    'n' => o.dry_run = true,
                    'v' => o.verbose_update = true,
                    'q' => o.quiet = true,
                    'h' => {
                        return Ok(Err(super::show_usage(USAGE)));
                    }
                    _ => reject!(usage_err(format!("unknown switch `{c}'"))),
                }
            }
            continue;
        }

        // ---- Long options: `--name` or `--name=<value>`. ----
        // The name is resolved the way `parse_long_opt()` resolves it first, so a
        // unique abbreviation reaches the arm its full spelling reaches.
        let resolved = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(Err(super::ambiguous_option(a, &first, &second, USAGE)))
            }
        };
        let a = resolved.as_ref();
        let body = &a[2..];
        let (name, inline) = match body.find('=') {
            Some(eq) => (&body[..eq], Some(&body[eq + 1..])),
            None => (body, None),
        };

        // Every arm below that takes no argument rejects an inline `=value`, which is
        // what parse-options does for OPTION_SET_INT / OPTION_BOOL.
        macro_rules! no_value {
            () => {
                if inline.is_some() {
                    reject!(opt_err(format!("option `{name}' takes no value")));
                }
            };
        }
        // A value-taking option accepts `--name=<v>` or `--name <v>`.
        macro_rules! value {
            () => {
                match inline {
                    Some(v) => v.to_string(),
                    None => match argv.get(i) {
                        Some(next) => {
                            i += 1;
                            next.clone()
                        }
                        None => reject!(opt_err(format!("option `{name}' requires a value"))),
                    },
                }
            };
        }

        match name {
            "reset" => {
                no_value!();
                o.reset = true;
            }
            "no-reset" => {
                no_value!();
                o.reset = false;
            }
            "dry-run" => {
                no_value!();
                o.dry_run = true;
            }
            "no-dry-run" => {
                no_value!();
                o.dry_run = false;
            }
            "empty" => {
                no_value!();
                o.read_empty = true;
            }
            "no-empty" => {
                no_value!();
                o.read_empty = false;
            }
            "verbose" => {
                no_value!();
                o.verbose_update = true;
            }
            "no-verbose" => {
                no_value!();
                o.verbose_update = false;
            }
            "quiet" => {
                no_value!();
                o.quiet = true;
            }
            "no-quiet" => {
                no_value!();
                o.quiet = false;
            }
            // `--trivial`/`--aggressive` only tune the three-tree merge.
            "trivial" => {
                no_value!();
                o.trivial = true;
            }
            "no-trivial" => {
                no_value!();
                o.trivial = false;
            }
            "aggressive" => {
                no_value!();
                o.aggressive = true;
            }
            "no-aggressive" => {
                no_value!();
                o.aggressive = false;
            }
            // One `OPT_BOOL` whose name already carries the `no-`, so
            // `--sparse-checkout` is that same entry unset.
            "no-sparse-checkout" => {
                no_value!();
                o.skip_sparse_checkout = true;
            }
            "sparse-checkout" => {
                no_value!();
                o.skip_sparse_checkout = false;
            }
            // `unpack-trees` tracing has no analogue here.
            "debug-unpack" | "no-debug-unpack" => no_value!(),
            "no-recurse-submodules" => {
                no_value!();
                o.recurse_submodules = Some(false);
            }
            "recurse-submodules" => {
                // The optional value is a boolean; anything else is fatal in git.
                match inline {
                    Some(v) => match parse_maybe_bool(v) {
                        Some(b) => o.recurse_submodules = Some(b),
                        None => reject!(fatal(format!("bad recurse-submodules argument: {v}"))),
                    },
                    None => o.recurse_submodules = Some(true),
                }
            }
            // `OPT__SUPER_PREFIX` (parse-options.h:573-575) is an
            // `OPT_STRING_F(..., PARSE_OPT_HIDDEN)`, so it is negatable and its
            // set sense demands a value; the unset sense restores the default `NULL`.
            "no-super-prefix" => {
                no_value!();
                o.super_prefix = None;
            }
            "super-prefix" => o.super_prefix = Some(value!()),
            "prefix" => o.prefix = Some(value!()),
            "index-output" => o.index_output = Some(PathBuf::from(value!())),
            "exclude-per-directory" => {
                let ignore_file = value!();
                // git checks both of these inside the option callback
                // (`exclude_per_directory_cb`, builtin/read-tree.c:57-71), so they
                // fire during the scan — before the tree-ishes are resolved, and
                // the `-u` test only sees the `-u` seen so far.
                if !o.update {
                    reject!(fatal("--exclude-per-directory is meaningless unless -u"));
                }
                if ignore_file != ".gitignore" {
                    reject!(fatal("--exclude-per-directory argument must be .gitignore"));
                }
            }
            _ => reject!(usage_err(format!("unknown option `{body}'"))),
        }
    }

    Ok(Ok(o))
}

/// The one check `cmd_read_tree` makes before it touches the repository, and so
/// the only one a caller can run without also performing the read.
///
/// Shared with `super::merge_resolve` for the same reason [`parse_args`] is: the
/// mode conflict is reachable from an operand that looks like an option
/// (`merge-resolve --prefix <base> -- …`), and the refusal has to be read-tree's.
pub(super) fn check_options(o: &Opts) -> Result<std::result::Result<(), ExitCode>> {
    if 1 < usize::from(o.merge) + usize::from(o.reset) + usize::from(o.prefix.is_some()) {
        return Ok(Err(fatal("Which one? -m, --reset, or --prefix?")?));
    }
    // "Prefix should not start with a directory separator" (builtin/read-tree.c:181-183).
    // It sits between the mode conflict and the lock, so it outranks every later
    // diagnosis: `--prefix=/x does-not-exist` reports the prefix, not the tree-ish.
    if o.prefix.as_deref().is_some_and(|p| p.starts_with('/')) {
        return Ok(Err(fatal("Invalid prefix, prefix cannot start with '/'")?));
    }
    Ok(Ok(()))
}

/// git's cap on how many trees one `read-tree` may name (`MAX_UNPACK_TREES`,
/// unpack-trees.h:10). `list_tree()` refuses the ninth (builtin/read-tree.c:33-34).
const MAX_UNPACK_TREES: usize = 8;

/// The base every tree path is read under, as `setup_traverse_info()` derives it
/// from `o->prefix` (tree-walk.c:192-205).
///
/// git drops one trailing `/` there and `make_traverse_path()` puts one back
/// between the base and each path, so `sub` and `sub/` both name `sub/` while
/// `sub//` names `sub//`. An empty prefix leaves `info->pathlen` at 0 and no
/// separator is inserted at all — which is why `--prefix=` binds the tree over
/// the index at the tree's own paths and immediately overlaps with it.
///
/// The prefix costs no tree-recursion levels: it is the traversal's starting
/// base, not a level descended into (verified against git 2.55.0 — a one-level
/// tree binds under a three-segment prefix even at `core.maxTreeDepth=0`).
fn traverse_base(prefix: &str) -> String {
    if prefix.is_empty() || prefix.ends_with('/') {
        prefix.to_string()
    } else {
        format!("{prefix}/")
    }
}

/// Everything `cmd_read_tree` does once `parse_options` has returned: the
/// argument validation, then the read itself.
fn finish(o: Opts) -> Result<ExitCode> {
    // ---- Argument validation, in git's own order (builtin/read-tree.c). ----
    if let Err(code) = check_options(&o)? {
        return Ok(code);
    }

    let repo = crate::setup::discover()?;

    // The index is locked and read before any tree-ish is looked at:
    //
    // ```c
    // repo_hold_locked_index(the_repository, &lock_file, LOCK_DIE_ON_ERROR);
    // …
    // if (opts.reset || opts.merge || opts.prefix) {
    //         if (repo_read_index_unmerged(the_repository) && (opts.prefix || opts.merge))
    //                 die(_("You need to resolve your current index first"));
    //         stage = opts.merge = 1;
    // }
    // ```
    //
    // (builtin/read-tree.c:191-206, the tree-ish loop at :208-216.) So an
    // unmerged index outranks a bad tree-ish, `-u -i`, the missing work tree and
    // "at least one tree"; only `--reset` reads past the conflict.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // Bound first: `index_or_empty` yields an Arc<FileSnapshot<File>>, and the
    // deref chain to &File only resolves once it is a named binding.
    let index = repo.index_or_empty()?;
    let old = gix::index::File::clone(&index);

    if o.merge_like() && !o.reset && old.entries().iter().any(|e| e.stage_raw() != 0) {
        return fatal("You need to resolve your current index first");
    }

    // Resolve every tree-ish, in git's read loop order.
    let mut tree_ids: Vec<ObjectId> = Vec::with_capacity(o.trees.len());
    for spec in &o.trees {
        // `repo_get_oid()` only has to *name* an object: a full-length hex
        // string is its own answer and the odb is never asked (see
        // [`crate::objname::full_hex`]), so an absent-but-well-formed id gets
        // past this check and fails in `list_tree()` below instead.
        let Some(id) = crate::objname::resolve(&repo, spec.as_str()) else {
            return fatal(format!("Not a valid object name {spec}"));
        };
        // `list_tree()` counts before it parses, so the ninth tree-ish is refused
        // for being the ninth even when it would not have peeled to a tree — but
        // only after its name resolved, which is `cmd_read_tree`'s own order.
        if tree_ids.len() >= MAX_UNPACK_TREES {
            return fatal(format!("I cannot read more than {MAX_UNPACK_TREES} trees"));
        }
        // `list_tree()`'s `repo_parse_tree_indirect()` returns NULL both for an
        // object the repository does not have and for one that will not peel to
        // a tree; either way `cmd_read_tree` reports the same message.
        let peeled = repo
            .find_object(id)
            .ok()
            .and_then(|obj| obj.peel_to_tree().ok());
        let Some(tree) = peeled else {
            return fatal(format!("failed to unpack tree object {spec}"));
        };
        tree_ids.push(tree.id);
    }

    if tree_ids.is_empty() && !o.read_empty && !o.merge_like() {
        eprintln!("warning: read-tree: emptying the index with no arguments is deprecated; use --empty");
    } else if !tree_ids.is_empty() && o.read_empty {
        return fatal("passing trees as arguments contradicts --empty");
    }

    if o.index_only && o.update {
        return fatal("-u and -i at the same time makes no sense");
    }
    if (o.update || o.index_only) && !o.merge_like() {
        let flag = if o.update { "-u" } else { "-i" };
        return fatal(format!("{flag} is meaningless without -m, --reset, or --prefix"));
    }
    // ```c
    // if (opts.merge && !opts.index_only)
    //         setup_work_tree(the_repository);
    // ```
    //
    // (builtin/read-tree.c:231-232.) `opts.merge` is already 1 for `--reset` and
    // `--prefix` too (`stage = opts.merge = 1`, :205), so every merge-like form
    // without `-i` refuses in a bare repository — `-u` or not — and does so
    // before "you must specify at least one tree to merge" (:239).
    if o.merge_like() && !o.index_only {
        crate::dispatch::setup_work_tree()?;
    }
    if o.merge_like() && tree_ids.is_empty() {
        return fatal("you must specify at least one tree to merge");
    }

    // `core.maxTreeDepth` bounds the tree recursion every form below performs, so
    // it is resolved once here; an unreadable value is fatal exactly as
    // `git_config_int` makes it.
    let depth_limit = match max_tree_depth(&repo) {
        Ok(limit) => limit,
        Err(message) => return fatal(message),
    };

    // Resolved before the write so `core.fsync`'s diagnostics land where git
    // prints them — while reading config, ahead of the work — rather than after.
    let fsync = match crate::config::FsyncPolicy::load(&repo) {
        Ok(policy) => policy,
        Err(message) => return fatal(message),
    };

    // The tree count alone picks the unpack function (builtin/read-tree.c:237-259):
    // two trees select `twoway_merge` and three or more `threeway_merge`, whether
    // the merge was asked for with `-m`, `--reset` or `--prefix`. Only the one-tree
    // case reads `opts.prefix`, and only to choose `bind_merge` over `oneway_merge`
    // — with more trees the prefix stays what it always is, the traversal base.
    // `o->super_prefix` and `submodule_from_ce()`'s `.gitmodules`: loaded once, before
    // the merge functions first ask (unpack-trees.c:85-115, submodule.c:750-758).
    if let Some(prefix) = &o.super_prefix {
        let _ = SUPER_PREFIX.set(prefix.clone());
    }
    let should_update = super::submodule_move::should_update_submodules(&repo, o.recurse_submodules);
    let mut subs = super::submodule_move::Recursion::new(&repo, should_update, o.super_prefix.as_deref())?;
    if o.merge_like() && tree_ids.len() > 1 {
        return multi_tree_read(&repo, &o, &old, &tree_ids, depth_limit, &fsync, subs.as_mut());
    }

    // ---- Build the index this invocation wants to end up with. ----
    let mut new_index = if o.read_empty || tree_ids.is_empty() {
        gix::index::File::from_state(
            gix::index::State::new(repo.object_hash()),
            repo.index_path(),
        )
    } else if let Some(prefix) = &o.prefix {
        match bind_prefix(&repo, &old, tree_ids[0], prefix, depth_limit)? {
            Ok(index) => index,
            Err(code) => return Ok(code),
        }
    } else {
        match union_of_trees(&repo, &tree_ids, depth_limit)? {
            Ok(index) => index,
            Err(code) => return Ok(code),
        }
    };
    // `o->internal.result.split_index = o->src_index->split_index` (unpack-trees.c:1950):
    // the index a tree read leaves behind keeps the shared half the old one stood on.
    //
    // Only when git read the old index at all, which is `if (opts.reset || opts.merge ||
    // opts.prefix) repo_read_index_unmerged(...)` (builtin/read-tree.c:201). A plain
    // `read-tree <tree>` and a `read-tree --empty` never read it, so `o->src_index` is the
    // unborn index, `o->src_index->split_index` is `NULL`, and the result is written whole
    // — the un-split git's own NEEDSWORK comment right above that line describes.
    if o.merge_like() {
        new_index.inherit_split_index(&old);
        // `merged_entry()`'s fresh entries carry no `ce->index` (unpack-trees.c:2567).
        new_index.unshare_entries_built_from_trees(&old);
        carry_version(&mut new_index, &old);
    }

    // `-m`/`--reset` carry the stat cache of entries the tree leaves untouched, so a
    // later `git status` does not see the whole tree as freshly modified.
    //
    // They carry the entry's sticky flags for the same reason: `oneway_merge()` reacts to
    // `same(old, a)` with `add_entry(o, old, update, CE_STAGEMASK)`, re-adding the *existing*
    // cache entry rather than the one built from the tree, so every `ce_flags` bit but the
    // stage survives the read. Dropping them turns a sparse-checkout index inside out —
    // `read-tree -m -u HEAD` cleared `CE_SKIP_WORKTREE` on the cone-excluded paths and left
    // `git status` reporting them as deleted. `CE_EXTENDED` rides along because
    // `Entry::write_to` only serialises the extended flag word (which holds skip-worktree and
    // intent-to-add) when it is set.
    let old_map = stage0_map(&old);
    if o.merge || o.reset {
        let backing = new_index.path_backing().to_owned();
        for e in new_index.entries_mut() {
            if let Some((id, mode, stat, flags)) = old_map.get(&e.path_in(&backing).to_owned()) {
                if *id == e.id && *mode == e.mode {
                    e.stat = *stat;
                    e.flags |= *flags & STICKY;
                } else {
                    // `merged_entry()`: "Migrate old flags over" (unpack-trees.c:2616-2617).
                    e.flags |= *flags & MIGRATED;
                }
            }
        }
    }

    // ---- Classify the paths this read touches. ----
    let new_map = stage0_map(&new_index);
    let new_paths: BTreeSet<BString> = new_map.keys().cloned().collect();
    let old_paths: BTreeSet<BString> = old_map.keys().cloned().collect();

    // Changed = added by this read, or present before with a different id/mode.
    let changed: BTreeSet<BString> = new_paths
        .iter()
        .filter(|p| match (old_map.get(*p), new_map.get(*p)) {
            (Some((oid, omode, _, _)), Some((nid, nmode, _, _))) => oid != nid || omode != nmode,
            _ => true,
        })
        .cloned()
        .collect();
    // `--prefix` never drops anything; every other form replaces the index wholesale.
    let removed: BTreeSet<BString> = if o.prefix.is_some() {
        BTreeSet::new()
    } else {
        old_paths.difference(&new_paths).cloned().collect()
    };

    // ---- Sparse checkout (unpack-trees.c:1974-1976, :2035-2075). ----
    //
    // `CE_UPDATE` on what the merge writes and `CE_WT_REMOVE` on what it drops go into the
    // sparse loops, which settle every entry of the result; `read-tree` installs no porcelain
    // messages, so a warning is an `error()` as it is met. `--reset` is
    // `UNPACK_RESET_OVERWRITE_UNTRACKED` (builtin/read-tree.c:171-172), and `-u` clears
    // `preserve_ignored` (:228-229). `unpack_trees()` loads the pattern list before its merge
    // function looks at a single entry (unpack-trees.c:1931-1936), so its warnings come ahead
    // of a refusal from the checks below.
    let sparse = super::super::unpack_sparse::SparseCheckout::with_patterns(
        sparse_patterns(&repo, &o)?,
        super::super::unpack_sparse::Opts {
            quiet: o.quiet,
            overwrite_untracked: o.reset,
            show_progress: o.verbose_update,
            ..Default::default()
        },
    );

    // ---- Merge safety checks, before touching anything. ----
    // Needed for the checks, and for `--reset -u` to know which files to restore.
    // Both are decided from `stat` data against the OLD index, which is what
    // `verify_uptodate_1`/`oneway_merge` compare against (`o->src_index`).
    // The entries whose file `unpack_trees()` compares against `o->src_index`:
    // `verify_uptodate()` of one `merged_entry()` replaces or `deleted_entry()` drops,
    // which `o->reset` waves through unless it is `CE_VALID` (unpack-trees.c:2233-2245),
    // and `oneway_merge()`'s `ie_match_stat()` of one `--reset -u` keeps (:3036-3042).
    // A racily clean regular file is hashed there with its attributes, and with them
    // the sparse patterns, read from that index (attr.c:821, dir.c:1557-1574). The merge
    // function meets them in traversal order and the first refusal stops the walk, so the
    // checks below read them path by path (`racy_read`).
    let mut racy_reads: HashSet<BString> = HashSet::new();
    let (dirty, absent) = if o.checked() || o.reset {
        let stat_ctx = StatCtx::new(&repo, &old)?;
        let dirty = worktree_dirty(&repo, &old, &stat_ctx);
        if !o.index_only {
            let backing = old.path_backing();
            for e in old.entries().iter().filter(|e| e.stage_raw() == 0) {
                let path = e.path_in(backing);
                if e.flags.intersects(Flags::SKIP_WORKTREE | Flags::UPTODATE) {
                    continue;
                }
                let replaced = removed.contains(path) || changed.contains(path);
                let compared = match o.reset {
                    true => (replaced && e.flags.contains(Flags::ASSUME_VALID)) || (!replaced && o.update),
                    false => replaced,
                };
                let full = repo.workdir_path(path);
                if compared && full.is_some_and(|full| crate::index_racy::ie_match_stat_compares_data(&repo, &old, e, &full)) {
                    racy_reads.insert(path.to_owned());
                }
            }
        }
        let absent = if o.reset && o.update {
            worktree_absent(&repo, &old, &stat_ctx)
        } else {
            HashSet::new()
        };
        (dirty, absent)
    } else {
        (HashSet::new(), HashSet::new())
    };

    // `verify_uptodate()` on an entry `merged_entry()`/`deleted_entry()` replaces: a
    // `CE_SKIP_WORKTREE` one is looked at even under `--reset`, unless the sparse checkout keeps
    // it out, and so is a `CE_VALID` one (unpack-trees.c:2233-2239, :2275-2278).
    let skip_check = match o.index_only {
        true => None,
        false => Some(crate::merge_guard::SkipWorktreeUptodate::new(&repo, &old, sparse_patterns(&repo, &o)?)?),
    };
    let not_uptodate = |path: &BString| {
        let Some(check) = &skip_check else {
            return false;
        };
        match old.entry_by_path_and_stage(path.as_bstr(), gix::index::entry::Stage::Unconflicted) {
            Some(e) if e.flags.contains(Flags::SKIP_WORKTREE) => check.rejects(&repo, e, path.as_bstr()),
            Some(e) if o.reset && !e.flags.contains(Flags::ASSUME_VALID) => false,
            _ => dirty.contains(path),
        }
    };
    // `oneway_merge()`'s gitlinks under `--recurse-submodules`: a kept one gets `CE_UPDATE`
    // when `verify_uptodate()` passes it (unpack-trees.c:3045-3047).
    let mut kept_gitlinks: BTreeSet<BString> = BTreeSet::new();
    let mut submodule_checks = |path: &BString| -> Result<std::result::Result<(), String>> {
        let Some(subs) = &subs else { return Ok(Ok(())) };
        let old = old_map.get(path).map(|(id, mode, _, flags)| (*id, *mode, *flags));
        let new = new_map.get(path).map(|(id, mode, _, _)| (*id, *mode));
        Ok(match oneway_submodule(subs, &o, path.as_bstr(), old, new)? {
            Ok(true) => {
                kept_gitlinks.insert(path.clone());
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(msg) => Err(msg),
        })
    };
    let is_submodule_link = |entry: Option<&(ObjectId, Mode, Stat, Flags)>, path: &BString| {
        entry.is_some_and(|(_, mode, _, _)| *mode == Mode::COMMIT) && subs.as_ref().is_some_and(|s| s.is_submodule(path.as_bstr()))
    };
    let racy_read = |path: &BString| {
        if racy_reads.contains(path) {
            crate::unpack_sparse::convert_attrs(
                &repo,
                path.as_bstr(),
                crate::unpack_sparse::Istate::Source,
                crate::unpack_sparse::Direction::Checkin,
            );
        }
    };
    if o.reset && !o.index_only {
        for path in old_paths.union(&new_paths) {
            racy_read(path);
            let loses_content = removed.contains(path) || changed.contains(path);
            if loses_content && old_map.contains_key(path) && not_uptodate(path) {
                return rejected(format!("Entry '{}' not uptodate. Cannot merge.", shown(path.as_bstr())));
            }
            if let Err(msg) = submodule_checks(path)? {
                return rejected(msg);
            }
        }
    }
    if o.checked() {
        // `merged_entry()` gives a new entry `CE_NEW_SKIP_WORKTREE` before its `verify_absent()`,
        // which returns at once for it unless `o->skip_sparse_checkout` (unpack-trees.c:2540-2541,
        // :2582-2588): in a sparse checkout the check waits for the sparse loops.
        let sparse = sparse.is_some();
        for path in old_paths.union(&new_paths) {
            racy_read(path);
            let loses_content = removed.contains(path)
                || (changed.contains(path) && old_map.contains_key(path));
            // A submodule's gitlink is up to date by the dry-run move, not by its stat
            // data (unpack-trees.c:2244-2253), and is not an untracked file in the way
            // of a new one (:2510-2531): [`oneway_submodule`] decides both.
            if loses_content && !is_submodule_link(old_map.get(path), path) && not_uptodate(path) {
                return rejected(format!(
                    "Entry '{}' not uptodate. Cannot merge.",
                    shown(path.as_bstr())
                ));
            }
            if let Err(msg) = submodule_checks(path)? {
                return rejected(msg);
            }
            // A file we are about to create must not already exist untracked, but
            // only when we would actually write it (`-u`).
            if o.update
                && !sparse
                && changed.contains(path)
                && !old_map.contains_key(path)
                && !is_submodule_link(new_map.get(path), path)
            {
                let exists = repo
                    .workdir_path(path.as_bstr())
                    .is_some_and(|p| p.symlink_metadata().is_ok());
                if exists {
                    return rejected(format!(
                        "Untracked working tree file '{}' would be overwritten by merge.",
                        shown(path.as_bstr())
                    ));
                }
            }
        }
    }

    if o.dry_run && sparse.is_none() {
        return Ok(ExitCode::SUCCESS);
    }
    if sparse.is_none() {
        // `o->internal.result` replaced the index: an `index_state` nothing has loaded
        // (unpack-trees.c:2097-2098), whose `do_write_index()` smudges a racily clean entry
        // with its attributes read from it (read-cache.c:2902).
        super::super::unpack_sparse::fresh_index();
    }

    // ---- Worktree update. ----
    if o.update {
        // `--reset` also restores tracked files that drifted from the index.
        let mut wanted = changed.clone();
        if o.reset {
            // `oneway_merge`: for an entry the tree leaves alone, `--reset -u`
            // still writes the file when `lstat()` fails *or* `ie_match_stat()`
            // reports a change — so a deleted worktree file comes back even
            // though its index entry never moved.
            // A `CE_SKIP_WORKTREE` entry never is: `oneway_merge()` asks
            // `!ce_skip_worktree(old)` first (unpack-trees.c:3036-3037).
            wanted.extend(
                new_paths
                    .iter()
                    .filter(|p| dirty.contains(*p) || absent.contains(*p))
                    .filter(|p| {
                        changed.contains(*p)
                            || !old_map.get(*p).is_some_and(|(.., flags)| flags.contains(Flags::SKIP_WORKTREE))
                    })
                    .cloned(),
            );
        }
        wanted.extend(kept_gitlinks);
        let mut removed = removed.clone();
        if let Some(sparse) = &sparse {
            sparse.apply(&repo, &old, &mut new_index, &mut wanted, &mut removed)?;
        }
        // `check_updates()` returns before touching the worktree under `-n` (unpack-trees.c:441-445).
        if o.dry_run {
            return Ok(ExitCode::SUCCESS);
        }
        check_updates(&repo, &old, &mut new_index, &wanted, &removed, subs.as_mut(), o.verbose_update)?;
    }

    // ---- Persist. ----
    if let Some(out) = &o.index_output {
        new_index.set_path(out.clone());
    }
    // "When reading only one tree (either the most basic form, `-m ent` or
    // `--reset ent` form), we can obtain a fully valid cache-tree because the index
    // must match exactly what came from the tree" (builtin/read-tree.c:281-290).
    // That precondition holds here for the same reason it holds in git: every entry
    // above took its id and mode from `tree_ids[0]`, and what `-m`/`--reset` carry
    // forward from the old index is stat data and sticky flags, neither of which a
    // tree records. A `--prefix` read is excluded because the index then holds the
    // old entries *plus* the bound tree, which is not any single tree.
    //
    // Every other shape goes through `unpack_trees()`'s parting
    // `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)` instead, which
    // validates a node only when the tree it would serialise is already in the odb
    // and writes nothing.
    //
    // The untracked cache rides along with the split index: only an index git read has one
    // to move onto the result.
    if o.merge_like() {
        super::write_tree::carry_untracked_cache(&old, &mut new_index);
    }
    match (tree_ids.len(), o.prefix.as_ref()) {
        (1, None) => {
            new_index.prime_cache_tree(&repo.objects, &tree_ids[0])?;
            super::write_tree::prepare_offset_table(&repo, &mut new_index);
        }
        _ => super::write_tree::rebuild_cache_tree(&repo, &mut new_index),
    }
    write_index(&repo, &mut new_index, &o)?;
    // `core.fsync=index` (or an aggregate that contains it) hardens the index git
    // has just rewritten; the default set does not, so this is normally a no-op.
    fsync.harden_path(crate::config::FsyncComponent::Index, new_index.path());

    Ok(ExitCode::SUCCESS)
}

/// The pattern list `unpack_trees()` would consult, or `None` when it would not
/// consult one at all.
///
/// ```c
/// if (!cfg->apply_sparse_checkout || !o->update)
///         o->skip_sparse_checkout = 1;
/// if (!o->skip_sparse_checkout) {
///         memset(&pl, 0, sizeof(pl));
///         free_pattern_list = 1;
///         populate_from_existing_patterns(o, &pl);
/// }
/// ```
///
/// (unpack-trees.c:1928-1934.) `cfg->apply_sparse_checkout` is `core.sparseCheckout`
/// (environment.c:549-551), and `!o->update` is why a read without `-u` never
/// touches the skip-worktree bits however sparse the worktree is.
fn sparse_patterns(
    repo: &gix::Repository,
    o: &Opts,
) -> Result<Option<super::sparse_checkout::UnpackPatterns>> {
    if o.skip_sparse_checkout || !o.update {
        return Ok(None);
    }
    let cfg = repo.config_snapshot();
    if cfg.boolean("core.sparseCheckout") != Some(true) {
        return Ok(None);
    }
    // `populate_from_existing_patterns()` reads the file in the dialect the
    // process was configured with, not whatever the file's writer used (dir.c:3513).
    let cone = cfg.boolean("core.sparseCheckoutCone").unwrap_or(false);
    drop(cfg);
    Ok(super::sparse_checkout::UnpackPatterns::load(repo, cone))
}

/// The index built by reading `tree_ids` in order: the union of their entries, with
/// a later tree replacing an earlier one at the same path. All entries are stage 0
/// with a zeroed stat cache, which is what stock git produces for a plain read.
///
/// Each tree is checked against `depth_limit` (`core.maxTreeDepth`) as it is read,
/// so a too-deep tree stops the read before the index is touched — git leaves the
/// old index in place on this failure.
fn union_of_trees(
    repo: &gix::Repository,
    tree_ids: &[ObjectId],
    depth_limit: i64,
) -> Result<std::result::Result<gix::index::File, ExitCode>> {
    let mut index = repo.index_from_tree(&tree_ids[0])?;
    if !within_tree_depth(&index, depth_limit) {
        eprintln!("error: {TOO_DEEP}");
        return Ok(Err(ExitCode::from(128)));
    }
    for id in &tree_ids[1..] {
        let extra = repo.index_from_tree(id)?;
        if !within_tree_depth(&extra, depth_limit) {
            eprintln!("error: {TOO_DEEP}");
            return Ok(Err(ExitCode::from(128)));
        }
        let extra_paths: HashSet<BString> = {
            let backing = extra.path_backing();
            extra.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
        };
        index.remove_entries(|_, path, _| extra_paths.contains(&path.to_owned()));
        let backing = extra.path_backing().to_owned();
        for e in extra.entries() {
            index.dangerously_push_entry(e.stat, e.id, e.flags, e.mode, e.path_in(&backing));
        }
        index.sort_entries();
    }
    Ok(Ok(index))
}

/// `--prefix=<p>`: keep `old` and add every entry of `tree` under `<p>/`.
///
/// Reached only for the one-tree case: `bind_merge` is the single unpack function
/// git guards with `if (o->merge_size != 1) BUG(...)`, and `cmd_read_tree` only
/// selects it when exactly one tree was named. With more trees `--prefix` is still
/// honoured, but through [`multi_tree_read`]'s two- and three-tree merges.
///
/// Returns `Err(ExitCode)` for git's bind-overlap rejection and for the
/// `core.maxTreeDepth` rejection, so the caller can exit with git's code and
/// message instead of an `anyhow` error. The depth is measured on the tree as
/// read, *before* the prefix is applied — see [`traverse_base`].
fn bind_prefix(
    repo: &gix::Repository,
    old: &gix::index::File,
    tree: ObjectId,
    prefix: &str,
    depth_limit: i64,
) -> Result<std::result::Result<gix::index::File, ExitCode>> {
    let prefix = traverse_base(prefix);

    let existing: HashSet<BString> = {
        let backing = old.path_backing();
        old.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
    };

    let mut index = gix::index::File::clone(old);
    let from_tree = repo.index_from_tree(&tree)?;
    if !within_tree_depth(&from_tree, depth_limit) {
        eprintln!("error: {TOO_DEEP}");
        return Ok(Err(ExitCode::from(128)));
    }
    let backing = from_tree.path_backing().to_owned();
    let mut bound: Vec<(BString, &gix::index::Entry)> = Vec::with_capacity(from_tree.entries().len());
    for e in from_tree.entries() {
        let mut path = BString::from(prefix.as_bytes());
        path.extend_from_slice(e.path_in(&backing).as_ref());
        if existing.contains(&path) {
            let shown = path.to_str_lossy();
            eprintln!("error: Entry '{shown}' overlaps with '{shown}'.  Cannot bind.");
            return Ok(Err(ExitCode::from(128)));
        }
        bound.push((path, e));
    }

    // `merged_entry()` hands every bound entry to `add_index_entry(&o->result, ce,
    // ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE)`, and that runs
    // `check_file_directory_conflict()` → `has_dir_name()`:
    //
    // ```c
    // if (!(istate->cache[pos]->ce_flags & CE_REMOVE)) {
    //         retval = -1;
    //         if (!ok_to_replace)
    //                 break;
    //         remove_index_entry_at(istate, pos);
    //         continue;
    // }
    // ```
    //
    // (read-cache.c.) `ok_to_replace` is set here, so an existing entry whose whole
    // name is a *leading directory* of the entry being added is dropped rather than
    // diagnosed. In `submodule`'s shape that is the gitlink `sub`: binding the tree
    // under `sub/` adds `sub/README.md`, whose leading directory `sub` already names
    // an entry, and git removes it. Keeping both left an index no stock git will
    // write a tree from — `git write-tree` on it is
    // `fatal: git write-tree: not a valid object name sub` (exit 128), which is
    // exactly what the interop probe reported against this verb.
    //
    // The removal happens inside `add_index_entry()`, so the victim is never marked
    // `CE_REMOVE` and `check_updates()`'s `unlink_entry()` loop never sees it: `-u`
    // does not delete its worktree file, which is why `removed` stays empty for a
    // `--prefix` read.
    let victims: HashSet<BString> = {
        let mut out = HashSet::new();
        for (path, _) in &bound {
            for (i, b) in path.iter().enumerate() {
                if *b == b'/' {
                    let dir = BString::from(&path[..i]);
                    if existing.contains(&dir) {
                        out.insert(dir);
                    }
                }
            }
        }
        out
    };
    if !victims.is_empty() {
        // `index_name_stage_pos()` looks the directory name up at the stage of the
        // entry being added, and a tree-derived entry is always stage 0.
        index.remove_entries(|_, path, entry| {
            entry.stage() == gix::index::entry::Stage::Unconflicted
                && victims.contains(&path.to_owned())
        });
    }
    for (path, e) in bound {
        index.dangerously_push_entry(e.stat, e.id, e.flags, e.mode, path.as_bstr());
    }
    index.sort_entries();
    Ok(Ok(index))
}

/// `read-tree -m`, `--reset` or `--prefix` with two or more trees: the two- and
/// three-tree merges of `unpack-trees.c`.
///
/// Decisions are made per path over the union of the index's and the trees'
/// paths, rather than by `traverse_trees()`'s simultaneous walk. Every merge
/// function is a faithful port; what the walk adds beyond them is
/// directory/file-conflict detection (git substitutes `o->df_conflict_entry` for
/// a slot whose path is a directory in that tree) and sparse-directory handling.
/// Neither is reproduced here, so a path that is a file in one tree and a
/// directory in another is merged as if the directory side were simply absent.
///
/// `--prefix=<p>` is the traversal base ([`traverse_base`]), so every tree path
/// is read at `<p>/<path>` and nothing else changes: index entries outside the
/// prefix reach the merge function with all tree slots absent, which is exactly
/// what git's pre-traversal and left-over `unpack_index_entry()` loops
/// (unpack-trees.c:1992-2027) hand it, and `twoway_merge`'s "4 and 5" arm is what
/// carries them through unchanged.
#[allow(clippy::too_many_arguments)]
fn multi_tree_read(
    repo: &gix::Repository,
    o: &Opts,
    old: &gix::index::File,
    tree_ids: &[ObjectId],
    depth_limit: i64,
    fsync: &crate::config::FsyncPolicy,
    subs: Option<&mut super::submodule_move::Recursion>,
) -> Result<ExitCode> {
    // Each tree, flattened to path → entry under the traversal base, with
    // `core.maxTreeDepth` charged against the tree as read — the prefix is the
    // base the walk starts from, not a level it descends into.
    let base = o.prefix.as_deref().map(traverse_base).unwrap_or_default();
    let mut trees: Vec<HashMap<BString, Ce>> = Vec::with_capacity(tree_ids.len());
    for id in tree_ids {
        let from_tree = repo.index_from_tree(id)?;
        if !within_tree_depth(&from_tree, depth_limit) {
            eprintln!("error: {TOO_DEEP}");
            return Ok(ExitCode::from(128));
        }
        let backing = from_tree.path_backing();
        trees.push(
            from_tree
                .entries()
                .iter()
                .map(|e| {
                    let mut path = BString::from(base.as_bytes());
                    path.extend_from_slice(e.path_in(backing).as_ref());
                    (path, Ce { id: e.id, mode: e.mode, conflicted: false })
                })
                .collect(),
        );
    }

    // `read_index_unmerged()` collapses a conflicted path into one `CE_CONFLICTED`
    // existence marker; `-m` has already refused such an index, so this only
    // matters under `--reset`.
    let mut index_slots: HashMap<BString, Ce> = HashMap::new();
    let mut old_stats: HashMap<BString, Stat> = HashMap::new();
    let mut old_flags: HashMap<BString, Flags> = HashMap::new();
    {
        let backing = old.path_backing();
        for e in old.entries() {
            let path = e.path_in(backing).to_owned();
            let conflicted = e.stage_raw() != 0;
            let slot = Ce { id: e.id, mode: e.mode, conflicted };
            match index_slots.get(&path) {
                // Keep the first (lowest) stage, as `read_index_unmerged` does.
                Some(existing) if existing.conflicted => {}
                _ => {
                    index_slots.insert(path.clone(), slot);
                    old_stats.insert(path.clone(), e.stat);
                    old_flags.insert(path, e.flags);
                }
            }
        }
    }

    let mut paths: BTreeSet<BString> = index_slots.keys().cloned().collect();
    for tree in &trees {
        paths.extend(tree.keys().cloned());
    }

    // Every directory each tree holds, so a slot's absence can be told apart from
    // a directory/file collision. `traverse_trees_recursive()` (unpack-trees.c)
    // passes `mask & ~dirmask` down as `info->df_conflicts`, and
    // `unpack_nondirectories()` turns `info->df_conflicts | dirmask` into
    // `o->df_conflict_entry` slots — so a tree conflicts on a path when the path is
    // a directory there, or when any ancestor of it is a file there.
    let tree_dirs: Vec<HashSet<BString>> = trees
        .iter()
        .map(|tree| {
            let mut dirs: HashSet<BString> = HashSet::new();
            for path in tree.keys() {
                let mut cut = path.len();
                while let Some(slash) = path[..cut].iter().rposition(|b| *b == b'/') {
                    let dir = BString::from(&path[..slash]);
                    let fresh = dirs.insert(dir);
                    if !fresh {
                        break;
                    }
                    cut = slash;
                }
            }
            dirs
        })
        .collect();

    // `unpack_trees()` loads the pattern list before its merge function looks at a single entry
    // (unpack-trees.c:1931-1936), so its warnings come ahead of a refusal from the traversal.
    let sparse_unpack = super::super::unpack_sparse::SparseCheckout::with_patterns(
        sparse_patterns(repo, o)?,
        super::super::unpack_sparse::Opts {
            quiet: o.quiet,
            overwrite_untracked: o.reset,
            show_progress: o.verbose_update,
            ..Default::default()
        },
    );
    let stat_ctx = StatCtx::new(repo, old)?;
    let patterns = sparse_patterns(repo, o)?;
    let sparse = patterns.is_some();
    let skip = crate::merge_guard::SkipWorktreeUptodate::new(repo, old, patterns)?;
    let ctx = MergeCtx {
        repo,
        old,
        stat: &stat_ctx,
        skip: &skip,
        update: o.update,
        index_only: o.index_only,
        reset: o.reset,
        aggressive: o.aggressive,
        sparse,
        subs: subs.as_deref(),
        died: std::cell::RefCell::new(None),
    };
    // `is_index_unborn()`: an index that was never written has nothing to carry.
    let initial_checkout = old.entries().is_empty();
    let head_idx = if trees.len() == 2 { 1 } else { trees.len() - 1 };

    let mut result: Vec<(BString, Ce, u8, bool)> = Vec::new();
    let mut removed: BTreeSet<BString> = BTreeSet::new();
    let mut nontrivial = false;

    for path in &paths {
        let mut stages: Vec<Option<Ce>> = Vec::with_capacity(trees.len() + 1);
        let mut df_conflict: Vec<bool> = Vec::with_capacity(trees.len() + 1);
        stages.push(index_slots.get(path).copied());
        df_conflict.push(false);
        for (tree, dirs) in trees.iter().zip(&tree_dirs) {
            let slot = tree.get(path).copied();
            df_conflict
                .push(slot.is_none() && (dirs.contains(path) || ancestor_is_file(tree, path)));
            stages.push(slot);
        }

        let verdict = if trees.len() == 2 {
            twoway_merge(
                &ctx,
                [stages[0], stages[1], stages[2]],
                path.as_bstr(),
                initial_checkout,
            )
        } else {
            threeway_merge(&ctx, &stages, head_idx, &df_conflict, path.as_bstr()).map(|(v, nt)| {
                nontrivial |= nt;
                v
            })
        };
        match verdict {
            Ok(Verdict::Keep(kept)) => {
                for (ce, stage) in kept {
                    result.push((path.clone(), ce, stage, false));
                }
            }
            Ok(Verdict::Merge { ce, update }) => result.push((path.clone(), ce, 0, update)),
            Ok(Verdict::Delete) => {
                removed.insert(path.clone());
            }
            Ok(Verdict::Nothing) => {}
            Err(message) => {
                // A `die()` inside a dry-run submodule move ends the command there.
                if let Some(err) = ctx.died.borrow_mut().take() {
                    return Err(err);
                }
                return rejected(message);
            }
        }
    }

    // `--trivial`: refuse a merge any path could not resolve without file-level
    // merging, after the whole traversal (unpack_trees.c).
    if o.trivial && nontrivial {
        return rejected("Merge requires file-level merging");
    }

    // A path that stays in the index but was not in the result set is gone.
    let kept_paths: HashSet<&BString> = result.iter().map(|(p, ..)| p).collect();
    for path in index_slots.keys() {
        if !kept_paths.contains(path) {
            removed.insert(path.clone());
        }
    }

    // ---- Assemble the result index. ----
    let mut new_index =
        gix::index::File::from_state(gix::index::State::new(repo.object_hash()), repo.index_path());
    // `o->internal.result.split_index = o->src_index->split_index` (unpack-trees.c:1950).
    new_index.inherit_split_index(old);
    carry_version(&mut new_index, old);
    let mut wanted: BTreeSet<BString> = BTreeSet::new();
    for (path, ce, stage, update) in &result {
        // "Take the stat information from stage0": an entry carried through
        // unchanged keeps the stat cache it already had, so a later `git status`
        // does not see the whole index as freshly touched.
        let stat = match old_stats.get(path) {
            Some(stat) if !*update => *stat,
            _ => Stat::default(),
        };
        // ```c
        // if (same(old, merge)) {
        //         copy_cache_entry(merge, old);
        //         update = 0;
        // } else {
        //         …
        //         /* Migrate old flags over */
        //         update |= old->ce_flags & (CE_SKIP_WORKTREE | CE_NEW_SKIP_WORKTREE);
        // ```
        //
        // (`merged_entry()`, unpack-trees.c:2605-2614.) An entry the merge leaves
        // alone is the old `cache_entry` verbatim, so every `ce_flags` bit but the
        // stage survives; one whose content moved keeps only the skip-worktree
        // bit. `twoway_merge`'s "4 and 5" arm re-adds the old entry outright and
        // lands in the first case. Dropping these turned a sparse index inside
        // out on any two- or three-tree read.
        let mut flags = gix::index::entry::Flags::from(stage_enum(u32::from(*stage)));
        if let Some(had) = old_flags.get(path) {
            flags |= *had & if *update { MIGRATED } else { STICKY };
        }
        new_index.dangerously_push_entry(stat, ce.id, flags, ce.mode, path.as_bstr());
        if *update && *stage == 0 {
            wanted.insert(path.clone());
        }
    }
    new_index.sort_entries();
    // `merged_entry()`'s fresh entries carry no `ce->index` (unpack-trees.c:2567).
    new_index.unshare_entries_built_from_trees(old);

    // Sparse checkout loops #1 and #2 (unpack-trees.c:1974-1976, :2035-2075), as in the
    // single-tree read: they settle every entry of the result, and `apply_sparse_checkout()`
    // turns each crossing into a worktree write or a worktree removal.
    let mut removed = removed;
    match &sparse_unpack {
        Some(sparse) => sparse.apply(repo, old, &mut new_index, &mut wanted, &mut removed)?,
        // `o->internal.result` replaced the index: an `index_state` nothing has loaded
        // (unpack-trees.c:2097-2098).
        None => super::super::unpack_sparse::fresh_index(),
    }
    // `-n` stops at `check_updates()`, which returns before touching the worktree
    // (unpack-trees.c:442-446), and `cmd_read_tree()` writes no index (builtin/read-tree.c:
    // 278-279): what it prints is the sparse loops' warnings above.
    if o.dry_run {
        return Ok(ExitCode::SUCCESS);
    }

    if o.update {
        check_updates(repo, old, &mut new_index, &wanted, &removed, subs, o.verbose_update)?;
    }

    if let Some(out) = &o.index_output {
        new_index.set_path(out.clone());
    }
    // Two or more trees never reach `prime_cache_tree()` (builtin/read-tree.c:287),
    // so all this index gets is `unpack_trees()`'s repair pass: nodes whose tree the
    // repository already has keep an id, everything else — including every node above
    // an unmerged path — comes out invalid.
    super::write_tree::carry_untracked_cache(old, &mut new_index);
    super::write_tree::rebuild_cache_tree(repo, &mut new_index);
    write_index(repo, &mut new_index, o)?;
    fsync.harden_path(crate::config::FsyncComponent::Index, new_index.path());
    Ok(ExitCode::SUCCESS)
}

/// Is some proper ancestor directory of `path` a *file* in this tree?
///
/// `traverse_trees_recursive()` cannot descend into a name that is a blob, so every
/// path under it arrives at the merge as `o->df_conflict_entry` rather than as a
/// plain absence.
fn ancestor_is_file(tree: &HashMap<BString, Ce>, path: &BString) -> bool {
    let mut cut = path.len();
    while let Some(slash) = path[..cut].iter().rposition(|b| *b == b'/') {
        if tree.contains_key(path[..slash].as_bstr()) {
            return true;
        }
        cut = slash;
    }
    false
}

/// Map a raw stage number (0..=3) to gitoxide's `Stage`.
fn stage_enum(stage: u32) -> gix::index::entry::Stage {
    use gix::index::entry::Stage;
    match stage {
        0 => Stage::Unconflicted,
        1 => Stage::Base,
        2 => Stage::Ours,
        _ => Stage::Theirs,
    }
}

// ---------------------------------------------------------------------------
// The two- and three-tree merges (`unpack-trees.c`)
// ---------------------------------------------------------------------------

/// One `src[]` slot of `unpack_trees`' merge functions: an index or tree entry.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Ce {
    id: ObjectId,
    mode: Mode,
    /// `CE_CONFLICTED`, which `same()` treats as "never equal to anything".
    conflicted: bool,
}

/// git's `same()`: two slots agree when both are absent, or both are present,
/// unconflicted, and carry the same mode and object id.
fn same(a: Option<Ce>, b: Option<Ce>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => !(a.conflicted || b.conflicted) && a.mode == b.mode && a.id == b.id,
        _ => false,
    }
}

/// What the merge decided for one path.
enum Verdict {
    /// `keep_entry()`: carry the slot through at the given stage, untouched.
    Keep(Vec<(Ce, u8)>),
    /// `merged_entry()`: the result is this slot at stage 0. `update` is git's
    /// `CE_UPDATE` — cleared when the old index entry already matched, which is
    /// what stops a matching worktree file from being rewritten.
    Merge { ce: Ce, update: bool },
    /// `deleted_entry()`: the path leaves the index (and the worktree under `-u`).
    Delete,
    /// The path contributes nothing (git's `return 0` with no `add_entry`).
    Nothing,
}

/// The safety checks and option state the merge functions consult.
struct MergeCtx<'a> {
    repo: &'a gix::Repository,
    old: &'a gix::index::File,
    stat: &'a StatCtx,
    /// `verify_uptodate()` for a `CE_SKIP_WORKTREE` entry.
    skip: &'a crate::merge_guard::SkipWorktreeUptodate,
    update: bool,
    index_only: bool,
    reset: bool,
    aggressive: bool,
    /// `!o->skip_sparse_checkout`: a sparse checkout the run updates.
    sparse: bool,
    /// `submodule_from_ce()`'s answers under `--recurse-submodules`.
    subs: Option<&'a super::submodule_move::Recursion>,
    /// A `die()` met inside a dry-run submodule move, handed back to the caller
    /// in place of the merge function's error string.
    died: std::cell::RefCell<Option<anyhow::Error>>,
}

impl MergeCtx<'_> {
    /// git's `verify_uptodate()`: refuse to overwrite a worktree file that has
    /// drifted from the index entry naming it.
    fn verify_uptodate(&self, path: &gix::bstr::BStr) -> std::result::Result<(), String> {
        if self.index_only {
            return Ok(());
        }
        let Some(entry) = self.old.entry_by_path(path) else {
            return Ok(());
        };
        // "CE_VALID and CE_SKIP_WORKTREE cheat, we better check again": only an entry
        // carrying neither lets `o->reset` through unchecked (unpack-trees.c:2233-2239), and
        // a skip-worktree one the sparse checkout keeps out is `verify_uptodate()`'s own exit
        // (:2275-2278).
        if entry.flags.contains(Flags::SKIP_WORKTREE) {
            return match self.skip.rejects(self.repo, entry, path) {
                false => Ok(()),
                true => Err(format!("Entry '{}' not uptodate. Cannot merge.", shown(path))),
            };
        }
        if self.reset && !entry.flags.contains(Flags::ASSUME_VALID) {
            return Ok(());
        }
        if let Some(verdict) = self.submodule_uptodate(entry.id, entry.mode, path) {
            return verdict;
        }
        // `ie_match_stat()` of a racily clean regular file hashes it with its attributes, and
        // with them the sparse patterns, read from `o->src_index` (attr.c:821,
        // dir.c:1557-1574); git returns before it for a `ce_uptodate()` one
        // (unpack-trees.c:2240-2241).
        if !entry.flags.contains(Flags::UPTODATE)
            && self.repo.workdir_path(path).is_some_and(|full| {
                crate::index_racy::ie_match_stat_compares_data(self.repo, self.old, entry, &full)
            })
        {
            crate::unpack_sparse::convert_attrs(
                self.repo,
                path,
                crate::unpack_sparse::Istate::Source,
                crate::unpack_sparse::Direction::Checkin,
            );
        }
        match self.stat.probe(self.repo, entry, path) {
            // `errno == ENOENT` is up to date: there is nothing to lose.
            Probe::Absent | Probe::Uptodate => Ok(()),
            Probe::Changed => Err(format!(
                "Entry '{}' not uptodate. Cannot merge.",
                shown(path.as_bstr())
            )),
        }
    }

    /// git's `verify_absent()`: refuse to write over an untracked worktree file.
    ///
    /// `overwritten` picks between git's two messages — a path being created
    /// clobbers a file, a path being dropped removes one.
    ///
    /// `ce` is the entry being verified, when the caller has one, for
    /// [`Self::absent_submodule`].
    fn verify_absent(
        &self,
        path: &gix::bstr::BStr,
        overwritten: bool,
        ce: Option<Ce>,
    ) -> std::result::Result<(), String> {
        if self.index_only || !self.update || self.reset {
            return Ok(());
        }
        let exists = self
            .repo
            .workdir_path(path)
            .is_some_and(|p| p.symlink_metadata().is_ok());
        if !exists {
            return Ok(());
        }
        if let Some(verdict) = self.absent_submodule(path, ce) {
            return verdict;
        }
        let shown = shown(path);
        Err(if overwritten {
            format!("Untracked working tree file '{shown}' would be overwritten by merge.")
        } else {
            format!("Untracked working tree file '{shown}' would be removed by merge.")
        })
    }

    /// git's `merged_entry()`, minus the sparse-checkout arm.
    fn merged_entry(
        &self,
        ce: Ce,
        old: Option<Ce>,
        path: &gix::bstr::BStr,
    ) -> std::result::Result<Verdict, String> {
        match old {
            None => {
                // `CE_NEW_SKIP_WORKTREE` is set before `verify_absent()`, which then returns at once
                // in a sparse checkout: the sparse loops check it again (unpack-trees.c:2569-2588).
                if !self.sparse {
                    self.verify_absent(path, true, Some(ce))?;
                }
                self.merged_submodule(ce, None, path)?;
                Ok(Verdict::Merge { ce, update: true })
            }
            // "See if we can re-use the old CE directly? That way we get the
            // uptodate stat info. This also removes the UPDATE flag on a match;
            // otherwise we will end up overwriting local changes in the work tree."
            Some(old) if !old.conflicted => {
                if same(Some(old), Some(ce)) {
                    self.merged_submodule(ce, Some(old), path)?;
                    Ok(Verdict::Merge { ce, update: false })
                } else {
                    self.verify_uptodate(path)?;
                    self.merged_submodule(ce, Some(old), path)?;
                    Ok(Verdict::Merge { ce, update: true })
                }
            }
            // "Previously unmerged entry left as an existence marker."
            Some(_) => Ok(Verdict::Merge { ce, update: true }),
        }
    }

    /// git's `deleted_entry()`.
    fn deleted_entry(
        &self,
        old: Option<Ce>,
        path: &gix::bstr::BStr,
    ) -> std::result::Result<Verdict, String> {
        let Some(old) = old else {
            self.verify_absent(path, false, None)?;
            return Ok(Verdict::Nothing);
        };
        // `verify_absent_if_directory(ce, ...)` (unpack-trees.c:2687-2689), whose reach
        // past an entry the index holds is its submodule arm.
        if !(self.index_only || !self.update || self.reset) {
            let exists = self.repo.workdir_path(path).is_some_and(|p| p.symlink_metadata().is_ok());
            if let Some(verdict) = self.absent_submodule(path, Some(old)).filter(|_| exists) {
                verdict?;
            }
        }
        if !old.conflicted {
            self.verify_uptodate(path)?;
        }
        Ok(Verdict::Delete)
    }

    /// `verify_absent_1()`'s submodule arms (unpack-trees.c:2510-2531), for a path
    /// that is there: a gitlink naming a submodule is not an untracked file in the
    /// way but a submodule to dry-run out of existence,
    /// `check_submodule_move_head(ce, oid_to_hex(&ce->oid), NULL, o)`.
    fn absent_submodule(&self, path: &gix::bstr::BStr, ce: Option<Ce>) -> Option<std::result::Result<(), String>> {
        let ce = ce.filter(|ce| ce.mode == Mode::COMMIT)?;
        self.subs.filter(|s| s.is_submodule(path))?;
        Some(self.check_move_head(path, Some(ce.id.to_string()), None))
    }

    /// `verify_uptodate_1()`'s submodule arm (unpack-trees.c:2244-2253): an entry
    /// naming a submodule whose directory is there is up to date exactly when the
    /// dry-run move from `HEAD` to the entry's commit succeeds, whatever its stat
    /// data says. A refusal reports the move's own `ERROR_WOULD_LOSE_SUBMODULE`, then
    /// the caller's `ERROR_NOT_UPTODATE_FILE`.
    fn submodule_uptodate(
        &self,
        id: ObjectId,
        mode: Mode,
        path: &gix::bstr::BStr,
    ) -> Option<std::result::Result<(), String>> {
        self.subs.filter(|s| mode == Mode::COMMIT && s.is_submodule(path))?;
        // `if (!lstat(ce->name, &st))`
        self.repo.workdir_path(path)?.symlink_metadata().ok()?;
        Some(
            self.check_move_head(path, Some("HEAD".into()), Some(id.to_string()))
                .map_err(|lost| match lost.is_empty() {
                    true => lost,
                    false => {
                        eprintln!("error: {lost}");
                        format!("Entry '{}' not uptodate. Cannot merge.", shown(path))
                    }
                }),
        )
    }

    /// `merged_entry()`'s own submodule check (unpack-trees.c:2592-2598, :2621-2627):
    /// with the directory there, dry-run the move from the entry being replaced
    /// (none for a new one) to `ce`.
    fn merged_submodule(
        &self,
        ce: Ce,
        old: Option<Ce>,
        path: &gix::bstr::BStr,
    ) -> std::result::Result<(), String> {
        let Some(subs) = self.subs.filter(|s| ce.mode == Mode::COMMIT && s.is_submodule(path)) else {
            return Ok(());
        };
        if !subs.exists(path) {
            return Ok(());
        }
        self.check_move_head(path, old.map(|o| o.id.to_string()), Some(ce.id.to_string()))
    }

    /// `check_submodule_move_head()` (unpack-trees.c:315-333) as a merge-function
    /// verdict: a refusal is `ERROR_WOULD_LOSE_SUBMODULE`. A `die()` inside the move
    /// is parked in `died` and answered with an empty message.
    fn check_move_head(
        &self,
        path: &gix::bstr::BStr,
        old: Option<String>,
        new: Option<String>,
    ) -> std::result::Result<(), String> {
        let Some(subs) = self.subs else { return Ok(()) };
        match subs.check_move_head(path, old.as_deref(), new.as_deref(), self.reset) {
            Ok(false) => Ok(()),
            Ok(true) => Err(format!("Submodule '{}' cannot checkout new HEAD.", shown(path))),
            Err(err) => {
                *self.died.borrow_mut() = Some(err);
                Err(String::new())
            }
        }
    }
}

/// git's `reject_merge()` message.
fn reject_merge(path: &gix::bstr::BStr) -> String {
    format!(
        "Entry '{}' would be overwritten by merge. Cannot merge.",
        shown(path)
    )
}

/// git's `twoway_merge()`: the "carry forward" table of `git-read-tree(1)`.
///
/// `src` is `[index, oldtree, newtree]`. `initial_checkout` is
/// `is_index_unborn()`, which lets a two-tree read populate an empty index
/// instead of refusing the staged-deletion case.
fn twoway_merge(
    ctx: &MergeCtx<'_>,
    src: [Option<Ce>; 3],
    path: &gix::bstr::BStr,
    initial_checkout: bool,
) -> std::result::Result<Verdict, String> {
    let [current, oldtree, newtree] = src;

    if let Some(cur) = current {
        if cur.conflicted {
            if same(oldtree, newtree) || ctx.reset {
                return match newtree {
                    None => ctx.deleted_entry(current, path),
                    Some(new) => ctx.merged_entry(new, current, path),
                };
            }
            return Err(reject_merge(path));
        }
        // 4 and 5; 6 and 7; 14 and 15; 18 and 19.
        if (oldtree.is_none() && newtree.is_none())
            || (oldtree.is_none() && newtree.is_some() && same(current, newtree))
            || (oldtree.is_some() && newtree.is_some() && same(oldtree, newtree))
            || (oldtree.is_some()
                && newtree.is_some()
                && !same(oldtree, newtree)
                && same(current, newtree))
        {
            return Ok(Verdict::Keep(vec![(cur, 0)]));
        }
        // 10 or 11.
        if oldtree.is_some() && newtree.is_none() && same(current, oldtree) {
            return ctx.deleted_entry(current, path);
        }
        // 20 or 21.
        if let (Some(_), Some(new)) = (oldtree, newtree) {
            if same(current, oldtree) && !same(current, newtree) {
                return ctx.merged_entry(new, current, path);
            }
        }
        return Err(reject_merge(path));
    }

    if let Some(new) = newtree {
        if oldtree.is_some() && !initial_checkout {
            // "deletion of the path was staged"
            if same(oldtree, newtree) {
                return Ok(Verdict::Nothing);
            }
            return Err(reject_merge(path));
        }
        return ctx.merged_entry(new, current, path);
    }
    ctx.deleted_entry(current, path)
}

/// git's `threeway_merge()`. `stages` is `[index, ancestors…, head, remote]`,
/// indexed exactly as git indexes it, with `head_idx` naming the head slot.
///
/// Returns the verdict plus whether the path took the "no merge" path, which is
/// git's `o->internal.nontrivial_merge` and what `--trivial` refuses.
fn threeway_merge(
    ctx: &MergeCtx<'_>,
    stages: &[Option<Ce>],
    head_idx: usize,
    // `stages[i] == o->df_conflict_entry`: the slot is absent from that tree only
    // because the name collides with the other kind there — a directory where the
    // path is a file, or a file standing where the path's parent directory is. git
    // substitutes a sentinel entry for such a slot and then nulls it out, so the
    // slot reads as absent everywhere except in the two rules that ask whether the
    // absence was a real deletion (#14/#2ALT and #13/#3ALT).
    df_conflict: &[bool],
    path: &gix::bstr::BStr,
) -> std::result::Result<(Verdict, bool), String> {
    let df_conflict_head = df_conflict[head_idx];
    let df_conflict_remote = df_conflict[head_idx + 1];
    let remote = stages[head_idx + 1];
    let index = stages[0];
    let head = stages[head_idx];

    let mut any_anc_missing = false;
    let mut no_anc_exists = true;
    for stage in &stages[1..head_idx] {
        if stage.is_none() {
            any_anc_missing = true;
        } else {
            no_anc_exists = false;
        }
    }

    // "First, if there's a #16 situation, note that to prevent #13 and #14."
    let mut head_match = 0usize;
    let mut remote_match = 0usize;
    if !same(remote, head) {
        for (i, stage) in stages.iter().enumerate().take(head_idx).skip(1) {
            if same(*stage, head) {
                head_match = i;
            }
            if same(*stage, remote) {
                remote_match = i;
            }
        }
    }

    // #14, #14ALT, #2ALT — the index is allowed to match the result, not head.
    if let Some(rem) = remote {
        if !df_conflict_head && head_match != 0 && remote_match == 0 {
            if index.is_some() && !same(index, remote) && !same(index, head) {
                return Err(reject_merge(path));
            }
            return Ok((ctx.merged_entry(rem, index, path)?, false));
        }
    }
    // Otherwise an index entry has to match head.
    if index.is_some() && !same(index, head) {
        return Err(reject_merge(path));
    }

    if let Some(h) = head {
        // #5ALT, #15.
        if same(head, remote) {
            return Ok((ctx.merged_entry(h, index, path)?, false));
        }
        // #13, #3ALT. A head that only *looks* like an unchanged side because the
        // remote could not be walked (a file where this path's directory lives, or
        // the reverse) is not the trivially-resolvable case: git keeps the stage
        // rather than collapsing the path to stage 0.
        if !df_conflict_remote && remote_match != 0 && head_match == 0 {
            return Ok((ctx.merged_entry(h, index, path)?, false));
        }
    }

    // #1.
    if head.is_none() && remote.is_none() && any_anc_missing {
        return Ok((Verdict::Nothing, false));
    }

    // "Under the 'aggressive' rule, we resolve mostly trivial cases that we
    // historically had git-merge-one-file resolve."
    if ctx.aggressive {
        let head_deleted = head.is_none();
        let remote_deleted = remote.is_none();
        let ce = index
            .or(head)
            .or(remote)
            .or_else(|| stages[1..head_idx].iter().copied().flatten().next());

        // Deleted in both; deleted in one and unchanged in the other.
        if (head_deleted && remote_deleted)
            || (head_deleted && remote.is_some() && remote_match != 0)
            || (remote_deleted && head.is_some() && head_match != 0)
        {
            if index.is_some() {
                return Ok((ctx.deleted_entry(index, path)?, false));
            }
            if ce.is_some() && !head_deleted {
                ctx.verify_absent(path, false, ce)?;
            }
            return Ok((Verdict::Nothing, false));
        }
        // Added in both, identically.
        if no_anc_exists && head.is_some() && remote.is_some() && same(head, remote) {
            return Ok((ctx.merged_entry(head.expect("checked"), index, path)?, false));
        }
    }

    // "Handle 'no merge' cases": the path stays conflicted, so make sure the
    // worktree copy is not about to be lost.
    if index.is_some() {
        ctx.verify_uptodate(path)?;
    }

    // #2, #3, #4, #6, #7, #9, #10, #11.
    //
    // The stage each kept entry carries is the one `unpack_single_entry()` gave
    // it when the tree was read, not its slot number: for tree slot `i`
    // (0-based) it is 1 while `i + 1 < head_idx`, 2 at `i + 1 == head_idx` and 3
    // beyond (unpack-trees.c:1211-1226). Only a three-tree merge makes those
    // coincide — there `head_idx` is 2 — so a four-tree `--aggressive` merge
    // (two merge bases, as `git merge -s resolve` over a criss-cross history
    // runs) filed the head under stage 3 and left no stage 2 at all.
    let mut kept: Vec<(Ce, u8)> = Vec::new();
    if head_match == 0 || remote_match == 0 {
        for stage in stages.iter().take(head_idx).skip(1) {
            if let Some(ce) = stage {
                kept.push((*ce, 1));
                break;
            }
        }
    }
    if let Some(h) = head {
        kept.push((h, 2));
    }
    if let Some(r) = remote {
        kept.push((r, 3));
    }
    Ok((Verdict::Keep(kept), true))
}

/// Path → (id, mode, stat) for the stage-0 entries of `index`.
fn stage0_map(index: &gix::index::File) -> HashMap<BString, (ObjectId, Mode, Stat, Flags)> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|e| e.stage_raw() == 0)
        .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode, e.stat, e.flags)))
        .collect()
}

/// What one `lstat()` of the worktree file behind an index entry says about it.
///
/// The three outcomes are what git's callers actually branch on: `verify_uptodate_1`
/// treats `ENOENT` as up to date and only a *stat mismatch* as a reason to refuse,
/// while `oneway_merge`'s `--reset -u` arm restores the file for **either**
/// (`if (lstat(...) || ie_match_stat(...)) update |= CE_UPDATE`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    /// `lstat()` failed — the file is gone from the worktree.
    Absent,
    /// Present, and `ie_match_stat()` reports no change.
    Uptodate,
    /// Present, and `ie_match_stat()` reports a change.
    Changed,
}

/// The `stat`-comparison context `ie_match_stat()` needs, resolved once.
///
/// git decides up-to-dateness from `stat` data, not from content: an entry whose
/// mtime/size/inode moved is "not uptodate" even when the bytes are unchanged.
/// That distinction is load-bearing — `read-tree -m` refuses on it, and
/// `read-tree --reset -u` / `checkout -f` rewrite the file because of it.
/// Where [`StatCtx::refresh_dies_on_attr_source`] found the refresh dying.
pub(super) struct RefreshDeath {
    /// The conflicted paths the walk reached first, in index order, once each —
    /// what `refresh_index()` names on stdout unless the caller passed
    /// `REFRESH_UNMERGED`.
    pub(super) unmerged: Vec<BString>,
    /// The `fatal:` body.
    message: String,
}

impl RefreshDeath {
    /// `die()`: whatever the walk printed is flushed ahead of the fatal, exit 128.
    pub(super) fn die(&self) -> Result<ExitCode> {
        use std::io::Write as _;
        std::io::stdout().flush()?;
        eprintln!("fatal: {}", self.message);
        Ok(ExitCode::from(128))
    }
}

/// The `die()` `index_fd()` meets for a regular file `ce_compare_data()` hands it
/// (read-cache.c:231-245, object-file.c:944-957): its first step,
/// `would_convert_to_git_filter_fd()`, looks the path's attributes up, which dies on an
/// `--attr-source` / `GIT_ATTR_SOURCE` naming no tree-ish (attr.c:1221-1226); a path a
/// required filter driver then streams is hashed without asking for `core.bigFileThreshold`,
/// and every other one asks, so an unparsable value dies.
pub(crate) struct HashRefusal {
    attr_source: Option<String>,
    threshold: Option<String>,
    /// The check-in pipeline `would_convert_to_git_filter_fd()` asks, built at the first
    /// path the threshold refusal has to weigh.
    filter: Option<super::convert_to_git::WorktreeFilter>,
}

impl HashRefusal {
    /// `None` when neither refusal can happen, so a caller skips its walk.
    pub(crate) fn new(repo: &gix::Repository) -> Option<Self> {
        let attr_source = super::pack_objects::bad_default_attr_source(repo).map(str::to_owned);
        let threshold = crate::config::big_file_threshold_refusal(repo);
        (attr_source.is_some() || threshold.is_some()).then_some(HashRefusal {
            attr_source,
            threshold,
            filter: None,
        })
    }

    /// The bad attribute source `compute_default_attr_source()` dies on before the lookup reads
    /// any frame (attr.c:1221-1226).
    pub(crate) fn attr_source(&self) -> Option<&str> {
        self.attr_source.as_deref()
    }

    /// The `fatal:` body `index_fd()` dies with for the file the index records at `path`.
    pub(crate) fn at(&mut self, repo: &gix::Repository, path: &gix::bstr::BStr) -> Option<String> {
        if let Some(message) = &self.attr_source {
            return Some(message.clone());
        }
        let message = self.threshold.as_ref()?;
        if self.filter.is_none() {
            self.filter = super::convert_to_git::WorktreeFilter::new(repo, false, false).ok();
        }
        let streamed = self
            .filter
            .as_mut()
            .is_some_and(|f| f.would_convert_to_git_filter_fd(repo, &gix::path::from_bstr(path)));
        (!streamed).then(|| message.clone())
    }
}

pub(crate) struct StatCtx {
    workdir: Option<PathBuf>,
    /// `core.trustCtime` / `core.checkStat`, as `Stat::matches` consumes them.
    opts: gix::index::entry::stat::Options,
    /// `istate->timestamp`: the index file's own mtime, for the racy-git check.
    timestamp: gix::index::entry::stat::Time,
    /// `trust_executable_bit` (`core.fileMode`).
    trust_executable_bit: bool,
}

impl StatCtx {
    pub(crate) fn new(repo: &gix::Repository, index: &gix::index::State) -> Result<Self> {
        Ok(Self {
            workdir: repo.workdir().map(Path::to_owned),
            opts: repo.stat_options()?,
            timestamp: index.timestamp().into(),
            trust_executable_bit: repo
                .config_snapshot()
                .boolean("core.fileMode")
                .unwrap_or(true),
        })
    }

    /// `lstat()` + `ie_match_stat()` for one entry, named by its index path.
    pub(crate) fn probe(
        &self,
        repo: &gix::Repository,
        entry: &gix::index::Entry,
        path: &gix::bstr::BStr,
    ) -> Probe {
        let Some(workdir) = &self.workdir else {
            return Probe::Absent;
        };
        let full = workdir.join(gix::path::from_bstr(path).as_ref());
        let Ok(meta) = gix::index::fs::Metadata::from_path_no_follow(&full) else {
            return Probe::Absent;
        };
        // "Historic default policy was to allow submodule to be out of sync wrt
        // the superproject index" — `verify_uptodate_1` returns 0 for a gitlink
        // whatever the stat says, and `oneway_merge` only moves one behind
        // `should_update_submodules()`, which this port does not do.
        if entry.mode.contains(Mode::COMMIT) {
            return Probe::Uptodate;
        }
        // `ce_intent_to_add()`: "the index entry by definition never matches
        // what is in the work tree until it actually gets added".
        if entry.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD) {
            return Probe::Changed;
        }
        if self.basic_changed(entry, &meta) {
            return Probe::Changed;
        }
        // Racily clean: the entry's mtime is not older than the index's own, so
        // the stat data cannot prove the file is unchanged. `ie_match_stat` falls
        // back to `ce_modified_check_fs`, which compares the content.
        if self.is_racy(entry) && self.content_differs(repo, entry, &full, &meta) {
            return Probe::Changed;
        }
        Probe::Uptodate
    }

    /// Whether `refresh_cache_ent()` (git 2.55.0 read-cache.c:1339-1437) would reach
    /// `ce_compare_data()` for this stage-0 entry — the one step of an index refresh
    /// that hashes a regular file through `index_fd()`, and so the one that consults
    /// attributes (object-file.c:1368 `would_convert_to_git_filter_fd()`).
    ///
    /// Two ways in: `ie_match_stat()` finding no stat change on a racily-clean entry
    /// (read-cache.c:431-436), or `ie_modified()` finding a change that is neither a
    /// mode/type change nor a size change git can trust (read-cache.c:459-491 — a
    /// recorded size of zero cannot be trusted). Symlinks answer through
    /// `ce_compare_link()` and gitlinks through the nested repository, so neither
    /// counts.
    pub(super) fn refresh_compares_data(&self, entry: &gix::index::Entry, path: &gix::bstr::BStr) -> bool {
        // `ce_skip_worktree()` / `CE_VALID` mark the entry up to date before any
        // `lstat()` (read-cache.c:1365-1372); an intent-to-add entry is
        // MODE|TYPE_CHANGED (read-cache.c:410-411), which `ie_modified()` returns as-is.
        if entry.flags.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID | Flags::INTENT_TO_ADD)
            || !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
        {
            return false;
        }
        let Some(workdir) = &self.workdir else {
            return false;
        };
        let full = workdir.join(gix::path::from_bstr(path).as_ref());
        let Ok(meta) = gix::index::fs::Metadata::from_path_no_follow(&full) else {
            return false;
        };
        if !meta.is_file()
            || (self.trust_executable_bit && meta.is_executable() != (entry.mode == Mode::FILE_EXECUTABLE))
        {
            return false;
        }
        let Ok(now) = Stat::from_fs(&meta) else {
            return false;
        };
        // `match_stat_data()`'s DATA_CHANGED, plus the racily-smudged zero size.
        let data_changed = entry.stat.size != now.size || (entry.stat.size == 0 && !entry.id.is_empty_blob());
        let other_changed = self.stat_data_changed(&entry.stat, &Stat { size: entry.stat.size, ..now });
        if !data_changed && !other_changed {
            return self.is_racy(entry);
        }
        !(data_changed && entry.stat.size != 0)
    }

    /// `refresh_index()`'s walk (git 2.55.0 read-cache.c:1527-1563) up to the entry
    /// whose `ce_compare_data()` makes the refresh's first attribute lookup, when that
    /// lookup dies: `compute_default_attr_source()` (attr.c:1201-1228) refuses an
    /// `--attr-source` / `GIT_ATTR_SOURCE` that names no tree-ish with
    /// `die(_("bad --attr-source or GIT_ATTR_SOURCE"))`. `None` when the source is
    /// fine or no entry reaches the compare, so the refresh runs to completion.
    ///
    /// `ie_match_stat()` (read-cache.c:431-436) on a regular file whose stat data matches but
    /// is racy: the one way a run that does not refresh the index (`diff-files`, `diff-index`)
    /// reaches `ce_compare_data()`, and so the first attribute lookup.
    pub(super) fn match_stat_compares_data(&self, entry: &gix::index::Entry, path: &gix::bstr::BStr) -> bool {
        if entry.flags.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID | Flags::INTENT_TO_ADD)
            || !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
        {
            return false;
        }
        let Some(workdir) = &self.workdir else {
            return false;
        };
        let full = workdir.join(gix::path::from_bstr(path).as_ref());
        let Ok(meta) = gix::index::fs::Metadata::from_path_no_follow(&full) else {
            return false;
        };
        !self.basic_changed(entry, &meta) && self.is_racy(entry)
    }

    /// [`Self::refresh_dies_on_attr_source`] for a caller that has no output of its own to order:
    /// the unmerged paths it reached are named on stdout, then the refusal is the `fatal:`.
    pub(super) fn refresh_or_die(repo: &gix::Repository, index: &gix::index::File) -> Result<()> {
        if let Some(death) = Self::refresh_dies_on_attr_source(repo, index, |_| true)? {
            for path in &death.unmerged {
                println!("{path}: needs merge");
            }
            return Err(crate::fatal::die(death.message));
        }
        Ok(())
    }

    /// `include` is `ce_path_match()` against the refresh's pathspec: an entry it
    /// rejects is skipped, an unmerged one without being named (read-cache.c:1548-1563).
    pub(super) fn refresh_dies_on_attr_source(
        repo: &gix::Repository,
        index: &gix::index::File,
        mut include: impl FnMut(&gix::bstr::BStr) -> bool,
    ) -> Result<Option<RefreshDeath>> {
        // `index_fd()` looks the path's attributes up first, in
        // `would_convert_to_git_filter_fd()`, which dies on a bad attribute source; a path a
        // required filter driver streams is hashed without ever asking for
        // `core.bigFileThreshold`, and every other regular file asks before it converts
        // anything (object-file.c:952-957).
        let Some(mut refusal) = HashRefusal::new(repo) else {
            return Ok(None);
        };
        let ctx = Self::new(repo, index)?;
        let state: &gix::index::State = index;
        let mut unmerged: Vec<BString> = Vec::new();
        for e in state.entries() {
            let path = e.path(state);
            if !include(path) {
                continue;
            }
            // Every stage of a conflicted path is skipped at once and the path named
            // once (read-cache.c:1551-1563).
            if e.stage_raw() != 0 {
                if unmerged.last().map(|p| p.as_bstr()) != Some(path) {
                    unmerged.push(path.to_owned());
                }
                continue;
            }
            if !ctx.refresh_compares_data(e, path) {
                continue;
            }
            if let Some(message) = refusal.at(repo, path) {
                return Ok(Some(RefreshDeath { unmerged, message }));
            }
        }
        Ok(None)
    }

    /// git's `is_racy_stat()`: an entry whose mtime is not older than the index's
    /// own timestamp cannot be proven clean from `stat` data alone. A zero index
    /// timestamp (an index never written to disk) disables the check entirely.
    fn is_racy(&self, entry: &gix::index::Entry) -> bool {
        use std::cmp::Ordering;
        if self.timestamp.secs == 0 {
            return false;
        }
        match self.timestamp.secs.cmp(&entry.stat.mtime.secs) {
            Ordering::Less => true,
            Ordering::Equal if self.opts.use_nsec && self.opts.check_stat => {
                self.timestamp.nsecs <= entry.stat.mtime.nsecs
            }
            Ordering::Equal => true,
            Ordering::Greater => false,
        }
    }

    /// git's `ce_match_stat_basic()`: the type/mode check, then `match_stat_data`,
    /// then the racily-smudged zero-size special case.
    fn basic_changed(&self, entry: &gix::index::Entry, meta: &gix::index::fs::Metadata) -> bool {
        match entry.mode {
            Mode::FILE | Mode::FILE_EXECUTABLE => {
                if !meta.is_file() {
                    return true;
                }
                // "We consider only the owner x bit to be relevant for mode changes."
                if self.trust_executable_bit
                    && meta.is_executable() != (entry.mode == Mode::FILE_EXECUTABLE)
                {
                    return true;
                }
            }
            Mode::SYMLINK => {
                if !meta.is_symlink() {
                    return true;
                }
            }
            _ => return true,
        }
        let Ok(now) = gix::index::entry::Stat::from_fs(meta) else {
            return true;
        };
        if self.stat_data_changed(&entry.stat, &now) {
            return true;
        }
        // "Racily smudged entry?": a zero recorded size for a non-empty blob is
        // how `ce_smudge_racily_clean_entry` marks an entry as needing a real look.
        entry.stat.size == 0 && !entry.id.is_empty_blob()
    }

    /// git's `match_stat_data()` (statinfo.c), field for field.
    ///
    /// Not `gix_index::entry::Stat::matches`, which gates the `ctime` comparison
    /// on `trust_ctime` alone; git gates it on `trust_ctime && check_stat`, so
    /// under `core.checkStat=minimal` gix rejects a file whose ctime moved while
    /// git accepts it. That is the whole point of `minimal` — the setting exists
    /// for filesystems and copies that do not preserve ctime or inode — and
    /// getting it wrong turns every such entry into a spurious
    /// "not uptodate. Cannot merge."
    fn stat_data_changed(
        &self,
        sd: &gix::index::entry::Stat,
        now: &gix::index::entry::Stat,
    ) -> bool {
        let Options {
            trust_ctime,
            check_stat,
            use_nsec,
            use_stdev,
        } = self.opts;
        if sd.mtime.secs != now.mtime.secs {
            return true;
        }
        if trust_ctime && check_stat && sd.ctime.secs != now.ctime.secs {
            return true;
        }
        if use_nsec {
            if check_stat && sd.mtime.nsecs != now.mtime.nsecs {
                return true;
            }
            if trust_ctime && check_stat && sd.ctime.nsecs != now.ctime.nsecs {
                return true;
            }
        }
        if check_stat {
            if sd.uid != now.uid || sd.gid != now.gid {
                return true;
            }
            if sd.ino != now.ino {
                return true;
            }
            if use_stdev && sd.dev != now.dev {
                return true;
            }
        }
        sd.size != now.size
    }

    /// git's `ce_modified_check_fs()`, reached only for a racily-clean entry.
    ///
    /// git re-hashes the worktree file and compares object ids; comparing the
    /// stored blob's bytes is the same decision one step earlier, and matches this
    /// port's `git add`, which likewise hashes worktree bytes without filtering.
    fn content_differs(
        &self,
        repo: &gix::Repository,
        entry: &gix::index::Entry,
        full: &Path,
        meta: &gix::index::fs::Metadata,
    ) -> bool {
        let Ok(blob) = repo.find_object(entry.id) else {
            return true;
        };
        if meta.is_symlink() {
            return match std::fs::read_link(full) {
                Ok(target) => gix::path::into_bstr(target).as_ref() != blob.data.as_slice(),
                Err(_) => true,
            };
        }
        match std::fs::read(full) {
            Ok(bytes) => bytes != blob.data,
            Err(_) => true,
        }
    }
}

/// Tracked paths whose worktree file `ie_match_stat()` reports as changed.
///
/// A path missing from the worktree is deliberately *not* reported: git's
/// `verify_uptodate_1` treats `ENOENT` as up to date. `--reset -u` needs the
/// missing ones too and collects them separately via [`StatCtx::probe`].
fn worktree_dirty(
    repo: &gix::Repository,
    index: &gix::index::File,
    ctx: &StatCtx,
) -> HashSet<BString> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|e| e.stage_raw() == 0)
        .filter(|e| ctx.probe(repo, e, e.path_in(backing)) == Probe::Changed)
        .map(|e| e.path_in(backing).to_owned())
        .collect()
}

/// Tracked paths whose worktree file is gone (`lstat` → `ENOENT`).
///
/// `oneway_merge` restores these under `--reset -u`: the entry is unchanged, so
/// nothing else marks the path for a write, yet the file has to come back.
fn worktree_absent(
    repo: &gix::Repository,
    index: &gix::index::File,
    ctx: &StatCtx,
) -> HashSet<BString> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|e| e.stage_raw() == 0)
        .filter(|e| ctx.probe(repo, e, e.path_in(backing)) == Probe::Absent)
        .map(|e| e.path_in(backing).to_owned())
        .collect()
}

/// `check_updates()` (unpack-trees.c:424-532) for a `-u` read: every `CE_WT_REMOVE`
/// entry is unlinked first, then every `CE_UPDATE` one is checked out.
///
/// Under `--recurse-submodules` a gitlink is not a directory to make or remove but a
/// submodule to move: `unlink_entry()` moves a dropped one to nothing and
/// `checkout_entry()` moves a written one to its new commit, both through
/// `submodule_move_head()`, with `.gitmodules` read again once the new one is out
/// (`load_gitmodules_file()`, unpack-trees.c:344-359, :458, :473).
fn check_updates(
    repo: &gix::Repository,
    old: &gix::index::File,
    new_index: &mut gix::index::File,
    wanted: &BTreeSet<BString>,
    removed: &BTreeSet<BString>,
    mut subs: Option<&mut super::submodule_move::Recursion>,
    verbose_update: bool,
) -> Result<()> {
    // `get_progress()` over every entry written or removed, then one tick per
    // removal and per write.
    let updating = crate::worktree::UpdatingFiles::start(wanted.len() + removed.len(), verbose_update)
        .map_err(|e| crate::fatal::die(e.to_string()))?;
    // The gitlinks to check out, with what `checkout_entry_ca()` will find at each:
    // recorded before anything is removed or written.
    let gitlinks = match &subs {
        None => Vec::new(),
        Some(subs) => subs.gitlinks(new_index, wanted.iter().map(|p| p.as_bstr())),
    };
    for path in removed {
        updating.tick();
        let Some(full) = repo.workdir_path(path.as_bstr()) else { continue };
        let gitlink = old.entry_by_path(path.as_bstr()).is_some_and(|e| e.mode == Mode::COMMIT);
        match (gitlink, subs.as_deref()) {
            // `unlink_entry()` (entry.c:594-607): the submodule is moved to nothing, then
            // `remove_or_warn()` sends the gitlink to `rmdir_or_warn()`.
            (true, Some(subs)) => {
                subs.unlink_entry(path.as_bstr())?;
                if let Err(err) = std::fs::remove_dir(&full) {
                    if full.exists() {
                        eprintln!("warning: unable to rmdir '{path}': {}", crate::external::strerror(&err));
                        continue;
                    }
                }
            }
            _ if repo.workdir().is_some_and(|workdir| crate::worktree::has_no_real_parent(workdir, path.as_bstr())) => continue,
            _ => {
                let _ = std::fs::remove_file(&full);
            }
        }
        // `unlink_entry()` schedules the directory it just emptied, and
        // `remove_scheduled_dirs()` takes it — so dropping the last file
        // under `src/` drops `src/` too.
        if let Some(workdir) = repo.workdir() {
            crate::worktree::prune_empty_dirs(workdir, &full);
        }
    }
    let files: BTreeSet<BString> = wanted
        .iter()
        .filter(|p| !gitlinks.iter().any(|g| &g.path == *p))
        .cloned()
        .collect();
    checkout_subset(repo, new_index, &files, &updating)?;
    if let Some(subs) = subs.as_deref_mut() {
        for _ in &gitlinks {
            updating.tick();
        }
        subs.checkout_gitlinks(&gitlinks, wanted.iter().any(|p| p == ".gitmodules"))?;
    }
    updating.stop();
    Ok(())
}

/// `oneway_merge()`'s gitlink arms under `--recurse-submodules`, for one path of a
/// single-tree `-m` or `--reset` read (unpack-trees.c:3021-3051) — the parts
/// `verify_uptodate()`, `verify_absent()` and `merged_entry()` decide by dry-running
/// the submodule's move instead of by stat data.
///
/// `Ok(true)` asks for a kept gitlink to be written (`CE_UPDATE`); `Err` carries the
/// message of a rejection that fails the read.
fn oneway_submodule(
    subs: &super::submodule_move::Recursion,
    o: &Opts,
    path: &gix::bstr::BStr,
    old: Option<(ObjectId, Mode, Flags)>,
    new: Option<(ObjectId, Mode)>,
) -> Result<std::result::Result<bool, String>> {
    let is_sub = |mode: Mode| mode == Mode::COMMIT && subs.is_submodule(path);
    let present = subs
        .workdir_path(path)
        .is_some_and(|p| p.symlink_metadata().is_ok());
    let lost = || format!("Submodule '{}' cannot checkout new HEAD.", shown(path));
    // `verify_uptodate_1()` (unpack-trees.c:2233-2253): `None` when it answers
    // before reaching the submodule, `Some(true)` for a refused dry run.
    let uptodate_refused = |id: ObjectId, mode: Mode, flags: Flags| -> Result<Option<bool>> {
        let cheats = flags.intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE);
        if o.index_only || (o.reset && !cheats) || !is_sub(mode) || !present {
            return Ok(None);
        }
        Ok(Some(subs.check_move_head(path, Some("HEAD"), Some(&id.to_string()), o.reset)?))
    };
    // `verify_absent_1()`'s submodule arms (unpack-trees.c:2490-2531).
    let absent_refused = |id: ObjectId, mode: Mode| -> Result<bool> {
        if o.index_only || !o.update || o.reset || !is_sub(mode) || !present {
            return Ok(false);
        }
        subs.check_move_head(path, Some(&id.to_string()), None, o.reset)
    };
    Ok(match (old, new) {
        (None, None) => Ok(false),
        // `deleted_entry(old, old, o)`: `verify_absent_if_directory()`, then `verify_uptodate()`.
        (Some((id, mode, flags)), None) => {
            if absent_refused(id, mode)? {
                return Ok(Err(lost()));
            }
            if uptodate_refused(id, mode, flags)? == Some(true) {
                eprintln!("error: {}", lost());
                return Ok(Err(format!("Entry '{}' not uptodate. Cannot merge.", shown(path))));
            }
            Ok(false)
        }
        // `same(old, a)`: `if (o->update && S_ISGITLINK(old->ce_mode) &&
        // should_update_submodules() && !verify_uptodate(old, o)) update |= CE_UPDATE;`
        // A refusal here is reported but fails nothing.
        (Some((id, mode, flags)), Some((new_id, new_mode))) if id == new_id && mode == new_mode => {
            if !o.update || mode != Mode::COMMIT {
                return Ok(Ok(false));
            }
            if uptodate_refused(id, mode, flags)? == Some(true) {
                eprintln!("error: {}", lost());
                eprintln!("error: Entry '{}' not uptodate. Cannot merge.", shown(path));
                return Ok(Ok(false));
            }
            Ok(true)
        }
        // `merged_entry(a, old, o)`: `verify_uptodate(old)`, then the move itself.
        (Some((id, mode, flags)), Some((new_id, new_mode))) => {
            if uptodate_refused(id, mode, flags)? == Some(true) {
                eprintln!("error: {}", lost());
                return Ok(Err(format!("Entry '{}' not uptodate. Cannot merge.", shown(path))));
            }
            if is_sub(new_mode) && subs.exists(path) && subs.check_move_head(path, Some(&id.to_string()), Some(&new_id.to_string()), o.reset)? {
                return Ok(Err(lost()));
            }
            Ok(false)
        }
        // `merged_entry(a, NULL, o)`: `verify_absent()`, then the move into existence.
        (None, Some((new_id, new_mode))) => {
            if absent_refused(new_id, new_mode)? {
                return Ok(Err(lost()));
            }
            if is_sub(new_mode) && subs.exists(path) && subs.check_move_head(path, None, Some(&new_id.to_string()), o.reset)? {
                return Ok(Err(lost()));
            }
            Ok(false)
        }
    })
}

/// Check out exactly the entries of `index` named by `wanted`, then carry the stat
/// information gained back onto `index` so the written index is clean for them.
fn checkout_subset(
    repo: &gix::Repository,
    index: &mut gix::index::File,
    wanted: &BTreeSet<BString>,
    updating: &crate::worktree::UpdatingFiles,
) -> Result<()> {
    if wanted.is_empty() {
        return Ok(());
    }
    let workdir = repo
        .workdir()
        .ok_or_else(|| crate::fatal::need_work_tree())?
        .to_owned();

    // Checking out a subset index writes only those paths, leaving the worktree
    // copies of carried-forward entries (which may be modified) untouched.
    let mut subset = gix::index::File::clone(index);
    subset.remove_entries(|_, path, _| !wanted.contains(&path.to_owned()));
    subset.remove_tree();
    // `check_updates()` writes every `CE_UPDATE` entry, `CE_SKIP_WORKTREE` or not
    // (unpack-trees.c:483-498); in a sparse checkout `apply_sparse_checkout()` has already
    // taken `CE_UPDATE` off the ones it keeps out, which `wanted` leaves out. What remains
    // here with the bit is an entry outside any sparse checkout, whose file is written.
    for e in subset.entries_mut() {
        e.flags.remove(Flags::SKIP_WORKTREE);
    }

    let mut opts =
        repo.checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)?;
    opts.destination_is_initially_empty = false;
    opts.overwrite_existing = true;
    opts.on_entry = updating.hook();
    let odb = repo.objects.clone().into_arc()?;
    let should_interrupt = AtomicBool::new(false);
    let discard_files = gix::progress::Discard;
    let discard_bytes = gix::progress::Discard;
    crate::worktree::checkout_subset(
        &mut subset,
        workdir.as_path(),
        odb,
        &discard_files,
        &discard_bytes,
        &should_interrupt,
        opts,
    )?;

    crate::worktree::carry_written_stat(&subset, index);
    Ok(())
}
