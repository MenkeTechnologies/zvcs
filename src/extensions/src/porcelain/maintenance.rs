//! `git maintenance` â run tasks to optimize repository data.
//!
//! Every subcommand is ported. Two are pure config
//! manipulation and need nothing beyond `gix-config`:
//!
//!   * `register [--config-file <path>]` - appends the repository's realpath to
//!     `maintenance.repo` in the global config (or `--config-file`), sets
//!     `maintenance.auto = false` in the repository's own config, and sets
//!     `maintenance.strategy = incremental` there when no value is already
//!     visible in the merged config. Idempotent, silent, exit 0. The
//!     "already listed" test reads the *merged* configuration and ignores
//!     `--config-file`, which names only where a new value would be written
//!     (builtin/gc.c:2127), so a repository listed in its own local config is not
//!     registered again. A config that cannot be locked reports `config.c`'s
//!     `error:` line plus git's `fatal: unable to add 'maintenance.repo' value of
//!     '<path>'` and exits 128 rather than claiming a write it did not perform.
//!   * `unregister [--config-file <path>] [-f|--force]` - removes that entry
//!     again, dropping the `[maintenance]` section once it holds nothing else.
//!     Here the membership test *does* honour `--config-file` and asks that file
//!     alone (builtin/gc.c:2190-2196), so without the flag the list git searches
//!     and the file it then writes need not be the same: a repository listed only
//!     in the local config is found, the removal from the global file reports
//!     `CONFIG_NOTHING_SET`, and git dies `fatal: unable to unset
//!     'maintenance.repo' value of '<path>'` at 128 - which `--force` does *not*
//!     swallow (`rc && (!force || rc == CONFIG_NOTHING_SET)`), unlike a config
//!     that could not be locked. A repository listed nowhere is
//!     `fatal: repository '<path>' is not registered`, exit 128, silent under
//!     `--force`.
//!
//!     Both subcommands read the registry through git's
//!     `repo_config_get_string_multi()`, whose `check_multi_string()`
//!     (config.c:1873-1890) fails the whole lookup with
//!     `error: missing value for 'maintenance.repo'` as soon as one entry was
//!     written with no `=`. That is an `error:`, not a `die()`: `register` goes on
//!     to add a duplicate and `unregister` goes on to refuse.
//!
//!     Every config write goes through the same
//!     `repo_config_set_multivar_in_file_gently()` port `git config` writes
//!     through ([`crate::config_store::set_multivar_in_file`]), so the rewritten
//!     file keeps git's own shape - a key line removed whole, a section its last
//!     key just left behind removed with it, and an appended key spelled
//!     `\t<name> = <value>`.
//!
//! The third needs no substrate at all, once git's actual rule is pinned down:
//!
//!   * `is-needed` (without `--auto`) answers "maintenance is needed", exit 0,
//!     silently and without touching the repository. git only consults a task's
//!     `auto_condition` under `--auto`; absent the flag every selected task
//!     counts as needed, so the answer is independent of the task set, of the
//!     `maintenance.<task>.enabled` config and of repository state. The one
//!     config read that survives is `maintenance.strategy`, which git validates
//!     before deriving a task set â an unusable value is fatal here too, unless
//!     `--task` named the set and made the read unnecessary. With `--auto` the
//!     answer is the first task whose condition trips â see [`auto_condition`].
//!
//! `--auto` gates each task on the same per-task condition git's `tasks[]` table
//! attaches to it, and each condition on its own `maintenance.<task>.auto` key:
//! `loose-objects` counts loose objects, `commit-graph` walks the refs for
//! commits the graph does not carry, `incremental-repack` counts packs outside
//! the multi-pack-index, `geometric-repack` computes the pack geometry split,
//! `pack-refs` weighs loose refs against the packed-refs file, `worktree-prune`
//! counts prunable worktrees, `rerere-gc` estimates stale `rr-cache` records,
//! `reflog-expire` counts expiring `HEAD` reflog entries, and `gc` reuses
//! `need_to_gc()` plus the `pre-auto-gc` hook. `prefetch` is the one task git
//! leaves without a condition, so `--auto` never selects it.
//!
//! [`run_auto_maintenance`] is the other half â the automatic run the commands
//! that add objects trigger, gated on `maintenance.auto`/`gc.auto` and detached
//! or not per `maintenance.autoDetach`/`gc.autoDetach`.
//!
//! `run` is a task driver, and this port runs the tasks that have a home in the
//! tree â see [`run_tasks`] for the task set, the ordering, and the two tasks
//! that are deliberately no-ops.
//! Like git it holds `<objdir>/maintenance.lock` for the run, runs every task's
//! foreground half, daemonizes under `--detach`, and runs the background halves
//! in the daemon.
//!
//! `run`'s quiet flag starts at `!isatty(2)`, not at `false`: `maintenance_run()`
//! opens with `opts.quiet = !isatty(2);` and `--quiet`/`--no-quiet` only move it
//! from there. That is what keeps a piped `git maintenance run
//! --task=loose-objects` silent, since the `pack-objects` it would otherwise
//! spawn as `--no-quiet` reports its progress meter into the pipe.
//!
//! Every subcommand validates its arguments exactly as git's parse-options does
//! (`-h` usage on stdout, unknown option/switch, missing option value, stray
//! positional, invalid `--task`/`--schedule`/`--scheduler` value).
//!
//!   * `start` and `stop` are OS scheduler integration, ported in
//!     [`super::maintenance_schedule`]: launchd plists, crontab stanzas, systemd
//!     units or schtasks entries, installed or removed by running
//!     `launchctl`/`crontab`/`systemctl`/`schtasks` (or the mocks
//!     `GIT_TEST_MAINT_SCHEDULER` names, as git's own tests do).
//!
//! The `--task` name set and the `--schedule` frequency set below are validated
//! so those error paths stay byte-identical (checked against git 2.55.0).

use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gix::bstr::{BString, ByteSlice};

use crate::config_store::ValuePattern;

/// git's top-level usage block, byte-for-byte (49 bytes, git 2.55.0).
const TOP_USAGE: &str = "usage: git maintenance <subcommand> [<options>]\n\
                     \n";

/// `git maintenance run -h` (434 bytes).
const RUN_USAGE: &str = "usage: git maintenance run [--auto] [--[no-]quiet] [--task=<task>] [--schedule]\n\
                     \n\
                     \x20   --[no-]auto           run tasks based on the state of the repository\n\
                     \x20   --[no-]detach         perform maintenance in the background\n\
                     \x20   --[no-]schedule <frequency>\n\
                     \x20                         run tasks based on frequency\n\
                     \x20   --[no-]quiet          do not report progress or other information over stderr\n\
                     \x20   --task <task>         run a specific task\n\
                     \n";

/// `git maintenance register -h` (135 bytes).
const REGISTER_USAGE: &str = "usage: git maintenance register [--config-file <path>]\n\
                     \n\
                     \x20   --[no-]config-file <file>\n\
                     \x20                         use given config file\n\
                     \n";

/// `git maintenance unregister -h` (226 bytes).
const UNREGISTER_USAGE: &str = "usage: git maintenance unregister [--config-file <path>] [--force]\n\
                     \n\
                     \x20   --[no-]config-file <file>\n\
                     \x20                         use given config file\n\
                     \x20   -f, --[no-]force      return success even if repository was not registered\n\
                     \n";

/// `git maintenance start -h` (152 bytes).
const START_USAGE: &str = "usage: git maintenance start [--scheduler=<scheduler>]\n\
                     \n\
                     \x20   --scheduler <scheduler>\n\
                     \x20                         scheduler to trigger git maintenance run\n\
                     \n";

/// `git maintenance stop -h` (29 bytes).
const STOP_USAGE: &str = "usage: git maintenance stop\n\
                     \n";

/// `git maintenance is-needed -h` (185 bytes).
const IS_NEEDED_USAGE: &str = "usage: git maintenance is-needed [--task=<task>] [--schedule]\n\
                     \n\
                     \x20   --[no-]auto           run tasks based on the state of the repository\n\
                     \x20   --task <task>         check a specific task\n\
                     \n";

/// Every `--task=<task>` name git accepts, in the order git runs them when the
/// selection is explicit.
///
/// The order was read off git 2.55.0 rather than guessed: passing all ten names
/// to `maintenance run` under `GIT_TRACE2_PERF=1` and reading the
/// `region_enter â¦ maintenance â¦ label:<task>` lines yields exactly this
/// sequence, whatever order the `--task` arguments appeared in.
///
/// `geometric-repack` is the tenth. It does not appear in git's documentation
/// and was missing here, so `--task=geometric-repack` was rejected as invalid
/// while git 2.55.0 accepts it (`maintenance is-needed --task=<name>` exits 0
/// for all ten names and 129 with `'<name>' is not a valid task` for anything
/// else).
const TASKS: [&str; 10] = [
    "pack-refs",
    "reflog-expire",
    "worktree-prune",
    "gc",
    "prefetch",
    "loose-objects",
    "commit-graph",
    "rerere-gc",
    "incremental-repack",
    "geometric-repack",
];

/// The order a *config-driven* selection runs tasks in â a bare
/// `maintenance run` and a `maintenance run --schedule=<frequency>` alike, both
/// of which pick their set from `maintenance.strategy`,
/// `maintenance.<task>.enabled` and `maintenance.<task>.schedule` rather than
/// from `--task`.
///
/// This is a second, genuinely different order from [`TASKS`], not a rearranged
/// copy: read off git 2.55.0 with all ten tasks switched on
/// (`GIT_TRACE2_PERF=1`, keeping the `region_enter` lines whose category is
/// `maintenance`), a run selected by config enters them as below, while the same
/// ten passed as `--task` arguments enter in the `TASKS` sequence â `gc` moves
/// from fourth to seventh and `geometric-repack` from tenth to sixth.
const CONFIG_ORDER: [&str; 10] = [
    "pack-refs",
    "reflog-expire",
    "prefetch",
    "loose-objects",
    "incremental-repack",
    "geometric-repack",
    "gc",
    "commit-graph",
    "worktree-prune",
    "rerere-gc",
];

/// The tasks the `geometric` strategy enables, which is what a bare
/// `maintenance run` gets when `maintenance.strategy` is unset â git documents
/// `geometric` as "the default strategy for manual maintenance", and a run with
/// no config at all does select exactly these six.
const GEOMETRIC_TASKS: [&str; 6] = [
    "pack-refs",
    "reflog-expire",
    "geometric-repack",
    "commit-graph",
    "worktree-prune",
    "rerere-gc",
];

/// How often a task is scheduled, ordered so that `Hourly < Daily < Weekly`.
///
/// A `--schedule=<frequency>` run selects every task whose own frequency is at
/// most the requested one, so an hourly task also runs in the daily and weekly
/// passes â checked against git 2.55.0 with a single task pinned at each
/// frequency and each of the three passes requested.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Schedule {
    Hourly,
    Daily,
    Weekly,
}

impl Schedule {
    /// git's `parse_schedule`. Anything unrecognized is "never", and that is
    /// final: a `maintenance.<task>.schedule` git cannot parse keeps the task out
    /// of every scheduled run rather than falling back to the strategy's own
    /// frequency for it (git 2.55.0 with `maintenance.strategy=geometric` and
    /// `maintenance.commit-graph.schedule=bogus` runs the other five geometric
    /// tasks weekly and never `commit-graph`).
    ///
    /// The comparison is case-insensitive, which git 2.55.0 accepts on both
    /// sides: `--schedule=HOURLY` runs the same set as `--schedule=hourly`, and
    /// `maintenance.pack-refs.schedule = Hourly` schedules the task just as the
    /// lowercase spelling does.
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "hourly" => Some(Schedule::Hourly),
            "daily" => Some(Schedule::Daily),
            "weekly" => Some(Schedule::Weekly),
            _ => None,
        }
    }
}

/// A `maintenance.strategy` value git accepts.
///
/// git 2.55.0 takes exactly these three, case-insensitively, and dies on
/// anything else â including the `none` its own documentation lists, which the
/// code never implemented. So `maintenance.strategy = none` is a fatal, not an
/// empty task set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Strategy {
    Gc,
    Geometric,
    Incremental,
}

/// The configured `maintenance.strategy`, `Ok(None)` when the key is unset, or
/// the rejected spelling for git's `fatal: unknown maintenance strategy: 'â¦'`.
///
/// git only reads the key when the selection is config-driven: a `--task` run
/// never looks at it, and so never rejects a bad value.
fn configured_strategy(repo: &gix::Repository) -> std::result::Result<Option<Strategy>, String> {
    // `repo_config_get_string_tmp()` (builtin/gc.c:1978), which dies through
    // `git_die_config()` on a valueless key.
    let Some(value) = crate::config::config_get_string(Some(repo), "maintenance.strategy") else {
        return Ok(None);
    };
    match value.to_ascii_lowercase().as_str() {
        "gc" => Ok(Some(Strategy::Gc)),
        "geometric" => Ok(Some(Strategy::Geometric)),
        "incremental" => Ok(Some(Strategy::Incremental)),
        _ => Err(value),
    }
}

/// The tasks `maintenance.strategy` enables for a *manual* run â one with
/// neither `--task` nor `--schedule`.
///
/// An unset key means `geometric`, git's documented default for manual
/// maintenance. `gc` and `incremental` both reduce a manual run to the single
/// `gc` task, the latter because git runs the incremental tasks only on a
/// schedule ("Manual repository maintenance uses the gc task").
fn strategy_manual_tasks(strategy: Option<Strategy>) -> &'static [&'static str] {
    match strategy.unwrap_or(Strategy::Geometric) {
        Strategy::Geometric => &GEOMETRIC_TASKS,
        Strategy::Gc | Strategy::Incremental => &["gc"],
    }
}

/// The frequency `maintenance.strategy` attaches to `task`, or `None` when that
/// strategy does not schedule it.
///
/// An unset key schedules nothing at all â which is why
/// `maintenance.<task>.schedule` alone never makes a task run: membership in
/// this table is also what supplies the task's default `enabled` state for a
/// scheduled run, so a task the strategy does not schedule additionally needs an
/// explicit `maintenance.<task>.enabled = true`.
///
/// The three tables were read off git 2.55.0 by requesting each of the three
/// frequencies under each strategy.
fn strategy_schedule(strategy: Option<Strategy>, task: &str) -> Option<Schedule> {
    let table: &[(&str, Schedule)] = match strategy? {
        Strategy::Gc => &[("gc", Schedule::Daily)],
        Strategy::Geometric => &[
            ("commit-graph", Schedule::Hourly),
            ("pack-refs", Schedule::Daily),
            ("geometric-repack", Schedule::Daily),
            ("reflog-expire", Schedule::Weekly),
            ("worktree-prune", Schedule::Weekly),
            ("rerere-gc", Schedule::Weekly),
        ],
        Strategy::Incremental => &[
            ("prefetch", Schedule::Hourly),
            ("commit-graph", Schedule::Hourly),
            ("loose-objects", Schedule::Daily),
            ("incremental-repack", Schedule::Daily),
            ("pack-refs", Schedule::Weekly),
        ],
    };
    table
        .iter()
        .find(|(name, _)| *name == task)
        .map(|(_, schedule)| *schedule)
}

/// git's `fatal: unknown maintenance strategy: '<value>'`, exit 128.
fn unknown_strategy(value: &str) -> ExitCode {
    eprintln!("fatal: unknown maintenance strategy: '{value}'");
    ExitCode::from(128)
}

/// The multi-valued key holding the registry of maintained repositories.
const REPO_KEY: &str = "maintenance.repo";

/// `run_auto_maintenance()` â the automatic `maintenance run --auto` the
/// commands that add objects trigger on their way out (`am`, `commit`, `fetch`,
/// `merge`, `rebase`, `receive-pack`).
///
/// A faithful port of `run-command.c`'s `prepare_auto_maintenance()`:
///
///   * `maintenance.auto` switches it off. When that key is unset the decision
///     falls back to `gc.auto`, which disables it at zero or below â the
///     compatibility path from when this used to be `git gc --auto`.
///   * `maintenance.autoDetach` decides whether the caller waits for the run.
///     When it is unset `gc.autoDetach` answers instead, and when neither is set
///     the run detaches. `GIT_TEST_MAINT_AUTO_DETACH=0` turns that default off,
///     which is what makes the behaviour testable at all.
///
/// git builds `maintenance run --auto --[no-]quiet --[no-]detach` and waits for
/// it with `run_command()`, standard streams inherited (run-command.c:1987-1993):
/// the child reads its configuration and runs its foreground tasks where the
/// caller can see them — a deprecated-key warning, a `pack-refs` failure — and
/// only then, under `--detach`, daemonizes and returns control. The caller's own
/// exit code is unaffected either way.
pub fn run_auto_maintenance(repo: &gix::Repository, quiet: bool) -> Result<()> {
    let config = repo.config_snapshot();
    let enabled = match config.boolean("maintenance.auto") {
        Some(value) => value,
        None => config.integer("gc.auto").is_none_or(|threshold| threshold > 0),
    };
    if !enabled {
        return Ok(());
    }

    let detach = config
        .boolean("maintenance.autoDetach")
        .or_else(|| config.boolean("gc.autoDetach"))
        .unwrap_or_else(|| {
            !matches!(
                std::env::var("GIT_TEST_MAINT_AUTO_DETACH").as_deref(),
                Ok("0" | "false")
            )
        });

    let Ok(exe) = crate::hosted::git_exe() else {
        return Ok(());
    };
    let mut child = git_child(repo, exe);
    child
        .args(["maintenance", "run", "--auto"])
        .arg(if quiet { "--quiet" } else { "--no-quiet" })
        .arg(if detach { "--detach" } else { "--no-detach" });
    crate::cstdio::before_spawn();
    let _ = child.status();
    Ok(())
}

/// `git maintenance` â dispatch to a subcommand.
///
/// Every subcommand is ported; `start` and `stop` live in
/// [`super::maintenance_schedule`]. See the module documentation.
pub fn maintenance(args: &[String]) -> Result<ExitCode> {
    // Dispatch includes the verb at index 0. `maintenance` is never a valid
    // subcommand of itself, so dropping a leading copy is unambiguous.
    let args = match args.first().map(String::as_str) {
        Some("maintenance") => &args[1..],
        _ => args,
    };

    let Some(first) = args.first().map(String::as_str) else {
        return Ok(usage_error(TOP_USAGE, Some("need a subcommand")));
    };
    let rest = &args[1..];

    match first {
        // `--help-all` joins `-h`: parse_options_step() tests that name with a
        // `strcmp()` of its own ahead of parse_long_opt(), so it never
        // abbreviates and never takes an `=<value>`, and it renders
        // `USAGE_FULL` — the same block, this table having no
        // `PARSE_OPT_HIDDEN` entry.
        "-h" | "--help-all" => {
            Ok(super::show_usage(TOP_USAGE))
        }
        // git consumes `--` as end-of-options and then finds no subcommand,
        // whatever follows it.
        "--" => Ok(usage_error(TOP_USAGE, Some("need a subcommand"))),
        "run" => run_sub(rest),
        "start" => start_sub(rest),
        "stop" => stop_sub(rest),
        "register" => register_sub(rest),
        "unregister" => unregister_sub(rest),
        "is-needed" => is_needed_sub(rest),
        _ => match option_name(first) {
            Some(msg) => Ok(usage_error(TOP_USAGE, Some(&msg))),
            None => Ok(usage_error(
                TOP_USAGE,
                Some(&format!("unknown subcommand: `{first}'")),
            )),
        },
    }
}

/// git's parse-options failure shape: an optional `error: <msg>` line followed
/// by the usage block, both on stderr, exit 129. A stray positional produces the
/// usage block alone.
fn usage_error(usage: &str, msg: Option<&str>) -> ExitCode {
    match msg {
        Some(m) => eprint!("error: {m}\n{usage}"),
        None => eprint!("{usage}"),
    }
    ExitCode::from(129)
}

/// git's `error: <msg>` line with no usage block after it, exit 129 â the shape
/// used for a missing option value and for a rejected `--scheduler` argument.
fn bare_error(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::from(129)
}

/// The parse-options wording for an argument that looks like an option but is
/// not recognized: `unknown option \`<rest>'` for `--<rest>` (git quotes the
/// whole remainder, `--x=1` included) and `unknown switch \`<c>'` for the first
/// character of a short cluster. `None` when `arg` is a positional â a lone `-`
/// counts as a positional, as it does for git.
fn option_name(arg: &str) -> Option<String> {
    if let Some(long) = arg.strip_prefix("--") {
        return Some(format!("unknown option `{long}'"));
    }
    let short = arg.strip_prefix('-')?;
    let c = short.chars().next()?;
    Some(format!("unknown switch `{c}'"))
}

/// `git maintenance run` â validate arguments, then run the selected tasks.
fn run_sub(args: &[String]) -> Result<ExitCode> {
    let mut auto = false;
    let mut detach: Option<bool> = None;
    // `maintenance_run()` opens with `opts.quiet = !isatty(2);`, so a run whose
    // stderr is not a terminal is quiet before a single option is read. That is
    // what keeps `git maintenance run --task=loose-objects | cat` silent while
    // the `git pack-objects --no-quiet` it would otherwise spawn reports six
    // lines of progress into the pipe (checked against git 2.55.0).
    let mut quiet = !std::io::IsTerminal::is_terminal(&std::io::stderr());
    let mut scheduled: Option<Schedule> = None;
    let mut selected: Vec<String> = Vec::new();
    // The `--task` arguments as typed, which is what git tests for a repeat.
    let mut typed_tasks: Vec<String> = Vec::new();
    // `PARSE_OPT_STOP_AT_NON_OPTION` (builtin/gc.c:1668-1671): the first
    // positional, or whatever follows `--`, ends parsing and is left in `argc`,
    // which is refused only after `gc_config()` and `initialize_task_config()`
    // have run (builtin/gc.c:1678-1683) — so a bad `maintenance.strategy` dies
    // ahead of the usage block.
    let mut leftover = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            // `--help-all` joins `-h`: parse_options_step() tests that name with
            // a `strcmp()` of its own ahead of parse_long_opt(), so it never
            // abbreviates and never takes an `=<value>`, and it renders
            // `USAGE_FULL` — the same block, this table having no
            // `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(RUN_USAGE));
            }
            "--" => {
                leftover = i + 1 < args.len();
                break;
            }
            "--auto" => auto = true,
            "--no-auto" => auto = false,
            // `--quiet` reaches the tasks that spawn a child: git forwards it as
            // `--quiet`/`--no-quiet` to `pack-objects` and `prune-packed`, and as
            // `--no-progress`/`--progress` to `multi-pack-index`.
            "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            // `OPT_BOOL(0, "detach", &opts.detach, …)` over `.detach = -1`.
            "--detach" => detach = Some(true),
            "--no-detach" => detach = Some(false),
            // git's `--schedule` callback rejects the negated form outright, at
            // the position it appears â before any later option is parsed.
            "--no-schedule" => {
                eprintln!("fatal: --no-schedule is not allowed");
                return Ok(ExitCode::from(128));
            }
            "--task" | "--schedule" => {
                let name = &a[2..];
                let Some(value) = args.get(i + 1) else {
                    return Ok(bare_error(&format!("option `{name}' requires a value")));
                };
                if let Some(code) =
                    check_value(name, value, &mut scheduled, &mut selected, &mut typed_tasks)?
                {
                    return Ok(code);
                }
                i += 1;
            }
            _ if a.starts_with("--task=") => {
                if let Some(code) = check_value(
                    "task",
                    &a["--task=".len()..],
                    &mut scheduled,
                    &mut selected,
                    &mut typed_tasks,
                )? {
                    return Ok(code);
                }
            }
            _ if a.starts_with("--schedule=") => {
                if let Some(code) = check_value(
                    "schedule",
                    &a["--schedule=".len()..],
                    &mut scheduled,
                    &mut selected,
                    &mut typed_tasks,
                )? {
                    return Ok(code);
                }
            }
            _ => match option_name(a) {
                Some(msg) => return Ok(usage_error(RUN_USAGE, Some(&msg))),
                None => {
                    leftover = true;
                    break;
                }
            },
        }
        i += 1;
    }

    // git rejects these combinations after parsing, and dies rather than raising
    // a usage error. `--auto` is checked first: with all three given, git 2.55.0
    // names `--auto` and `--schedule=`, not `--task=`.
    if auto && scheduled.is_some() {
        eprintln!("fatal: options '--auto' and '--schedule=' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    if !selected.is_empty() && scheduled.is_some() {
        eprintln!("fatal: options '--task=' and '--schedule=' cannot be used together");
        return Ok(ExitCode::from(128));
    }

    let Ok(repo) = crate::setup::discover() else {
        eprintln!("fatal: not a git repository (or any of the parent directories): .git");
        return Ok(ExitCode::from(128));
    };

    // `initialize_task_config()` (builtin/gc.c:1464) is the first config read,
    // after `parse_options()` and the `--auto`/`--schedule` check, and its
    // `gc_config()` ends in `git_default_config()`. So an option error or a bad
    // `--task` answers 129 under a config value that callback refuses. The
    // repository settings block is not read here at all: measured against git
    // 2.55.0, `-c core.packedGitLimit=bogus maintenance run --task=pack-refs`
    // dies inside the `pack-refs` child and ends `error: task 'pack-refs'
    // failed` at exit 1.
    if let Err(rejection) = crate::cmd_config::validate_gc(&repo) {
        return Err(rejection.into_error());
    }

    // git validates `maintenance.strategy` only when it is about to consult it,
    // which a `--task` run never does â `run --task=gc` succeeds under a strategy
    // value that makes a bare `run` die. The check lands before `--auto`'s work,
    // so a bad value is fatal even there.
    let strategy = if selected.is_empty() {
        match configured_strategy(&repo) {
            Ok(strategy) => strategy,
            Err(value) => return Ok(unknown_strategy(&value)),
        }
    } else {
        None
    };
    if leftover {
        return Ok(usage_error(RUN_USAGE, None));
    }

    run_tasks(&repo, &selected, scheduled, strategy, RunOpts { auto, quiet, detach })
}

/// Run the selected maintenance tasks in git's order and report the way git's
/// `maintenance_run_tasks()` does.
///
/// # Selection
///
/// `selected` is the `--task` set, empty when none was given. With it non-empty
/// the tasks run in [`TASKS`] order and the config is not consulted at all.
/// Otherwise [`plan`] derives the set from `maintenance.strategy`,
/// `maintenance.<task>.enabled` and â for a `--schedule` run â
/// `maintenance.<task>.schedule`, in [`CONFIG_ORDER`].
///
/// # Phases
///
/// Every selected task's foreground half runs first, then — under `--detach` —
/// the process daemonizes, and the background halves run in the daemon; see
/// [`run_task`] for what each half does.
fn run_tasks(
    repo: &gix::Repository,
    selected: &[String],
    scheduled: Option<Schedule>,
    strategy: Option<Strategy>,
    opts: RunOpts,
) -> Result<ExitCode> {
    let order = plan(repo, selected, scheduled, strategy);

    // `maintenance_run_tasks()` (builtin/gc.c:1785-1828) holds
    // `<objdir>/maintenance.lock` for the whole run. Another maintenance holding
    // it is not an error; under `--auto` it is likely a recursive process stack,
    // so not even a warning.
    let objdir = repo.objects.store_ref().path().to_path_buf();
    let lock_path = objdir.join("maintenance.lock");
    let Ok(_lock) = MaintenanceLock::take(lock_path) else {
        if !opts.auto && !opts.quiet {
            let shown = super::prune_packed::display_objdir(repo, &objdir).join("maintenance");
            eprintln!("warning: lock file '{}' exists, skipping maintenance", shown.display());
        }
        return Ok(ExitCode::SUCCESS);
    };

    // git reports a failing task on stderr and keeps going, then exits 1 â
    // `error: task 'incremental-repack' failed` on a repository with no packs,
    // observed on git 2.55.0.
    //
    // A condition or a task that dies does so in this process: `fatal:` and 128,
    // the lock removed on the way out as the tempfile's atexit handler does.
    let mut failed = false;
    let mut run_phase = |phase: Phase| -> std::result::Result<(), String> {
        for &task in &order {
            // `maybe_run_task()` (builtin/gc.c:1758-1783): a task with nothing
            // to do in this phase is skipped before its condition is asked, and
            // under `--auto` a task runs only when its own `auto_condition` says
            // the repository needs it — asked again in each phase it has work in.
            if !has_phase(task, phase) {
                continue;
            }
            if opts.auto && !auto_condition(repo, task)? {
                continue;
            }
            if !run_task(repo, task, phase, opts)? {
                eprintln!("error: task '{task}' failed");
                failed = true;
            }
        }
        Ok(())
    };
    let mut phases = || -> std::result::Result<(), String> {
        run_phase(Phase::Foreground)?;
        // "Failure to daemonize is ok, we'll continue in foreground."
        if opts.detach == Some(true) {
            let _ = crate::setup::daemonize();
        }
        run_phase(Phase::Background)
    };
    if let Err(message) = phases() {
        eprintln!("fatal: {message}");
        return Ok(ExitCode::from(128));
    }

    Ok(if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// `maintenance run`'s options as `maintenance_run_tasks()` reads them.
#[derive(Clone, Copy)]
struct RunOpts {
    auto: bool,
    quiet: bool,
    /// `opts.detach`: `None` is git's `-1`, "not asked either way".
    detach: Option<bool>,
}

/// `enum task_phase` (builtin/gc.c:1753-1756): the work done before
/// `daemonize()` and the work done after it.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Foreground,
    Background,
}

/// Whether the `tasks[]` table (builtin/gc.c:1700-1751) gives `task` a function
/// for `phase`: `pack-refs` and `reflog-expire` are foreground only, `gc` has
/// both halves, and every other task runs in the background.
fn has_phase(task: &str, phase: Phase) -> bool {
    match task {
        "pack-refs" | "reflog-expire" => phase == Phase::Foreground,
        "gc" => true,
        _ => phase == Phase::Background,
    }
}

/// `<objdir>/maintenance.lock`, taken with `O_CREAT | O_EXCL` and removed when
/// dropped — which a daemonizing parent's `exit(0)` never does, leaving it to the
/// child that carries on with the run.
struct MaintenanceLock(PathBuf);

impl MaintenanceLock {
    fn take(path: PathBuf) -> std::io::Result<Self> {
        std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok(MaintenanceLock(path))
    }
}

impl Drop for MaintenanceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// One task's function for one phase, answering whether it succeeded.
///
/// # What the tasks do
///
///   * **`pack-refs`** — the `git pack-refs --all --prune [--auto]` child
///     `maintenance_task_pack_refs()` runs.
///   * **`reflog-expire`** — the `git reflog expire --all` child
///     `maintenance_task_reflog_expire()` runs (builtin/gc.c:329-336).
///   * **`gc`** — in the foreground `gc_foreground_tasks()` (builtin/gc.c:834-842):
///     `pack-refs` unless `gc.packRefs` is false, then `reflog expire --all`
///     unless both reflog expiries are `never`. In the background
///     `maintenance_task_gc_background()` (builtin/gc.c:1253-1272): a
///     `git gc [--auto] --[no-]quiet --no-detach --skip-foreground-tasks` child.
///   * **`geometric-repack`** — the ported [`super::repack::repack`] with the
///     argument list git 2.55.0 spawns. The pack's bytes differ from git's:
///     `gix-pack` stores every object undeltified
///     (`Mode::PackCopyAndBaseObjects`), so the pack is a well-formed one with the
///     correct object set, larger than git's.
///   * **`rerere-gc`** — [`super::rerere::rerere`], guarded on `rr-cache`
///     existing so a repository that never recorded a resolution does not enter
///     the delegate's `read_dir` error path, which git has no equivalent of.
///   * **`worktree-prune`** — [`super::gc::prune_worktrees`], the same
///     `worktree prune --expire <gc.worktreePruneExpire>` port `git gc` runs.
///   * **`commit-graph`** — the `git commit-graph write --split --reachable`
///     child `run_write_commit_graph()` runs.
///   * **`loose-objects`** — [`prune_packed_task`] then [`pack_loose`], which is
///     `prune_packed(opts) || pack_loose(opts)` verbatim.
///   * **`incremental-repack`** — [`incremental_repack`], the
///     `multi-pack-index write` / `expire` / `repack --batch-size=<n>` sequence.
///   * **`prefetch`** — [`prefetch`], one `git fetch <remote> --prefetch ...` per
///     configured remote, which is what `fetch_remote()` spawns.
fn run_task(
    repo: &gix::Repository,
    task: &str,
    phase: Phase,
    opts: RunOpts,
) -> std::result::Result<bool, String> {
    let pack_refs = || {
        let mut args = vec!["pack-refs", "--all", "--prune"];
        if opts.auto {
            args.push("--auto");
        }
        spawn_git(repo, &args)
    };
    Ok(match (task, phase) {
        // A child, as `maintenance_task_pack_refs()` runs it (`run_command(&cmd)`,
        // builtin/gc.c): a value `pack-refs` dies on at ref-store setup or at
        // `packed_refs_lock()` — `core.logAllRefUpdates`, `core.packedRefsTimeout` —
        // ends that process with 128, which the task reports as
        // `error: task 'pack-refs' failed` at exit 1.
        ("pack-refs", _) => pack_refs(),
        ("reflog-expire", _) => spawn_git(repo, &["reflog", "expire", "--all"]),
        ("gc", Phase::Foreground) => {
            // `cfg->pack_refs` is `-1` for `notbare`, which is true here: only
            // `cmd_gc()` resolves it against the repository.
            if super::gc::pack_refs_setting(repo).unwrap_or(true) && !pack_refs() {
                eprintln!("error: failed to run pack-refs");
                return Ok(false);
            }
            if super::gc::reflog_expire_enabled(repo) && !spawn_git(repo, &["reflog", "expire", "--all"]) {
                eprintln!("error: failed to run reflog");
                return Ok(false);
            }
            true
        }
        ("gc", Phase::Background) => {
            let mut args = vec!["gc"];
            if opts.auto {
                args.push("--auto");
            }
            args.push(if opts.quiet { "--quiet" } else { "--no-quiet" });
            args.extend(["--no-detach", "--skip-foreground-tasks"]);
            spawn_git(repo, &args)
        }
        ("geometric-repack", _) => return geometric_repack(repo, opts),
        ("rerere-gc", _) => {
            // `run_command(&rerere)`: a child, so that what it dies with (an unreadable
            // `rerere.*` or `merge.conflictStyle`) reaches stderr whole, `fatal:` line included.
            !super::rerere::gc_child_runs(repo) || spawn_git(repo, &["rerere", "gc"])
        }
        ("worktree-prune", _) => super::gc::prune_worktrees(repo).is_ok(),
        ("commit-graph", _) => spawn_git(repo, &["commit-graph", "write", "--split", "--reachable"]),
        // `maintenance_task_loose_objects()` is exactly
        // `prune_packed(opts) || pack_loose(opts)`: the `||` short-circuits, so a
        // failing `prune-packed` skips the packing and fails the task.
        ("loose-objects", _) => prune_packed_task(repo, opts.quiet) && pack_loose(repo, opts.quiet),
        ("incremental-repack", _) => incremental_repack(repo, opts.quiet),
        ("prefetch", _) => prefetch(repo, opts.quiet),
        _ => true,
    })
}

/// `maintenance_task_geometric_repack()` (builtin/gc.c:1240-1252), which is
/// `odb_optimize()` under `ODB_OPTIMIZE_GEOMETRIC` (odb/source-files.c:605-731):
///
/// ```c
/// strvec_pushl(&repack_cmd.args, "repack", "-d", "-l", NULL);
/// [...]
/// if (!(opts->flags & ODB_OPTIMIZE_VERBOSE))
///         strvec_push(&repack_cmd.args, "-q");
/// [...]
/// if (geometry.split < geometry.pack_nr) {
///         strvec_pushf(&repack_cmd.args, "--geometric=%d",
///                      geometry.split_factor);
/// } else {
///         add_repack_all_option(repo, opts, NULL, &repack_cmd.args);
/// }
/// if (repo->settings.core_multi_pack_index)
///         strvec_push(&repack_cmd.args, "--write-midx");
/// ```
///
/// (:626-635, :695-718.) When the split would roll up every pack there is no
/// progression left to keep, and the task repacks everything instead, with the
/// cruft options `gc` would use. `Err` is a `die()` in this process: the
/// optimisation reads `gc.auto`, `gc.autoPackLimit` and `gc.bigPackThreshold`
/// before anything else ([`super::gc::OdbConfig`]), so `-c gc.auto=abc
/// maintenance run` dies at 128 after the foreground tasks ran. There is no
/// `prune` child: "Geometric repacking uses cruft packs" (:736).
fn geometric_repack(repo: &gix::Repository, opts: RunOpts) -> std::result::Result<bool, String> {
    super::gc::OdbConfig::read(repo)?;
    if super::prune::precious_objects(repo) {
        return Ok(true);
    }

    let factor = geometric_split_factor(repo);
    let (split, pack_nr) = geometric_layout(repo);
    let mut cmd = super::gc::RepackCommand {
        argv: strings(&["repack", "-d", "-l"]),
        filter: None,
        filter_to: None,
    };
    if opts.quiet {
        cmd.argv.push("-q".to_string());
    }
    if split < pack_nr {
        cmd.argv.push(format!("--geometric={factor}"));
    } else {
        // `OPTIMIZE_FIELDS_FROM_GC_CONFIG(cfg, 0)` (builtin/gc.c:409-415): the
        // `gc_config()` values, which `maintenance run` has already validated,
        // and no `--expire-to`.
        let snapshot = repo.config_snapshot();
        let prune_expire = snapshot
            .string("gc.pruneExpire")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "2.weeks.ago".to_string());
        let cruft = snapshot.boolean("gc.cruftPacks").unwrap_or(true);
        drop(snapshot);
        let max_cruft_size = crate::config::config_ulong(repo, "gc.maxCruftSize").ok().flatten();
        let args = super::gc::RepackArgs {
            aggressive: false,
            quiet: opts.quiet,
            auto: false,
            prune_expire: Some(&prune_expire),
            cruft,
            max_cruft_size,
            expire_to: None,
            keep_largest_pack: None,
        };
        if let Err(rejection) = super::gc::add_repack_all_option(repo, &mut cmd, &args, &[]) {
            return Err(rejection.into_fatal());
        }
    }
    if repo.config_snapshot().boolean("core.multiPackIndex").unwrap_or(true) {
        cmd.argv.push("--write-midx".to_string());
    }
    Ok(delegate(super::repack::repack(&cmd.argv)))
}

/// Which tasks run, in the order they run.
///
/// `--task` short-circuits everything below it: git ignores the config entirely
/// once a task is named. Otherwise the set comes from `maintenance.strategy`,
/// with `maintenance.<task>.enabled` and â for a `--schedule` run â
/// `maintenance.<task>.schedule` overriding what the strategy decided, and the
/// order comes from [`CONFIG_ORDER`].
fn plan(
    repo: &gix::Repository,
    selected: &[String],
    scheduled: Option<Schedule>,
    strategy: Option<Strategy>,
) -> Vec<&'static str> {
    if !selected.is_empty() {
        return TASKS
            .into_iter()
            .filter(|name| selected.iter().any(|s| s.as_str() == *name))
            .collect();
    }

    let config = repo.config_snapshot();
    let enabled = |name: &str| config.boolean(&format!("maintenance.{name}.enabled"));

    let Some(frequency) = scheduled else {
        // A manual run: the strategy's task set, with `enabled` adding to it or
        // removing from it.
        let default = strategy_manual_tasks(strategy);
        return CONFIG_ORDER
            .into_iter()
            .filter(|name| enabled(name).unwrap_or_else(|| default.contains(name)))
            .collect();
    };

    // A scheduled run: a task needs both a frequency at or below the requested
    // one and an `enabled` verdict, and the strategy supplies the default for
    // each. `maintenance.<task>.schedule`, when present, replaces the strategy's
    // frequency outright â including when it is unparseable, which reads as
    // "never".
    CONFIG_ORDER
        .into_iter()
        .filter(|name| {
            let schedule = match config.string(&format!("maintenance.{name}.schedule")) {
                Some(value) => Schedule::parse(&value.to_string()),
                None => strategy_schedule(strategy, name),
            };
            if schedule.is_none_or(|schedule| schedule > frequency) {
                return false;
            }
            enabled(name).unwrap_or_else(|| strategy_schedule(strategy, name).is_some())
        })
        .collect()
}

/// A delegate's outcome as the success flag git's task runner works in.
///
/// git judges a task by its child's exit status. `ExitCode` cannot be inspected
/// â it is opaque and implements neither `PartialEq` nor a getter â so the test
/// here is whether the delegate returned an error instead. The two agree for
/// every call this module makes: each delegate is handed a fixed, valid argument
/// list, and a non-zero `ExitCode` from these modules means a usage error or a
/// missing repository, neither of which a fixed list in a discovered repository
/// can produce. A genuine failure inside them surfaces as `Err`.
fn delegate(outcome: Result<ExitCode>) -> bool {
    outcome.is_ok()
}

/// Run one of git's maintenance children â `git <args>` in this repository â and
/// report whether it succeeded, which is `!run_command(&child)` in gc.c.
///
/// A child rather than an in-process call because that is the only way to see
/// the verb's *exit code*: a porcelain that fails politely returns
/// `Ok(ExitCode::from(1))`, which [`delegate`] cannot tell from success, and git
/// keys every one of these tasks on exactly that code. `git multi-pack-index
/// write` in a repository with no packs is the case that matters â it reports
/// `error: no pack files to index.` and exits non-zero, and the task has to fail
/// with it.
///
/// `stdout` is inherited: none of these children print anything on their success
/// path, and git lets what they do print through.
fn spawn_git(repo: &gix::Repository, args: &[&str]) -> bool {
    let Ok(exe) = crate::hosted::git_exe() else {
        return false;
    };
    git_child(repo, exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// `maintenance_task_prefetch()` (builtin/gc.c:1236) and the `fetch_remote()`
/// (builtin/gc.c:1216) it runs over every remote:
///
/// ```c
/// if (remote->skip_default_update)
///         return 0;
///
/// child.git_cmd = 1;
/// strvec_pushl(&child.args, "fetch", remote->name,
///              "--prefetch", "--prune", "--no-tags",
///              "--no-write-fetch-head", "--recurse-submodules=no",
///              NULL);
///
/// if (opts->quiet)
///         strvec_push(&child.args, "--quiet");
/// ```
///
/// `--prefetch` is what keeps this from moving a single remote-tracking ref:
/// `filter_prefetch_refspec()` rewrites every destination into
/// `refs/prefetch/<remote>/*`, so the objects arrive and nothing a caller reads
/// changes. `for_each_remote()` (remote.c:865) stops at the first callback that
/// fails, and `maintenance_task_prefetch` then reports
/// `error: failed to prefetch remotes`. A repository with no remotes configured
/// runs nothing and succeeds.
///
/// `remote.<name>.skipDefaultUpdate` and its alias `remote.<name>.skipFetchAll`
/// both set `skip_default_update` (remote.c:507-510).
fn prefetch(repo: &gix::Repository, quiet: bool) -> bool {
    let config = repo.config_snapshot();
    for name in repo.remote_names() {
        let name = name.to_string();
        let skip = ["skipDefaultUpdate", "skipFetchAll"].iter().any(|key| {
            config
                .boolean(&format!("remote.{name}.{key}"))
                .unwrap_or(false)
        });
        if skip {
            continue;
        }
        let mut args = vec![
            "fetch",
            name.as_str(),
            "--prefetch",
            "--prune",
            "--no-tags",
            "--no-write-fetch-head",
            "--recurse-submodules=no",
        ];
        if quiet {
            args.push("--quiet");
        }
        if !spawn_git(repo, &args) {
            eprintln!("error: failed to prefetch remotes");
            return false;
        }
    }
    true
}

/// `prune_packed()` (gc.c:1287): `git prune-packed [--quiet]`.
fn prune_packed_task(repo: &gix::Repository, quiet: bool) -> bool {
    let mut args = vec!["prune-packed"];
    if quiet {
        args.push("--quiet");
    }
    spawn_git(repo, &args)
}

/// `pack_loose()` (gc.c:1354): fold every loose object into one pack named
/// `<object-dir>/pack/loose`.
///
/// git spawns `git pack-objects [--quiet|--no-quiet] <objdir>/pack/loose` and
/// feeds it the loose object ids on stdin, discarding the pack hash the child
/// prints. A child is used here for the same reason git uses one: `pack-objects`
/// reads its object list from the process's stdin, which this process is not
/// free to replace.
///
/// `maintenance.loose-objects.batchSize` bounds how many ids are written
/// (default 50000; `0` removes the limit, and a positive value is decremented so
/// the comparison is an equality on the limit, exactly as git does). A repository
/// with no loose object at all starts no child and succeeds.
fn pack_loose(repo: &gix::Repository, quiet: bool) -> bool {
    let objdir = repo.objects.store_ref().path().to_path_buf();
    let batch_size = match repo
        .config_snapshot()
        .integer("maintenance.loose-objects.batchSize")
        .unwrap_or(50_000)
    {
        0 => usize::MAX,
        n if n > 0 => (n - 1) as usize,
        // A negative value is not special-cased by git either: the counter is
        // already past it, so the very first object ends the loop.
        _ => 0,
    };

    let loose = loose_object_ids(repo, batch_size.saturating_add(1));
    if loose.is_empty() {
        return true;
    }

    let Ok(exe) = crate::hosted::git_exe() else {
        return false;
    };
    let mut child = git_child(repo, exe);
    child
        .arg("pack-objects")
        .arg(if quiet { "--quiet" } else { "--no-quiet" })
        .arg(objdir.join("pack").join("loose"))
        .stdin(std::process::Stdio::piped())
        // "git-pack-objects(1) ends up writing the pack hash to stdout, which we
        // do not care for."
        .stdout(std::process::Stdio::null());
    let Ok(mut child) = child.spawn() else {
        eprintln!("error: failed to start 'git pack-objects' process");
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let mut payload = String::with_capacity(loose.len() * 41);
        for id in &loose {
            payload.push_str(id);
            payload.push('\n');
        }
        // A short write is the child having died; `finish_command` below reports it.
        let _ = stdin.write_all(payload.as_bytes());
    }
    match child.wait() {
        Ok(status) if status.success() => true,
        _ => {
            eprintln!("error: failed to finish 'git pack-objects' process");
            false
        }
    }
}

/// The hex ids of at most `limit` loose objects in the repository's own object
/// directory, in `for_each_loose_file_in_source` order (fan-out directory, then
/// the entries within it).
fn loose_object_ids(repo: &gix::Repository, limit: usize) -> Vec<String> {
    let objdir = repo.objects.store_ref().path().to_path_buf();
    let name_len = repo.object_hash().len_in_hex() - 2;
    let mut out = Vec::new();
    for fanout in 0..256u16 {
        let prefix = format!("{fanout:02x}");
        let Ok(entries) = std::fs::read_dir(objdir.join(&prefix)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|name| {
                name.len() == name_len
                    && name.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            .collect();
        // `readdir` order is filesystem-dependent; sorting makes the id list â and
        // so the pack git names after it â the same on two runs of the same repo.
        names.sort();
        for name in names {
            out.push(format!("{prefix}{name}"));
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

/// `maintenance_task_incremental_repack()` (gc.c:1552): write the
/// multi-pack-index, expire the packs it has superseded, then repack the small
/// ones together.
///
/// `core.multiPackIndex = false` skips the task with git's warning and counts as
/// success. Each of the three steps is `git multi-pack-index <verb>` with
/// `--progress`/`--no-progress`, and the third adds `--batch-size` from
/// [`auto_pack_size`]; a failing step reports git's message and stops.
fn incremental_repack(repo: &gix::Repository, quiet: bool) -> bool {
    if repo.config_snapshot().boolean("core.multiPackIndex") == Some(false) {
        eprintln!("warning: skipping incremental-repack task because core.multiPackIndex is disabled");
        return true;
    }
    let progress = if quiet { "--no-progress" } else { "--progress" };

    if !spawn_git(repo, &["multi-pack-index", "write", progress]) {
        eprintln!("error: failed to write multi-pack-index");
        return false;
    }
    if !spawn_git(repo, &["multi-pack-index", "expire", progress]) {
        eprintln!("error: 'git multi-pack-index expire' failed");
        return false;
    }
    let batch = format!("--batch-size={}", auto_pack_size(repo));
    if !spawn_git(repo, &["multi-pack-index", "repack", progress, &batch]) {
        eprintln!("error: 'git multi-pack-index repack' failed");
        return false;
    }
    true
}

/// `get_auto_pack_size()` (gc.c): one byte more than the second largest pack,
/// capped at two gigabytes.
///
/// git's comment: "we optimize for one large pack-file (i.e. from a clone) and
/// expect the rest to be small and they can be repacked quickly â¦ This ensures
/// that we will repack at least two packs if there are three or more packs."
fn auto_pack_size(repo: &gix::Repository) -> u64 {
    const TWO_GIGABYTES: u64 = i32::MAX as u64;
    let mut largest: u64 = 0;
    let mut second: u64 = 0;
    let pack_dir = repo.objects.store_ref().path().join("pack");
    for entry in std::fs::read_dir(&pack_dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "pack") {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if size > largest {
            second = largest;
            largest = size;
        } else if size > second {
            second = size;
        }
    }
    (second + 1).min(TWO_GIGABYTES)
}

/// Borrow a fixed argument list as the `&[String]` every porcelain entry takes.
fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_string()).collect()
}

/// `git maintenance is-needed` â report whether maintenance would do work.
///
/// Exit 0 means "needed", exit 1 means "not needed"; nothing is ever printed and
/// nothing in the repository is touched. A repository is still required, but
/// only after parse-options has run: outside one git reports `fatal: not a git
/// repository ...` and exits 128, while `is-needed --task=bogus` outside a
/// repository reports the bad task name instead.
///
/// Without `--auto` the answer is 0 whenever it is reached. git only consults a
/// task's `auto_condition` when `--auto` is given; with the flag absent every
/// selected task counts as needed, so the reply does not depend on the task set,
/// on the `maintenance.<task>.enabled` config, or on the state of the
/// repository. That was checked against git 2.55.0 in an empty repo, a bare
/// repo, a freshly `gc`-ed repo and a detached HEAD, for each of the nine task
/// names and with every task explicitly disabled â 0 in every case.
///
/// The exception is `maintenance.strategy`: deriving the default task set reads
/// it, so a value outside `gc`/`geometric`/`incremental` is fatal (128) before
/// any answer is given. `--task` supplies the set directly and skips the read,
/// which is why `is-needed --task=gc` still exits 0 under a strategy value that
/// makes a bare `is-needed` die.
///
/// `--auto` is the part that is not ported. Its per-task conditions rest on
/// git's loose-object estimator, which counts the entries of the single
/// `objects/17/` fanout directory and multiplies by 256, then compares against
/// `gc.auto` scaled by the same factor. That sampling is observable: with 300
/// loose objects and `gc.auto=10` git answers "not needed" because the sampled
/// directory happens to be empty, while 900 loose objects and `gc.auto=1`
/// answers "needed". Reproducing the thresholds without git's source would be
/// guesswork, and since the answer is carried by the exit code alone a wrong
/// guess is silent.
///
/// Note that `--schedule` is *not* accepted here despite appearing in git's own
/// usage block â the option belongs to `run`, and `is-needed --schedule=daily`
/// reports ``unknown option `schedule=daily'``.
fn is_needed_sub(args: &[String]) -> Result<ExitCode> {
    let mut auto = false;
    let mut end_of_opts = false;
    let mut selected: Vec<String> = Vec::new();
    // The `--task` arguments as typed, which is what git tests for a repeat.
    let mut typed_tasks: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_opts {
            return Ok(usage_error(IS_NEEDED_USAGE, None));
        }
        match a {
            // `--help-all` joins `-h`: parse_options_step() tests that name with
            // a `strcmp()` of its own ahead of parse_long_opt(), so it never
            // abbreviates and never takes an `=<value>`, and it renders
            // `USAGE_FULL` — the same block, this table having no
            // `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(IS_NEEDED_USAGE));
            }
            "--" => end_of_opts = true,
            "--auto" => auto = true,
            "--no-auto" => auto = false,
            "--task" => {
                let Some(value) = args.get(i + 1) else {
                    return Ok(bare_error("option `task' requires a value"));
                };
                match take_task(&mut typed_tasks, value) {
                    Err(code) => return Ok(code),
                    Ok(canonical) => push_task(&mut selected, canonical),
                }
                i += 1;
            }
            _ if a.starts_with("--task=") => {
                match take_task(&mut typed_tasks, &a["--task=".len()..]) {
                    Err(code) => return Ok(code),
                    Ok(canonical) => push_task(&mut selected, canonical),
                }
            }
            _ => match option_name(a) {
                Some(msg) => return Ok(usage_error(IS_NEEDED_USAGE, Some(&msg))),
                None => return Ok(usage_error(IS_NEEDED_USAGE, None)),
            },
        }
        i += 1;
    }

    // git checks the repository only after parse-options has had its say, so
    // `is-needed --task=bogus` outside a repository still reports the bad task.
    let Ok(repo) = crate::setup::discover() else {
        eprintln!("fatal: not a git repository (or any of the parent directories): .git");
        return Ok(ExitCode::from(128));
    };

    // The config walk comes after parsing, too, and reaches
    // `git_default_config()` but not the settings block: measured against git
    // 2.55.0, `-c core.createObject=bogus maintenance is-needed` dies at 128 while
    // `-c core.packedGitLimit=bogus` exits 0.
    if let Err(rejection) = crate::cmd_config::validate_gc(&repo) {
        return Err(rejection.into_error());
    }

    // Without `--task` the answer is derived from the strategy's task set, so an
    // unusable `maintenance.strategy` is fatal here exactly as it is for `run` â
    // and, as there, naming a task skips the read and with it the rejection.
    let strategy = if selected.is_empty() {
        match configured_strategy(&repo) {
            Ok(strategy) => strategy,
            Err(value) => return Ok(unknown_strategy(&value)),
        }
    } else {
        None
    };

    if auto {
        // git's loop stops at the first task whose condition says yes. The task
        // set is the *manual* one â `is-needed` has no `--schedule`.
        let mut needed = false;
        for task in plan(&repo, &selected, None, strategy) {
            match auto_condition(&repo, task) {
                Ok(false) => continue,
                Ok(true) => {
                    needed = true;
                    break;
                }
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
        }
        return Ok(if needed {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }

    // No `--auto`: no condition is evaluated, so every selected task is needed.
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// `--auto` â git's per-task auto conditions (`builtin/gc.c`'s `tasks[]` table)
// ---------------------------------------------------------------------------

/// The verdict a `maintenance.<task>.auto` value carries.
///
/// Every condition in git's table reads its key with `repo_config_get_int()`
/// into a per-task default and then branches on the sign the same way: `0`
/// switches the task off, a negative value forces it on without measuring
/// anything, and a positive value is the threshold the task's own count is
/// compared against.
enum Gate {
    Never,
    Always,
    Threshold(i64),
}

/// Read one `maintenance.<task>.auto`-shaped key and classify it. A missing or
/// unparsable value leaves git's built-in `default` in place, which is what
/// `repo_config_get_int()` does when it fails.
fn gate(repo: &gix::Repository, key: &str, default: i64) -> Gate {
    match repo.config_snapshot().integer(key).unwrap_or(default) {
        0 => Gate::Never,
        n if n < 0 => Gate::Always,
        n => Gate::Threshold(n),
    }
}

/// git's `maybe_run_task()` gate: whether `--auto` lets `task` run.
///
/// `prefetch` is the one selectable task git's table leaves without an
/// `auto_condition`, and `maybe_run_task` treats a missing condition as "do not
/// run", so `--auto` never prefetches.
fn auto_condition(repo: &gix::Repository, task: &str) -> std::result::Result<bool, String> {
    Ok(match task {
        "pack-refs" => pack_refs_condition(repo),
        "reflog-expire" => reflog_expire_condition(repo),
        "worktree-prune" => worktree_prune_condition(repo),
        // `gc_condition()` (builtin/gc.c:948-955) is `odb_optimize_required()`,
        // which dies on what it cannot read.
        "gc" => super::gc::gc_needed(repo)? && pre_auto_gc_allows(repo),
        "loose-objects" => loose_objects_condition(repo),
        "commit-graph" => commit_graph_condition(repo),
        "rerere-gc" => rerere_gc_condition(repo),
        "incremental-repack" => incremental_repack_condition(repo),
        "geometric-repack" => geometric_repack_condition(repo),
        _ => false,
    })
}

/// The tail of git's `need_to_gc()`: once a heuristic has tripped, the
/// `pre-auto-gc` hook still gets to veto the run by exiting non-zero.
fn pre_auto_gc_allows(repo: &gix::Repository) -> bool {
    crate::hooks::run(repo, "pre-auto-gc", &[], None).unwrap_or(true)
}

/// `loose_object_auto_condition()`: at least `maintenance.loose-objects.auto`
/// (default 100) loose objects exist. Unlike `too_many_loose_objects()` this
/// counts for real â git walks the fan-out directories and stops at the limit.
fn loose_objects_condition(repo: &gix::Repository) -> bool {
    let limit = match gate(repo, "maintenance.loose-objects.auto", 100) {
        Gate::Never => return false,
        Gate::Always => return true,
        Gate::Threshold(limit) => limit,
    };
    count_loose_objects(repo, limit) >= limit
}

/// Loose objects in the repository's own object directory, counted no further
/// than `limit` â git's `for_each_loose_file_in_source` stops as soon as its
/// callback returns non-zero.
fn count_loose_objects(repo: &gix::Repository, limit: i64) -> i64 {
    let objdir = repo.objects.store_ref().path().to_path_buf();
    let name_len = repo.object_hash().len_in_hex() - 2;
    let mut count: i64 = 0;
    for fanout in 0..256u16 {
        let Ok(entries) = std::fs::read_dir(objdir.join(format!("{fanout:02x}"))) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.len() != name_len
                || !name.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                continue;
            }
            count += 1;
            if count >= limit {
                return count;
            }
        }
    }
    count
}

/// `rerere_gc_condition()` (builtin/gc.c:397-408, git 2.56):
/// `maintenance.rerere-gc.auto` (default 512) is `0` for never and negative for
/// always; otherwise [`super::rerere::rerere_gc_needed`] estimates whether that
/// many stale records have built up.
fn rerere_gc_condition(repo: &gix::Repository) -> bool {
    let limit = repo
        .config_snapshot()
        .integer("maintenance.rerere-gc.auto")
        .unwrap_or(512);
    if limit <= 0 {
        return limit < 0;
    }
    super::rerere::rerere_gc_needed(repo, limit as usize)
}

/// `worktree_prune_condition()`: at least `maintenance.worktree-prune.auto`
/// (default 1) of the administrative directories under `worktrees/` are
/// prunable, judged by the same `should_prune_worktree()` the task itself uses
/// and the same `gc.worktreePruneExpire` cutoff.
fn worktree_prune_condition(repo: &gix::Repository) -> bool {
    let mut limit = repo
        .config_snapshot()
        .integer("maintenance.worktree-prune.auto")
        .unwrap_or(1);
    if limit <= 0 {
        return limit < 0;
    }
    let Some(expire) = worktree_prune_expiry(repo) else {
        // git's `parse_expiry_date` failure path leaves `should_prune` at 0.
        return false;
    };
    let Ok(entries) = std::fs::read_dir(repo.common_dir().join("worktrees")) else {
        return false;
    };
    for entry in entries.flatten() {
        if limit == 0 {
            break;
        }
        if super::worktree::is_prunable(&entry.path(), expire.max(0) as u64) {
            limit -= 1;
        }
    }
    limit == 0
}

/// `cfg->prune_worktrees_expire`, the `gc.worktreePruneExpire` cutoff that both
/// the `worktree-prune` task and its auto condition measure against; `3.months.ago`
/// when unset.
fn worktree_prune_expiry(repo: &gix::Repository) -> Option<i64> {
    match repo.config_snapshot().string("gc.worktreePruneExpire") {
        Some(value) => super::gc::parse_reflog_expiry(value.to_str_lossy().as_ref()),
        None => super::gc::parse_reflog_expiry("3.months.ago"),
    }
}

/// `reflog_expire_condition()`: at least `maintenance.reflog-expire.auto`
/// (default 100) entries of `HEAD`'s reflog would be dropped by an expiry run.
///
/// git builds the policy from the `gc.*reflogExpire*` config and resolves it for
/// `HEAD`, then counts with `should_expire_reflog_ent()`. That callback's
/// reachability arm degenerates here: the condition leaves `mark_list` empty, so
/// `is_unreachable()` reports every non-null commit as unreachable. With the
/// defaults it never runs at all â `expire_total` (30 days) is later than
/// `expire_unreachable` (90 days), so an entry old enough for the second test has
/// already been caught by the first.
fn reflog_expire_condition(repo: &gix::Repository) -> bool {
    let limit = match gate(repo, "maintenance.reflog-expire.auto", 100) {
        Gate::Never => return false,
        Gate::Always => return true,
        Gate::Threshold(limit) => limit,
    };

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let (expire_total, expire_unreach) =
        super::reflog::ExpireConfig::read(repo, now).for_ref("HEAD", None, None);

    // `refs_for_each_reflog_ent(get_main_ref_store(the_repository), "HEAD",
    // count_reflog_entries, &data)`, which reads the log through the ref store.
    let mut count: i64 = 0;
    let _ = crate::refstore::for_each_reflog_entry(repo, "HEAD", false, |entry| {
        let at = entry.timestamp as i64;
        let expires = at < expire_total
            || (at < expire_unreach && (!entry.old_oid.is_null() || !entry.new_oid.is_null()));
        if expires {
            count += 1;
            if count >= limit {
                return std::ops::ControlFlow::Break(());
            }
        }
        std::ops::ControlFlow::Continue(())
    });
    count >= limit
}

/// `pack_refs_condition()` (builtin/gc.c:247-269):
/// `refs_optimize_required(…, REFS_OPTIMIZE_PRUNE | REFS_OPTIMIZE_AUTO)` on the
/// main ref store. A reftable store answers whether its auto-compaction would
/// do anything (`reftable_be_optimize_required()`); for the files store it is
/// more loose references than git's packed-refs-size heuristic allows.
///
/// The budget is `log2(packed-refs size / 100) * 5`, floored at 16 â roughly
/// sixteen more loose refs per factor of ten of already-packed refs. Only the
/// refs `pack-refs --all` would actually pack are counted: shared (non
/// per-worktree) names that are neither symbolic nor broken.
fn pack_refs_condition(repo: &gix::Repository) -> bool {
    if crate::refstore::is_reftable(repo) {
        // `if (refs_optimize_required(…, &required)) return 0;`
        return repo.reftable_optimize_required(true).unwrap_or(false);
    }
    // git's `log2u(packed_size / 100) * 5`, floored at 16.
    let packed_size = std::fs::metadata(repo.refs.packed_refs_path()).map_or(0usize, |m| m.len() as usize);
    let scaled = packed_size / 100;
    let log2 = if scaled == 0 {
        0
    } else {
        usize::BITS as usize - 1 - scaled.leading_zeros() as usize
    };
    let limit = (log2 * 5).max(16);

    let Ok(loose) = repo.refs.loose_iter() else {
        return false;
    };
    let mut refcount = 0usize;
    for reference in loose.filter_map(Result::ok) {
        // `should_pack_ref()` under `--all`'s `*` include and no exclusions:
        // per-worktree refs, symbolic refs and broken refs are never packed.
        let name = reference.name.as_bstr();
        if ["refs/bisect/", "refs/worktree/", "refs/rewritten/"]
            .iter()
            .any(|prefix| name.starts_with(prefix.as_bytes()))
        {
            continue;
        }
        let Some(oid) = reference.target.try_id() else {
            continue;
        };
        if !repo.has_object(oid) {
            continue;
        }
        refcount += 1;
        if refcount >= limit {
            return true;
        }
    }
    false
}

/// `should_write_commit_graph()`: at least `maintenance.commit-graph.auto`
/// (default 100) reachable commits are missing from the commit-graph.
///
/// A depth-first walk from every reference, exactly as git's `dfs_on_ref` does:
/// a commit already carried by the graph is neither counted nor descended
/// through, because everything behind it is in the graph too.
fn commit_graph_condition(repo: &gix::Repository) -> bool {
    let limit = match gate(repo, "maintenance.commit-graph.auto", 100) {
        Gate::Never => return false,
        Gate::Always => return true,
        Gate::Threshold(limit) => limit,
    };

    let graph = repo.commit_graph().ok();
    let in_graph = |id: &gix::hash::oid| graph.as_ref().is_some_and(|g| g.lookup(id).is_some());

    let Ok(platform) = repo.references() else {
        return false;
    };
    let Ok(all) = platform.all() else {
        return false;
    };

    let mut seen: std::collections::HashSet<gix::ObjectId> = std::collections::HashSet::new();
    let mut count: i64 = 0;
    for mut reference in all.filter_map(Result::ok) {
        // `reference_get_peeled_oid()`: resolve the symref and follow tag chains.
        let Ok(peeled) = reference.peel_to_id() else {
            continue;
        };
        let Some(tip) = peel_to_commit(repo, peeled.detach()) else {
            continue;
        };
        // git marks the tip SEEN before consulting the graph, so a tip shared by
        // two refs is visited once whichever answer the graph gives.
        if !seen.insert(tip) || in_graph(&tip) {
            continue;
        }
        count += 1;
        if count >= limit {
            return true;
        }
        let mut stack = vec![tip];
        while let Some(commit) = stack.pop() {
            for parent in commit_parents(repo, commit) {
                if in_graph(&parent) || !seen.insert(parent) {
                    continue;
                }
                count += 1;
                if count >= limit {
                    return true;
                }
                stack.push(parent);
            }
        }
    }
    false
}

/// The commit `id` names, following tag chains; `None` when it is not a commit,
/// which git's `odb_read_object_info(...) != OBJ_COMMIT` check skips.
fn peel_to_commit(repo: &gix::Repository, id: gix::ObjectId) -> Option<gix::ObjectId> {
    let object = repo.find_object(id).ok()?;
    object.peel_to_kind(gix::object::Kind::Commit).ok().map(|c| c.id)
}

/// The parents of `id`, or an empty list when it cannot be read â git's
/// `repo_parse_commit()` failure path, which skips the commit.
fn commit_parents(repo: &gix::Repository, id: gix::ObjectId) -> Vec<gix::ObjectId> {
    repo.find_object(id)
        .ok()
        .and_then(|o| o.try_into_commit().ok())
        .map(|c| c.parent_ids().map(|p| p.detach()).collect())
        .unwrap_or_default()
}

/// `incremental_repack_auto_condition()`: at least
/// `maintenance.incremental-repack.auto` (default 10) packs are not covered by
/// the multi-pack-index. The whole condition is off when `core.multiPackIndex`
/// is false, which is the one place that key gates this task.
fn incremental_repack_condition(repo: &gix::Repository) -> bool {
    if repo.config_snapshot().boolean("core.multiPackIndex") == Some(false) {
        return false;
    }
    let limit = match gate(repo, "maintenance.incremental-repack.auto", 10) {
        Gate::Never => return false,
        Gate::Always => return true,
        Gate::Threshold(limit) => limit,
    };

    let pack_dir = repo.objects.store_ref().path().join("pack");
    let indexed = midx_pack_names(&pack_dir);
    let mut count: i64 = 0;
    for pack in local_packs(&pack_dir, repo.object_hash()) {
        if count >= limit {
            break;
        }
        if !indexed.contains(&pack.index_name) {
            count += 1;
        }
    }
    count >= limit
}

/// The `.idx` names the multi-pack-index covers, empty when there is none.
fn midx_pack_names(pack_dir: &Path) -> std::collections::HashSet<String> {
    let midx = pack_dir.join("multi-pack-index");
    let Ok(file) = gix::odb::pack::multi_index::File::at(&midx, None) else {
        return std::collections::HashSet::new();
    };
    file.index_names()
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .collect()
}

/// `geometric_repack_auto_condition()`: the geometric split would merge at least
/// two packs, or â when it would not â there are enough loose objects to be
/// worth a new pack.
fn geometric_repack_condition(repo: &gix::Repository) -> bool {
    let auto_value = match gate(repo, "maintenance.geometric-repack.auto", 100) {
        Gate::Never => return false,
        Gate::Always => return true,
        Gate::Threshold(value) => value,
    };
    if geometric_split(repo) > 0 {
        return true;
    }
    super::gc::too_many_loose_objects(repo, auto_value)
}

/// `pack_geometry_split()` over the repository's own non-cruft, non-`.keep`,
/// non-promisor packs: how many of them, taken in ascending object count, the
/// next `repack --geometric=<factor>` would roll into one.
///
/// `maintenance.geometric-repack.splitFactor` (default 2) is the progression's
/// ratio â the same value the task passes to `repack --geometric=`.
pub(super) fn geometric_split(repo: &gix::Repository) -> usize {
    geometric_layout(repo).0
}

/// `maintenance.geometric-repack.splitFactor`, default 2.
fn geometric_split_factor(repo: &gix::Repository) -> i64 {
    repo.config_snapshot()
        .integer("maintenance.geometric-repack.splitFactor")
        .unwrap_or(2)
}

/// `pack_geometry_init()` then `pack_geometry_split()` (repack-geometry.c):
/// `geometry.split` and `geometry.pack_nr`, the packs below the split and the
/// packs the progression weighs at all — local, not kept, not cruft and not
/// promisor packs.
fn geometric_layout(repo: &gix::Repository) -> (usize, usize) {
    let factor = geometric_split_factor(repo).max(0) as u64;
    let pack_dir = repo.objects.store_ref().path().join("pack");
    let mut weights: Vec<u64> = local_packs(&pack_dir, repo.object_hash())
        .into_iter()
        .filter(|p| !p.keep && !p.cruft && !p.promisor)
        .map(|p| p.objects)
        .collect();
    weights.sort_unstable();
    (compute_split(&weights, factor), weights.len())
}

/// `compute_pack_geometry_split()`. `weights` is ascending; the answer is the
/// number of packs at the light end that do not already form a geometric
/// progression, grown by however many of the heavy packs the rolled-up pack
/// would itself absorb.
fn compute_split(weights: &[u64], factor: u64) -> usize {
    if weights.is_empty() {
        return 0;
    }
    // Count the packs that already form a progression, from the heavy end down.
    let mut i = weights.len() - 1;
    while i > 0 {
        if weights[i] < factor.saturating_mul(weights[i - 1]) {
            break;
        }
        i -= 1;
    }
    // The top element of the last-compared pair cannot be in the progression, so
    // the split moves one right â unless the scan ran all the way to the end.
    let mut split = if i == 0 { 0 } else { i + 1 };

    let mut total: u64 = weights[..split].iter().copied().sum();
    for &weight in &weights[split..] {
        if weight >= factor.saturating_mul(total) {
            break;
        }
        split += 1;
        total = total.saturating_add(weight);
    }
    split
}

/// One pack in the repository's own `objects/pack`, carrying the `struct
/// packed_git` flags the auto conditions branch on.
struct Pack {
    /// The `.idx` file name, which is how a multi-pack-index names its packs.
    index_name: String,
    /// Its object count, `pack_geometry_weight()`'s measure.
    objects: u64,
    /// A `.keep` file sits beside it.
    keep: bool,
    /// A `.mtimes` file sits beside it â git's `is_cruft`.
    cruft: bool,
    /// A `.promisor` file sits beside it.
    promisor: bool,
}

/// Every pack in `pack_dir`. git's conditions only ever look at `pack_local`
/// packs, which is exactly the repository's own pack directory â alternates
/// live elsewhere and are never counted.
fn local_packs(pack_dir: &Path, hash: gix::hash::Kind) -> Vec<Pack> {
    let Ok(entries) = std::fs::read_dir(pack_dir) else {
        return Vec::new();
    };
    let mut packs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        // A pack with no `.pack` beside its index is not a pack git would open.
        if !path.with_extension("pack").exists() {
            continue;
        }
        let Ok(index) = gix::odb::pack::index::File::at(&path, hash) else {
            continue;
        };
        let Some(index_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        packs.push(Pack {
            index_name: index_name.to_owned(),
            objects: u64::from(index.num_objects()),
            keep: path.with_extension("keep").exists(),
            cruft: path.with_extension("mtimes").exists(),
            promisor: path.with_extension("promisor").exists(),
        });
    }
    packs
}

/// `task_option_parse()` (builtin/gc.c:2009-2033): one `--task=<name>` argument,
/// recorded in `typed` and answered with the table entry it selected. `Err` is the
/// callback's `error()` return, which `parse_options` turns into a lone `error:` line
/// at 129 — at the position the argument appears, before any later one is parsed.
///
/// git's two tests are deliberately not symmetric and the asymmetry is reproduced
/// rather than tidied up. The name is *found* with `strcasecmp`, so `--task=GC`
/// selects `gc`; the already-selected test is `unsorted_string_list_has_string()` over
/// the arguments as typed, so only a byte-identical repeat is refused and
/// `--task=GC --task=gc` is accepted. Validity is decided first, which is why an
/// invalid name reports even when a duplicate is also present.
///
/// Selecting one twice used to be silently collapsed here on the reasoning that git's
/// callback set a per-task bit; in git 2.55.0 it keeps a list and refuses instead, so
/// the port answered nothing where git refuses at 129.
fn take_task(
    typed: &mut Vec<String>,
    value: &str,
) -> std::result::Result<&'static str, ExitCode> {
    let Some(canonical) = TASKS.into_iter().find(|task| task.eq_ignore_ascii_case(value)) else {
        return Err(bare_error(&format!("'{value}' is not a valid task")));
    };
    if typed.iter().any(|seen| seen == value) {
        return Err(bare_error(&format!(
            "task '{value}' cannot be selected multiple times"
        )));
    }
    typed.push(value.to_string());
    Ok(canonical)
}

/// Record an accepted `--task` name once. git keeps a repeat only when the two
/// spellings differ, and then runs the task twice; [`plan`] selects by name, so a
/// second entry for the same task would change nothing here.
fn push_task(selected: &mut Vec<String>, value: &str) {
    if !selected.iter().any(|s| s == value) {
        selected.push(value.to_string());
    }
}

/// Validate a `--task` or `--schedule` value the way git's option callbacks do,
/// recording an accepted task name in `selected` and an accepted frequency in
/// `scheduled` â the callback overwrites, so a repeated `--schedule` keeps the
/// last one.
///
/// Returns `Some(exit_code)` when the value is rejected, `None` when accepted.
fn check_value(
    name: &str,
    value: &str,
    scheduled: &mut Option<Schedule>,
    selected: &mut Vec<String>,
    typed: &mut Vec<String>,
) -> Result<Option<ExitCode>> {
    match name {
        "task" => match take_task(typed, value) {
            Err(code) => return Ok(Some(code)),
            Ok(canonical) => push_task(selected, canonical),
        },
        "schedule" => {
            let Some(frequency) = Schedule::parse(value) else {
                // git's `parse_schedule` dies rather than raising a usage error.
                eprintln!("fatal: unrecognized --schedule argument '{value}'");
                return Ok(Some(ExitCode::from(128)));
            };
            *scheduled = Some(frequency);
        }
        _ => crate::git_fatal!("internal: unexpected option name {name:?}"),
    }
    Ok(None)
}

/// `git maintenance start [--scheduler=<scheduler>]` (builtin/gc.c:3013-3045).
fn start_sub(args: &[String]) -> Result<ExitCode> {
    // `struct maintenance_start_opts opts = { 0 }`: `SCHEDULER_AUTO`.
    let mut scheduler = super::maintenance_schedule::Scheduler::Auto;
    let mut end_of_opts = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_opts {
            return Ok(usage_error(START_USAGE, None));
        }
        match a {
            // `--help-all` joins `-h`: parse_options_step() tests that name with
            // a `strcmp()` of its own ahead of parse_long_opt(), so it never
            // abbreviates and never takes an `=<value>`, and it renders
            // `USAGE_FULL` — the same block, this table having no
            // `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(START_USAGE));
            }
            "--" => end_of_opts = true,
            "--scheduler" => {
                let Some(value) = args.get(i + 1) else {
                    return Ok(bare_error("option `scheduler' requires a value"));
                };
                match check_scheduler(value) {
                    Ok(s) => scheduler = s,
                    Err(code) => return Ok(code),
                }
                i += 1;
            }
            _ if a.starts_with("--scheduler=") => match check_scheduler(&a["--scheduler=".len()..]) {
                Ok(s) => scheduler = s,
                Err(code) => return Ok(code),
            },
            _ => match option_name(a) {
                Some(msg) => return Ok(usage_error(START_USAGE, Some(&msg))),
                None => return Ok(usage_error(START_USAGE, None)),
            },
        }
        i += 1;
    }

    let repo = crate::setup::discover()?;
    super::maintenance_schedule::start(&repo, scheduler)
}

/// `maintenance_opt_scheduler()` (builtin/gc.c:2924-2936): `parse_scheduler()`,
/// or a lone `error:` line and exit 129 for a value it does not know.
fn check_scheduler(value: &str) -> std::result::Result<super::maintenance_schedule::Scheduler, ExitCode> {
    super::maintenance_schedule::parse_scheduler(value)
        .ok_or_else(|| bare_error(&format!("unrecognized --scheduler argument '{value}'")))
}

/// `git maintenance stop` (builtin/gc.c:3047-3059): takes no options at all.
fn stop_sub(args: &[String]) -> Result<ExitCode> {
    let mut end_of_opts = false;
    for a in args {
        let a = a.as_str();
        if end_of_opts {
            return Ok(usage_error(STOP_USAGE, None));
        }
        match a {
            // `--help-all` joins `-h`: parse_options_step() tests that name with
            // a `strcmp()` of its own ahead of parse_long_opt(), so it never
            // abbreviates and never takes an `=<value>`, and it renders
            // `USAGE_FULL` — the same block, this table having no
            // `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(STOP_USAGE));
            }
            "--" => end_of_opts = true,
            _ => match option_name(a) {
                Some(msg) => return Ok(usage_error(STOP_USAGE, Some(&msg))),
                None => return Ok(usage_error(STOP_USAGE, None)),
            },
        }
    }

    let repo = crate::setup::discover()?;
    super::maintenance_schedule::stop(&repo)
}

/// `git maintenance register [--config-file <path>]`.
///
/// Writes `maintenance.auto = false` and, when no `maintenance.strategy` is
/// visible in the merged config, `maintenance.strategy = incremental` into the
/// repository's own config; then appends the repository's realpath to
/// `maintenance.repo` in the target config unless it is already listed. Prints
/// nothing and exits 0, as stock git does â unless a config file cannot be
/// locked, in which case `config.c` reports it and the caller dies: the
/// `error: could not lock config file <path>` line, then git's `fatal:` line,
/// exit 128.
fn register_sub(args: &[String]) -> Result<ExitCode> {
    let config_file = match parse_config_file_opts(args, REGISTER_USAGE, false)? {
        Parsed::Error(code) => return Ok(code),
        Parsed::Ok { config_file, .. } => config_file,
    };

    let repo = crate::setup::discover()?;
    register_repo(&repo, config_file)
}

/// `maintenance_register()` past its option parsing (builtin/gc.c:1726-1763),
/// which `maintenance start` runs too (builtin/gc.c:3041-3042).
pub(super) fn register_repo(repo: &gix::Repository, config_file: Option<PathBuf>) -> Result<ExitCode> {
    let maintpath = maintpath(repo)?;

    // Repository-local config first, matching git's ordering: `auto` is set
    // unconditionally, `strategy` only when nothing already provides a value.
    // Both writes go through the same `repo_config_set_multivar_in_file_gently()`
    // port `git config` uses, so a key appended to a section that already exists
    // is spelled the way git spells it (`\tauto = false`) rather than the way
    // `gix`'s section editor would (`auto=false`).
    let local_path = repo.common_dir().join("config");
    let mut sets: Vec<(&str, &str)> = vec![("maintenance.auto", "false")];
    if repo.config_snapshot().string("maintenance.strategy").is_none() {
        sets.push(("maintenance.strategy", "incremental"));
    }
    for (key, value) in sets {
        // `repo_config_set()` is the non-gently spelling: it dies on the write it
        // could not perform rather than carrying on.
        if let Err(err) = store_key(&local_path, key, Some(value.as_bytes()), ValuePattern::Any, false)
        {
            report_store_error(&err, &local_path);
            eprintln!("fatal: could not set '{key}' to '{value}'");
            return Ok(ExitCode::from(128));
        }
    }

    // The membership test is against the *merged* configuration, whatever
    // `--config-file` says: `repo_config_get_string_multi(the_repository, key,
    // &list)` (builtin/gc.c:2127) never consults `config_file`, which only names
    // where the new value would be written. So a repository already listed in its
    // own local config — or in the system one — is not registered again.
    let found = registered_paths(&repo_registry(repo))
        .is_some_and(|paths| paths.iter().any(|value| value == &maintpath));

    // Then the registry itself: the global config, or `--config-file`.
    let target = match config_file {
        Some(path) => path,
        None => global_config_path()?,
    };
    if !found {
        // `CONFIG_REGEX_NONE` as the value-pattern and `flags = 0`
        // (builtin/gc.c:2146-2148): a pattern that matches nothing, so the new
        // value is appended rather than replacing one of the existing ones.
        if let Err(err) = store_repo_key(&target, Some(maintpath.as_slice()), ValuePattern::Never, false)
        {
            return Ok(store_failure(err, &target, "unable to add", &maintpath));
        }
    }

    Ok(ExitCode::SUCCESS)
}

/// `repo_config_get_string_multi(the_repository, "maintenance.repo", &list)`
/// (builtin/gc.c:2127, 2196), as both subcommands consume it: the configured
/// values in config order, or `None` for the `err != 0` branch neither of them
/// enters.
///
/// `check_multi_string()` (config.c:1873-1890) fails the whole lookup as soon as
/// one entry was written without a value, printing `error: missing value for
/// '<key>'` and returning -1 — an `error:`, not a `die()`, so the exit code is
/// whatever the caller goes on to produce. Both callers read a failed lookup as
/// "this repository is not listed", which is why one valueless entry makes
/// `register` add a duplicate and `unregister` refuse.
fn registered_paths(values: &[Option<BString>]) -> Option<Vec<BString>> {
    if values.iter().any(Option::is_none) {
        eprintln!("error: missing value for '{REPO_KEY}'");
        return None;
    }
    Some(values.iter().flatten().cloned().collect())
}

/// Every occurrence of `maintenance.repo` in the repository's merged
/// configuration, in config order, with a valueless one spelled `None`.
fn repo_registry(repo: &gix::Repository) -> Vec<Option<BString>> {
    let snapshot = repo.config_snapshot();
    collect_repo_key(snapshot.plumbing())
}

/// The same, restricted to one configuration file — `git_configset_add_file()`
/// over a fresh config set (builtin/gc.c:2190-2195).
fn repo_registry_in_file(path: &Path) -> Result<Vec<Option<BString>>> {
    Ok(collect_repo_key(&load_config(path)?))
}

/// Walk `file` for `maintenance.repo`, keeping the distinction `values()` loses:
/// a name written with no `=` is a real occurrence whose value is absent.
fn collect_repo_key(file: &gix::config::File) -> Vec<Option<BString>> {
    file.sections()
        .filter(|section| {
            section.header().name().to_str_lossy().eq_ignore_ascii_case("maintenance")
                && section.header().subsection_name().is_none()
        })
        .flat_map(|section| section.values_implicit("repo"))
        .collect()
}

/// `repo_config_set_multivar_in_file_gently(the_repository, config_file,
/// "maintenance.repo", …)` — the one primitive both subcommands write through,
/// shared with `git config` rather than reimplemented on top of `gix`'s section
/// editor, so the rewritten file has git's own shape (a key line removed whole,
/// and a section its last key just left behind removed with it).
fn store_repo_key(
    target: &Path,
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    multi_replace: bool,
) -> std::result::Result<(), crate::config_store::StoreError> {
    store_key(target, REPO_KEY, value, pattern, multi_replace)
}

/// The same for any `<section>.<name>` key. No directory is created: the lock
/// is taken on `<file>.lock` as it stands (config.c:3062-3071), so a file in a
/// missing directory is `could not lock config file <file>: No such file or
/// directory`.
fn store_key(
    target: &Path,
    key: &str,
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    multi_replace: bool,
) -> std::result::Result<(), crate::config_store::StoreError> {
    crate::config_store::set_multivar_in_file(
        target,
        key,
        key,
        key.rfind('.').expect("the key has a section"),
        value,
        pattern,
        None,
        multi_replace,
    )
}

/// The `error:` line `config.c` prints for a store failure before the caller's
/// own `fatal:`. `CONFIG_NOTHING_SET` has none — it is not a file problem.
fn report_store_error(err: &crate::config_store::StoreError, path: &Path) {
    use crate::config_store::StoreError;
    match err {
        StoreError::Io(io) => eprintln!("error: could not lock config file {}: {}", path.display(), errno_text(io)),
        StoreError::InvalidFile => eprintln!("error: invalid config file"),
        StoreError::InvalidPattern(pattern) => eprintln!("error: invalid pattern: {pattern}"),
        StoreError::NothingSet => {}
    }
}

/// git's `die(_("unable to {add,unset} '%s' value of '%s'"), key, maintpath)`,
/// preceded by whatever `config.c` already had to say about the file itself.
fn store_failure(err: crate::config_store::StoreError, path: &Path, verb: &str, maintpath: &BString) -> ExitCode {
    report_store_error(&err, path);
    eprintln!(
        "fatal: {verb} '{REPO_KEY}' value of '{}'",
        maintpath.to_str_lossy()
    );
    ExitCode::from(128)
}

/// `git maintenance unregister [--config-file <path>] [-f|--force]`.
///
/// Removes every `maintenance.repo` entry equal to the repository's realpath
/// from the target config, dropping the `[maintenance]` section once it holds
/// nothing else. Prints nothing and exits 0. Without `--force`, a repository
/// that is not listed produces git's `fatal:` line on stderr and exit 128.
fn unregister_sub(args: &[String]) -> Result<ExitCode> {
    let (config_file, force) = match parse_config_file_opts(args, UNREGISTER_USAGE, true)? {
        Parsed::Error(code) => return Ok(code),
        Parsed::Ok { config_file, force } => (config_file, force),
    };

    let repo = crate::setup::discover()?;
    let maintpath = maintpath(&repo)?;

    // Unlike `register`, this lookup *does* honour `--config-file`: git builds a
    // config set out of that one file and asks it instead of the repository
    // (builtin/gc.c:2190-2196). Without the flag it is the merged configuration,
    // which is not the file the removal then targets — the two can disagree, and
    // the `CONFIG_NOTHING_SET` branch below is what that disagreement produces.
    let listed = match &config_file {
        Some(path) => repo_registry_in_file(path)?,
        None => repo_registry(&repo),
    };
    let found =
        registered_paths(&listed).is_some_and(|paths| paths.iter().any(|value| value == &maintpath));

    let target = match config_file {
        Some(path) => path,
        None => global_config_path()?,
    };

    if !found {
        if force {
            return Ok(ExitCode::SUCCESS);
        }
        eprintln!(
            "fatal: repository '{}' is not registered",
            maintpath.to_str_lossy()
        );
        return Ok(ExitCode::from(128));
    }

    // `CONFIG_FLAGS_MULTI_REPLACE | CONFIG_FLAGS_FIXED_VALUE` with a NULL value
    // (builtin/gc.c:2215-2217): remove every entry whose value is literally this
    // path.
    let Err(err) = store_repo_key(
        &target,
        None,
        ValuePattern::Fixed(maintpath.to_str().expect("maintpath is UTF-8")),
        true,
    ) else {
        return Ok(ExitCode::SUCCESS);
    };

    // `if (rc && (!force || rc == CONFIG_NOTHING_SET))` — `--force` swallows a
    // file that could not be locked, but *not* `CONFIG_NOTHING_SET`: the lookup
    // above found the repository somewhere the write cannot reach it, and saying
    // nothing would claim an unregistration that did not happen.
    if force && !matches!(err, crate::config_store::StoreError::NothingSet) {
        return Ok(ExitCode::SUCCESS);
    }
    Ok(store_failure(err, &target, "unable to unset", &maintpath))
}

/// Outcome of parsing the option set shared by `register` and `unregister`.
enum Parsed {
    Ok {
        config_file: Option<PathBuf>,
        force: bool,
    },
    Error(ExitCode),
}

/// Parse `--config-file <path>`/`--config-file=<path>`/`--no-config-file`, plus
/// `-f`/`--force`/`--no-force` when `with_force` is set, reporting usage errors
/// the way git's parse-options does.
fn parse_config_file_opts(args: &[String], usage: &str, with_force: bool) -> Result<Parsed> {
    let mut config_file: Option<PathBuf> = None;
    let mut force = false;
    let mut end_of_opts = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_opts {
            return Ok(Parsed::Error(usage_error(usage, None)));
        }
        match a {
            // `--help-all` joins `-h`: parse_options_step() tests that name with
            // a `strcmp()` of its own ahead of parse_long_opt(), so it never
            // abbreviates and never takes an `=<value>`, and it renders
            // `USAGE_FULL` — the same block, this table having no
            // `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => {
                return Ok(Parsed::Error(super::show_usage(&usage)));
            }
            "--" => end_of_opts = true,
            "--no-config-file" => config_file = None,
            "--config-file" => {
                let Some(value) = args.get(i + 1) else {
                    return Ok(Parsed::Error(bare_error(
                        "option `config-file' requires a value",
                    )));
                };
                config_file = Some(PathBuf::from(value));
                i += 1;
            }
            _ if a.starts_with("--config-file=") => {
                config_file = Some(PathBuf::from(&a["--config-file=".len()..]));
            }
            "-f" | "--force" if with_force => force = true,
            "--no-force" if with_force => force = false,
            _ => match option_name(a) {
                Some(msg) => return Ok(Parsed::Error(usage_error(usage, Some(&msg)))),
                None => return Ok(Parsed::Error(usage_error(usage, None))),
            },
        }
        i += 1;
    }
    Ok(Parsed::Ok { config_file, force })
}

/// The path git records in `maintenance.repo`: the worktree root if there is
/// one, else the git directory, with symlinks resolved (git's `strbuf_realpath`).
fn maintpath(repo: &gix::Repository) -> Result<BString> {
    let base = repo.workdir().unwrap_or_else(|| repo.path());
    let real = std::fs::canonicalize(base)?;
    let Some(text) = real.to_str() else {
        crate::git_fatal!("repository path is not valid UTF-8: {real:?}");
    };
    Ok(BString::from(text))
}

/// git's `git_global_config()`: `$GIT_CONFIG_GLOBAL` wins outright; otherwise
/// `~/.gitconfig`, except that the XDG file is preferred when it exists and
/// `~/.gitconfig` does not.
pub(crate) fn global_config_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".config")))
        .map(|dir| dir.join("git").join("config"));

    match home {
        Some(home) => {
            let user = home.join(".gitconfig");
            if !user.exists() {
                if let Some(xdg) = xdg.filter(|path| path.exists()) {
                    return Ok(xdg);
                }
            }
            Ok(user)
        }
        None => xdg.ok_or_else(|| anyhow::anyhow!("$HOME is not set")),
    }
}

/// Parse `path` as a config file, or start from an empty one when it is absent
/// (git creates the file on first write). Includes are deliberately not
/// followed: entries must land in, and be removed from, this file alone.
fn load_config(path: &Path) -> Result<gix::config::File> {
    if path.exists() {
        Ok(gix::config::File::from_path_no_includes(
            path.to_owned(),
            gix::config::Source::User,
        )?)
    } else {
        Ok(gix::config::File::default())
    }
}

/// `strerror(errno)`, which is what git's `error_errno()` appends.
fn errno_text(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }
            .to_string_lossy()
            .into_owned(),
        None => e.to_string(),
    }
}

#[cfg(test)]
mod task_option_tests {
    use super::take_task;

    fn err(typed: &mut Vec<String>, value: &str) -> bool {
        take_task(typed, value).is_err()
    }

    /// `task_option_parse()` refuses a second `--task=` naming a task already
    /// selected. This was silently collapsed here — the port ran the task once and
    /// said nothing where stock git 2.55.0 stops at 129:
    ///
    /// ```text
    /// $ git maintenance run --task=gc --task=gc
    /// error: task 'gc' cannot be selected multiple times
    /// ```
    #[test]
    fn a_repeated_task_is_refused_rather_than_collapsed() {
        let mut typed = Vec::new();
        assert_eq!(take_task(&mut typed, "gc"), Ok("gc"));
        assert!(err(&mut typed, "gc"));
        // The refused argument is not recorded, so the list still holds one entry.
        assert_eq!(typed, vec!["gc".to_string()]);
        // An unrelated task in between changes nothing about the repeat.
        let mut typed = Vec::new();
        assert!(take_task(&mut typed, "gc").is_ok());
        assert!(take_task(&mut typed, "pack-refs").is_ok());
        assert!(err(&mut typed, "gc"));
    }

    /// git looks the name up with `strcasecmp` but tests for a repeat with an exact
    /// string compare against the arguments as typed, so `--task=GC` selects `gc`
    /// and `--task=GC --task=gc` is accepted. Stock git 2.55.0 exits 0 for both.
    /// Collapsing the two tests onto one spelling breaks it either way: a
    /// case-sensitive lookup rejects `--task=GC` as invalid, a case-insensitive
    /// repeat test refuses a pair git runs.
    #[test]
    fn the_lookup_ignores_case_while_the_repeat_test_does_not() {
        let mut typed = Vec::new();
        assert_eq!(take_task(&mut typed, "GC"), Ok("gc"));
        assert_eq!(take_task(&mut typed, "gc"), Ok("gc"));
        assert_eq!(take_task(&mut typed, "Pack-Refs"), Ok("pack-refs"));
    }

    /// Validity is decided before the repeat, so a name git does not have reports as
    /// invalid even when it is also a duplicate — and an invalid name later in the
    /// line reports even though an earlier valid one was accepted, because the
    /// callback runs at the position the argument appears.
    #[test]
    fn an_invalid_name_is_reported_ahead_of_a_repeat() {
        let mut typed = Vec::new();
        assert!(err(&mut typed, "zzbogus"));
        assert!(err(&mut typed, "zzbogus"));
        assert!(typed.is_empty());
        let mut typed = Vec::new();
        assert!(take_task(&mut typed, "gc").is_ok());
        assert!(err(&mut typed, "zzbogus"));
    }
}

/// A `git` child as `run_command()` starts one with `git_cmd = 1` and `cp->dir`
/// left NULL: in the directory setup left this process standing in, with the
/// `GIT_DIR` / `GIT_WORK_TREE` setup exported ([`crate::setup::export_to_child`]).
/// Outside that model the child starts at the top of the work tree, and a relative
/// `GIT_DIR` this process was handed is made absolute so it still names the
/// repository from there.
pub(super) fn git_child(repo: &gix::Repository, exe: PathBuf) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.current_dir(repo.workdir().unwrap_or_else(|| repo.git_dir()));
    let setup = crate::setup::after_setup(repo);
    crate::setup::export_to_child(repo, setup.as_ref(), &mut cmd);
    if setup.is_none() && std::env::var_os("GIT_DIR").is_some_and(|d| Path::new(&d).is_relative()) {
        cmd.env("GIT_DIR", std::path::absolute(repo.git_dir()).unwrap_or_else(|_| repo.git_dir().to_path_buf()));
    }
    cmd
}
