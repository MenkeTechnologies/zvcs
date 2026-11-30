//! `git hook` — list and run the hooks configured for a hook event.
//!
//! This command needs no object-database substrate: it is a config reader plus a
//! process spawner, so it ports onto gitoxide cleanly. Hooks come from two
//! places, and git runs them in this order: every `hook.<friendly-name>.command`
//! whose `hook.<friendly-name>.event` names the queried event (in config parse
//! order), then the traditional `<hooks-dir>/<event>` script last.
//!
//! Covered, byte-identically with stock git:
//!   * `git hook list [--allow-unknown-hook-name] [-z] [--show-scope] <event>` —
//!     including the `disabled` / `event-disabled` markers, the literal
//!     `hook from hookdir` line, the `warning: no hooks found ...` + exit 1 path,
//!     and the `--show-scope` scope names (`system`/`global`/`local`/
//!     `worktree`/`command`).
//!   * `git hook run [--allow-unknown-hook-name] [--ignore-missing]
//!     [--to-stdin=<path>] [-j|--jobs <n>] <event> [-- <hook-args>]` — serial
//!     execution, git's `prepare_shell_cmd` argv construction, hook stdout
//!     redirected to stderr, the top of the work tree as every hook's working
//!     directory (git's own, since `setup_git_directory()` has `chdir`'d there
//!     and `run_hooks_opt()` leaves `cp->dir` NULL), and the bitwise-OR of every
//!     hook's exit status as the command's own exit code.
//!   * Config semantics: last-`command`-wins, `event` accumulation with an empty
//!     value resetting the list, a repeated event moving the hook to the end of
//!     the order, `hook.<name>.enabled`, `hook.<event>.enabled` (which does not
//!     suppress the hookdir hook), `core.hooksPath`, and the
//!     `advice.ignoredHook` hint for a non-executable hookdir script.
//!   * The known-hook-event check, the friendly-name/event collision fatals, and
//!     the usage/exit-129 paths for a missing or unknown subcommand.
//!   * A hook that never starts: `error: cannot run <cmd>: <strerror>` when the
//!     program word is slash-free and nothing on `PATH` answers, else
//!     `fatal: cannot exec '<cmd>': <strerror>`, with 1 ORed into the exit code
//!     and the remaining hooks abandoned (see [`report_start_failure`]).
//!
//! Not covered — rejected with a precise message rather than diverging silently:
//! parallel execution (`-j`/`--jobs`/`hook.jobs`/`hook.<event>.jobs` greater
//! than one when it would actually engage), because matching git's
//! `run_processes_parallel` output de-interleaving is not reproduced here.
//!
//! The hookdir lookup itself — and with it the `advice.ignoredHook` hint and the
//! path git names in it — lives in [`crate::hooks`], so `git hook` and the hooks
//! `git commit`/`git merge`/`git push` fire resolve identically.

use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use gix::bstr::{BString, ByteSlice};

/// Hook events git recognises, i.e. the ones accepted without
/// `--allow-unknown-hook-name`. Mirrors githooks(5).
const KNOWN_EVENTS: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "post-index-change",
];

/// Events git always runs serially because their hooks share mutable state, so
/// `-j`/`hook.jobs` never applies to them.
const ALWAYS_SERIAL: &[&str] = &[
    "applypatch-msg",
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-checkout",
    "push-to-checkout",
];

const USAGE_RUN: &str = "usage: git hook run [--allow-unknown-hook-name] [--ignore-missing] [--to-stdin=<path>] [(-j|--jobs) <n>]\n       <hook-name> [-- <hook-args>]\n";
const USAGE_LIST_ALT: &str =
    "   or: git hook list [--allow-unknown-hook-name] [-z] [--show-scope] <hook-name>\n";
const OPTS_RUN: &str = "\n    --[no-]allow-unknown-hook-name\n                          allow running a hook with a non-native hook name\n    --[no-]ignore-missing silently ignore missing requested <hook-name>\n    --[no-]to-stdin <path>\n                          file to read into hooks' stdin\n    -j, --[no-]jobs <n>   run up to <n> hooks simultaneously (-1 for CPU count)\n\n";
const USAGE_LIST: &str =
    "usage: git hook list [--allow-unknown-hook-name] [-z] [--show-scope] <hook-name>\n";
const OPTS_LIST: &str = "\n    -z                    use NUL as line terminator\n    --[no-]show-scope     show the config scope that defined each hook\n    --[no-]allow-unknown-hook-name\n                          allow running a hook with a non-native hook name\n\n";

/// `git hook` — dispatch to the `run` or `list` subcommand.
///
/// A missing or unrecognised subcommand prints git's combined usage on stderr
/// and exits 129, exactly as parse-options does.
pub fn hook(args: &[String]) -> Result<ExitCode> {
    // Tolerate the subcommand name being present at index 0 so both calling
    // conventions of the dispatcher behave the same.
    let args = match args.first() {
        Some(a) if a == "hook" => &args[1..],
        _ => args,
    };

    match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("list") => list(&args[1..]),
        // `cmd_hook`'s own `parse_options(..., PARSE_OPT_SUBCOMMAND_OPTIONAL)`
        // answers `-h` before it looks for a subcommand: the two usage lines on
        // stdout, exit 0. Its option table is empty, so no option list follows
        // — only the blank line `usage_with_options_internal()` always ends on.
        // `--help-all` is the same answer: parse_options_step() tests it with a
        // `strcmp()` of its own ahead of parse_long_opt() and renders
        // `USAGE_FULL`, which is this same block because the (empty) option table
        // has no `PARSE_OPT_HIDDEN` entry. The compare is exact, so `--help-a`
        // and `--help-all=x` stay unknown-subcommand reports.
        Some("-h" | "--help-all") => {
            Ok(super::show_usage(&format!("{USAGE_RUN}{USAGE_LIST_ALT}\n")))
        }
        None => {
            eprint!("error: need a subcommand\n{USAGE_RUN}{USAGE_LIST_ALT}\n");
            Ok(ExitCode::from(129))
        }
        // A dashed word is not a candidate sub-command: `cmd_hook`'s table is
        // `OPT_SUBCOMMAND`s only, so `parse_options_step()` hands it to
        // `parse_long_opt()`, finds nothing, and reports `PARSE_OPT_UNKNOWN` —
        // the option (named as typed, `=<value>` and all) or the switch, then
        // the block, both on stderr at 129.
        // `parse_options_step()` consumes a lone `--` before any table lookup
        // (parse-options.c: `if (!arg[2]) { ... ctx->argc--; ctx->argv++;
        // break; }`), so it is not a dashed word here — what is left has no
        // sub-command in it, which is the refusal above.
        Some("--") => {
            eprint!("error: need a subcommand\n{USAGE_RUN}{USAGE_LIST_ALT}\n");
            Ok(ExitCode::from(129))
        }
        Some(other) if other.len() > 1 && other.starts_with('-') => Ok(super::unknown_option(
            other,
            &format!("{USAGE_RUN}{USAGE_LIST_ALT}\n"),
        )),
        Some(other) => {
            eprint!("error: unknown subcommand: `{other}'\n{USAGE_RUN}{USAGE_LIST_ALT}\n");
            Ok(ExitCode::from(129))
        }
    }
}

/// One `hook.<name>.event = <event>` occurrence that survived config parsing.
///
/// The vector of these is the run order: a later occurrence of the same
/// (name, event) pair replaces the earlier one, moving the hook to the end.
struct Registration {
    name: String,
    event: String,
    /// `--show-scope` label of the config file the winning occurrence came from.
    scope: &'static str,
}

/// The non-`event` settings of one `hook.<friendly-name>` section, merged across
/// every config file with last-value-wins.
#[derive(Default)]
struct HookCfg {
    command: Option<BString>,
    enabled: Option<bool>,
    parallel: Option<bool>,
    /// Whether any `event` key at all was seen, which is what makes a
    /// friendly-name colliding with a known event name a fatal error.
    has_event_key: bool,
}

/// Everything `run`/`list` need after the config has been parsed and validated.
struct Config {
    regs: Vec<Registration>,
    hooks: BTreeMap<String, HookCfg>,
}

/// `git hook list <event>` — print the hooks that would fire for `<event>`.
///
/// Exits 1 with a warning when the resulting list is empty; note that hooks
/// present but disabled still count as found and are printed with their marker.
fn list(args: &[String]) -> Result<ExitCode> {
    let mut nul = false;
    let mut show_scope = false;
    let mut allow_unknown = false;
    let mut event: Option<String> = None;

    for a in args {
        match a.as_str() {
            // `cmd_hook_list()`'s own `parse_options()` owns `-h` once `list` has
            // been named — the sub-command's block on stdout at exit 0, never
            // `cmd_hook`'s. `--help-all` renders `USAGE_FULL`, which is this same
            // block: `list`'s table carries no `PARSE_OPT_HIDDEN` entry.
            s if super::asks_for_help(s, "z") => {
                return Ok(super::show_usage(&format!("{USAGE_LIST}{OPTS_LIST}")))
            }
            "-z" => nul = true,
            "--show-scope" => show_scope = true,
            "--no-show-scope" => show_scope = false,
            "--allow-unknown-hook-name" => allow_unknown = true,
            "--no-allow-unknown-hook-name" => allow_unknown = false,
            "--end-of-options" => {}
            s if s.starts_with('-') && s.len() > 1 => {
                return Ok(super::unknown_option(s, &format!("{USAGE_LIST}{OPTS_LIST}")));
            }
            s => {
                if event.is_some() {
                    crate::git_fatal!("unexpected extra argument {s:?}");
                }
                event = Some(s.to_string());
            }
        }
    }

    let Some(event) = event else {
        eprint!("fatal: you must specify a hook event name to list\n\n{USAGE_LIST}{OPTS_LIST}");
        return Ok(ExitCode::from(129));
    };
    if let Some(code) = reject_unknown_event(&event, allow_unknown) {
        return Ok(code);
    }

    let repo = gentle_repo();
    let cfg = match with_config(repo.as_ref(), parse_config)? {
        Ok(cfg) => cfg,
        Err(code) => return Ok(code),
    };
    let event_disabled = event_disabled(&cfg, &event);

    let term = if nul { '\0' } else { '\n' };
    let mut out = String::new();
    let mut found = false;

    for reg in cfg.regs.iter().filter(|r| r.event == event) {
        found = true;
        if show_scope {
            out.push_str(reg.scope);
            out.push('\t');
        }
        if event_disabled {
            out.push_str("event-disabled\t");
        } else if cfg.hooks.get(&reg.name).and_then(|h| h.enabled) == Some(false) {
            out.push_str("disabled\t");
        }
        out.push_str(&reg.name);
        out.push(term);
    }

    if hookdir_hook(repo.as_ref(), &event)?.is_some() {
        found = true;
        out.push_str("hook from hookdir");
        out.push(term);
    }

    if !found {
        eprintln!("warning: no hooks found for event '{event}'");
        return Ok(ExitCode::from(1));
    }
    print!("{out}");
    std::io::stdout().flush()?;
    Ok(ExitCode::SUCCESS)
}

/// `git hook run <event> [-- <args>]` — execute the hooks for `<event>`.
///
/// Every hook's stdout is redirected to stderr (as git does), so this command
/// writes nothing to its own stdout. The exit code is the bitwise OR of the
/// individual hook exit codes, matching git's accumulation.
fn run(args: &[String]) -> Result<ExitCode> {
    let mut allow_unknown = false;
    let mut ignore_missing = false;
    let mut to_stdin: Option<String> = None;
    let mut jobs_flag: Option<i64> = None;
    let mut event: Option<String> = None;
    let mut extra_positional = false;
    let mut hook_args: Vec<String> = Vec::new();

    let mut i = 0;
    let mut end_of_options = false;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_options {
            hook_args.push(a.to_string());
            i += 1;
            continue;
        }
        // `-h` and `--help-all` belong to `cmd_hook_run()`'s own parse_options()
        // once `run` has been named, so they print *its* block rather than
        // `cmd_hook`'s two-line synopsis. Both are tested against the argument
        // as typed and ahead of the `=<value>` split below: `--help-all` reaches
        // the renderer through a `strcmp()` in `parse_options_step()`, so
        // `--help-all=x` is an unknown option, not a request for help. Neither is
        // seen past `--`/`--end-of-options`, which the branch above already
        // diverted into `hook_args`.
        if super::asks_for_help(a, "") {
            return Ok(super::show_usage(&format!("{USAGE_RUN}{OPTS_RUN}")));
        }
        // Pull `--opt=<v>`, or consume the following argument for `--opt <v>`.
        let next = |i: &mut usize, inline: Option<&str>, name: &str| -> Result<String> {
            match inline {
                Some(v) => Ok(v.to_string()),
                None => {
                    *i += 1;
                    match args.get(*i) {
                        Some(v) => Ok(v.clone()),
                        None => bail!("option `{name}` requires a value"),
                    }
                }
            }
        };
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v)),
            _ => (a, None),
        };

        match name {
            "--" => end_of_options = true,
            "--end-of-options" => end_of_options = true,
            "--allow-unknown-hook-name" => allow_unknown = true,
            "--no-allow-unknown-hook-name" => allow_unknown = false,
            "--ignore-missing" => ignore_missing = true,
            "--no-ignore-missing" => ignore_missing = false,
            "--to-stdin" => to_stdin = Some(next(&mut i, inline, "--to-stdin")?),
            "--no-to-stdin" => to_stdin = None,
            "--jobs" => jobs_flag = Some(parse_jobs(&next(&mut i, inline, "--jobs")?)?),
            "-j" => jobs_flag = Some(parse_jobs(&next(&mut i, None, "-j")?)?),
            s if s.starts_with("-j") && s.len() > 2 => jobs_flag = Some(parse_jobs(&s[2..])?),
            // Named as typed, `=<value>` and all — `parse_options_step()` reports
            // `ctx->argv[0] + 2`, which still carries whatever followed the `=`.
            // `a` rather than `s` for exactly that reason: `s` is the name half of
            // the split above.
            s if s.starts_with('-') && s.len() > 1 => {
                return Ok(super::unknown_option(a, &format!("{USAGE_RUN}{OPTS_RUN}")));
            }
            s => {
                // A second positional is not an error until the whole argv has been
                // parsed: `cmd_hook_run()` checks `argv[1]` for `--` only after
                // `parse_options()`, so an unknown option later on still wins.
                if event.is_some() {
                    extra_positional = true;
                } else {
                    event = Some(s.to_string());
                }
            }
        }
        i += 1;
    }

    let event = match event {
        Some(event) if !extra_positional => event,
        _ => {
            eprint!("{USAGE_RUN}{OPTS_RUN}");
            return Ok(ExitCode::from(129));
        }
    };
    // `repo_config(repo, git_default_config, NULL)` (builtin/hook.c:171) comes after the
    // option parse and the missing-event usage error, and ahead of the unknown-event check.
    let repo = gentle_repo();
    crate::default_config::validate_values(crate::config::walk_config_gently(repo.as_ref()))
        .map_err(crate::default_config::Rejection::into_error)?;
    if let Some(code) = reject_unknown_event(&event, allow_unknown) {
        return Ok(code);
    }

    let cfg = match with_config(repo.as_ref(), parse_config)? {
        Ok(cfg) => cfg,
        Err(code) => return Ok(code),
    };
    let event_disabled = event_disabled(&cfg, &event);
    let hookdir = hookdir_hook(repo.as_ref(), &event)?;

    // "Found" ignores the enabled flags: git only reports a missing hook when
    // nothing is configured for the event and no hookdir script exists.
    let registered: Vec<&Registration> = cfg.regs.iter().filter(|r| r.event == event).collect();
    if registered.is_empty() && hookdir.is_none() {
        if ignore_missing {
            return Ok(ExitCode::SUCCESS);
        }
        eprintln!("error: cannot find a hook named {event}");
        return Ok(ExitCode::from(1));
    }

    // The command lines to execute, in order, hookdir script last.
    let mut commands: Vec<BString> = Vec::new();
    if !event_disabled {
        for reg in &registered {
            let Some(h) = cfg.hooks.get(&reg.name) else {
                continue;
            };
            if h.enabled == Some(false) {
                continue;
            }
            if let Some(cmd) = &h.command {
                commands.push(cmd.clone());
            }
        }
    }
    let configured_count = commands.len();
    if let Some(path) = &hookdir {
        commands.push(gix::path::into_bstr(path.as_path()).into_owned());
    }

    // Parallelism is only rejected when it would actually engage, so a repo that
    // merely sets `hook.jobs` still runs its serial hooks normally.
    let jobs = with_config(repo.as_ref(), |file| effective_jobs(file, &event, jobs_flag))?;
    let all_parallel = registered
        .iter()
        .filter_map(|r| cfg.hooks.get(&r.name))
        .all(|h| h.parallel == Some(true));
    let engages = commands.len() > 1
        && jobs > 1
        && !ALWAYS_SERIAL.contains(&event.as_str())
        && (jobs_flag.is_some() || configured_count == 0 || all_parallel);
    if engages {
        bail!(
            "unsupported flag \"--jobs\" (parallel hook execution is not ported; \
             ported: serial execution with -j1)"
        );
    }

    // Hooks inherit stderr, and their stdout is pointed at it too.
    let stderr = stderr_dup()?;
    // `pick_next_hook()` leaves `cp->dir` at `options->dir`, which `git hook run`
    // never sets (`builtin/hook.c:24` takes `RUN_HOOKS_OPT_INIT`, whose `dir` is
    // NULL — hook.h:37-40), so the child simply inherits git's own current
    // directory. That directory is the top of the work tree, not wherever the
    // user typed the command: `setup_git_directory()` has already `chdir`'d
    // there and handed the builtin a `prefix` instead. zvcs stays where it was
    // invoked, so the child's cwd has to be moved there explicitly — otherwise
    // `git hook run pre-commit` from `sub/` writes the hook's output into `sub/`
    // while git writes it into the work tree root.
    // Outside a repository `setup_git_directory_gently()` never moved, so the
    // hook runs where the command was typed.
    let setup = repo.as_ref().and_then(crate::setup::after_setup);
    let workdir = match (&repo, &setup) {
        (Some(_), Some(s)) => s.cwd.clone(),
        (Some(repo), None) => crate::hooks::absolutize(repo.workdir().unwrap_or_else(|| repo.git_dir())),
        (None, _) => std::env::current_dir()?,
    };
    let mut rc: i32 = 0;
    for (idx, cmd) in commands.iter().enumerate() {
        // `pick_next_hook` (hook.c:611-622) runs the two kinds differently: a
        // `HOOK_CONFIGURED` command is a config one-liner and gets
        // `cp->use_shell = true`, while a `HOOK_TRADITIONAL` hook is a *path* and
        // is pushed as argv[0] with no shell — so a hooks directory whose name
        // contains a space still runs. `commands` is built configured-first with
        // the hookdir script appended last, so the index tells them apart.
        let traditional = idx >= configured_count;
        let stdin = match &to_stdin {
            Some(path) => match std::fs::File::open(path) {
                Ok(f) => Stdio::from(f),
                Err(e) => {
                    eprintln!(
                        "fatal: could not open '{path}' for reading: {}",
                        errno_str(&e)
                    );
                    return Ok(ExitCode::from(128));
                }
            },
            None => Stdio::null(),
        };
        let mut child = if traditional {
            // The path `find_hook()` returns is `$GIT_DIR/hooks/<event>`, which
            // git may spell relative (`.git/hooks/pre-commit`) because it means
            // the same thing before and after the spawn — git is already at the
            // work tree root. zvcs discovered the repository from a subdirectory,
            // so the same file reaches it as `../.git/hooks/pre-commit`; handing
            // that to a child whose cwd is being moved to the root would exec one
            // directory too high. Absolutize first, as `crate::hooks::run_with_env`
            // already does for every other hook site.
            let path = crate::hooks::absolutize(std::path::Path::new(
                std::ffi::OsStr::from_bytes(cmd),
            ));
            // ...and then exec it under git's spelling where that names the same
            // file from the hook's directory, since that is the hook's `$0`.
            let program = match &repo {
                Some(repo) => crate::hooks::exec_name(repo, &event, &path, &workdir),
                None => path,
            };
            let mut c = Command::new(program);
            c.args(&hook_args);
            c
        } else {
            shell_command(cmd, &hook_args)
        };
        // `GIT_PREFIX`, which `setup_git_directory_gently()` exports for every child
        // (setup.c:2069-2076), and whatever `GIT_DIR` setup left exported.
        if let Some(repo) = &repo {
            crate::hooks::export_setup(repo, setup.as_ref(), &workdir, &mut child);
        }
        child
            .current_dir(&workdir)
            .stdin(stdin)
            .stdout(Stdio::from(stderr.try_clone()?))
            .stderr(Stdio::inherit());
        let status = match child.status() {
            Ok(status) => status,
            Err(e) => {
                report_start_failure(cmd, traditional, &e);
                // `notify_start_failure()` (hook.c:638-647) ORs 1 into the result
                // and returns 1; `pp_start_one()` turns that into
                // `pp->shutdown = 1` (run-command.c:1679-1680), so no later hook
                // is started and the hookdir script queued behind a broken
                // configured command never runs.
                rc |= 1;
                break;
            }
        };
        // A signal-terminated hook has no exit code; git surfaces its failure as
        // a non-zero status, so saturate rather than treat it as success.
        rc |= status.code().unwrap_or(255);
    }

    Ok(ExitCode::from((rc & 0xff) as u8))
}

/// The `HOOK_CONFIGURED` half of `list_hooks()` for the hooks git itself runs
/// (`list_hooks_add_configured()`, hook.c:482-534), filtered as `pick_next_hook()`
/// filters it (hook.c:590-594): the command of every `hook.<friendly-name>.event`
/// naming `event`, in config order, that is neither `hook.<friendly-name>.enabled
/// = false` nor under a `hook.<event>.enabled = false` — which is also what
/// `hook_exists()` counts (hook.c:555-571).
///
/// `get_hook_config_cache()` builds the map once per repository and keeps it in
/// `r->hook_config_cache` (hook.c:453-477), so `build_hook_config_map()`'s
/// warnings are printed once per process and its `die()`s happen on the first
/// lookup; the cache here is keyed by the git directory for the same reason.
pub(crate) fn configured_commands(repo: &gix::Repository, event: &str) -> Result<Vec<BString>> {
    use std::rc::Rc;
    let key = repo.git_dir().to_owned();
    let cached = CACHE.with(|c| c.borrow().get(&key).cloned());
    let cfg = match cached {
        Some(cfg) => cfg,
        None => {
            let cfg = match parse_config(repo.config_snapshot().plumbing())? {
                Ok(cfg) => Rc::new(cfg),
                // `die()` (hook.c:201-205, :413-416): the message is out, and the
                // process ends at 128 with its lock files rolled back.
                Err(_) => {
                    gix::tempfile::registry::cleanup_tempfiles();
                    std::process::exit(128);
                }
            };
            CACHE.with(|c| c.borrow_mut().insert(key, cfg.clone()));
            cfg
        }
    };
    if event_disabled(&cfg, event) {
        return Ok(Vec::new());
    }
    Ok(cfg
        .regs
        .iter()
        .filter(|r| r.event == event)
        .filter_map(|r| cfg.hooks.get(&r.name))
        .filter(|h| h.enabled != Some(false))
        .filter_map(|h| h.command.clone())
        .collect())
}

thread_local! {
    /// `r->hook_config_cache` (hook.c:453-477), by git directory.
    static CACHE: std::cell::RefCell<std::collections::HashMap<PathBuf, std::rc::Rc<Config>>> =
        Default::default();
}

/// Run `f` with an empty [`configured_commands`] cache, as a child process starts,
/// and put the caller's back afterwards.
pub(crate) fn with_fresh_config_cache<T>(f: impl FnOnce() -> T) -> T {
    let parent = CACHE.with(|c| std::mem::take(&mut *c.borrow_mut()));
    let out = f();
    CACHE.with(|c| *c.borrow_mut() = parent);
    out
}

/// Reject a hook event git does not know, unless `--allow-unknown-hook-name`.
fn reject_unknown_event(event: &str, allow_unknown: bool) -> Option<ExitCode> {
    if allow_unknown || KNOWN_EVENTS.contains(&event) {
        return None;
    }
    eprintln!(
        "error: unknown hook event '{event}';\nuse --allow-unknown-hook-name to allow non-native hook names"
    );
    Some(ExitCode::from(1))
}

/// Walk the merged config in parse order and build the hook registry.
///
/// Returns `Err(code)` (never an `anyhow` error) for git's own fatal config
/// diagnostics, which print their message and exit 128.
fn parse_config(file: &gix::config::File) -> Result<std::result::Result<Config, ExitCode>> {

    let mut regs: Vec<Registration> = Vec::new();
    let mut hooks: BTreeMap<String, HookCfg> = BTreeMap::new();
    // Registration order is per-section; remember first sight of each name so
    // the diagnostics below are reported in config order, as git does.
    let mut seen: Vec<String> = Vec::new();

    for section in file.sections() {
        if !section.header().name().eq_ignore_ascii_case(b"hook") {
            continue;
        }
        let Some(sub) = section.header().subsection_name() else {
            continue;
        };
        let name = sub.to_str_lossy().into_owned();
        let scope = scope_name(section.meta().source);

        let entry = hooks.entry(name.clone()).or_default();
        if !seen.contains(&name) {
            seen.push(name.clone());
        }
        if let Some(v) = section.value("command") {
            entry.command = Some(v);
        }
        // A valueless key (`enabled` with no `= ...`) is git's implicit `true`.
        match section.value_implicit("enabled") {
            Some(Some(v)) => entry.enabled = Some(parse_bool(&v, &format!("hook.{name}.enabled"))?),
            Some(None) => entry.enabled = Some(true),
            None => {}
        }
        match section.value_implicit("parallel") {
            Some(Some(v)) => {
                entry.parallel = Some(parse_bool(&v, &format!("hook.{name}.parallel"))?)
            }
            Some(None) => entry.parallel = Some(true),
            None => {}
        }

        for value in section.values("event") {
            entry.has_event_key = true;
            if value.is_empty() {
                // An empty value clears every event previously set for this hook.
                regs.retain(|r| r.name != name);
                continue;
            }
            let event = value.to_str_lossy().into_owned();
            regs.retain(|r| !(r.name == name && r.event == event));
            regs.push(Registration {
                name: name.clone(),
                event,
                scope,
            });
        }
    }

    for name in &seen {
        let h = &hooks[name];
        if !h.has_event_key {
            continue;
        }
        if KNOWN_EVENTS.contains(&name.as_str()) {
            eprintln!(
                "fatal: hook friendly-name '{name}' collides with a known event name; please choose a different friendly-name"
            );
            return Ok(Err(ExitCode::from(128)));
        }
        if h.command.is_none() && regs.iter().any(|r| &r.name == name) {
            eprintln!(
                "fatal: 'hook.{name}.command' must be configured or 'hook.{name}.event' must be removed; aborting."
            );
            return Ok(Err(ExitCode::from(128)));
        }
        if regs.iter().any(|r| &r.name == name && &r.event == name) {
            eprintln!(
                "warning: hook friendly-name '{name}' is the same as its event; this may cause ambiguity with hook.{name}.enabled"
            );
        }
    }

    Ok(Ok(Config { regs, hooks }))
}

/// Whether `hook.<event>.enabled` turns the whole event off.
///
/// A friendly-name that shadows the event name claims the key for itself, so the
/// event-level switch is only consulted when no such hook is registered.
fn event_disabled(cfg: &Config, event: &str) -> bool {
    if cfg.regs.iter().any(|r| r.name == event) {
        return false;
    }
    cfg.hooks.get(event).and_then(|h| h.enabled) == Some(false)
}

/// The `--show-scope` label git prints for a config source.
fn scope_name(source: gix::config::Source) -> &'static str {
    use gix::config::Source::*;
    match source {
        GitInstallation | System => "system",
        Git | User => "global",
        Local => "local",
        Worktree => "worktree",
        Env | Cli | Api | EnvOverride => "command",
    }
}

/// git's boolean config syntax for an explicit value: `true`/`yes`/`on`/`1` are
/// true, `false`/`no`/`off`/`0`/empty are false. A valueless key is git's
/// implicit `true` and is resolved by the caller.
fn parse_bool(value: &[u8], key: &str) -> Result<bool> {
    let v = value.to_str_lossy();
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" | "" => Ok(false),
        _ => crate::git_fatal!("bad boolean config value '{v}' for '{key}'"),
    }
}

/// `-j`/`--jobs` value: a positive count, or `-1` for the CPU count.
fn parse_jobs(value: &str) -> Result<i64> {
    let n: i64 = value
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid job count `{value}`"))?;
    if n == 0 || n < -1 {
        crate::git_fatal!("invalid job count `{value}`");
    }
    Ok(n)
}

/// The job count actually in effect: the flag, else `hook.<event>.jobs`, else
/// `hook.jobs`, else 1. `-1` resolves to the available parallelism.
fn effective_jobs(snapshot: &gix::config::File, event: &str, flag: Option<i64>) -> Result<i64> {
    let n = match flag {
        Some(n) => n,
        None => {
            let key = format!("hook.{event}.jobs");
            let raw = snapshot
                .string(key.as_str())
                .or_else(|| snapshot.string("hook.jobs"));
            match raw {
                Some(v) => parse_jobs(&v.to_str_lossy())?,
                None => 1,
            }
        }
    };
    if n == -1 {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get() as i64)
            .unwrap_or(1);
        return Ok(cpus);
    }
    Ok(n)
}

/// Locate the traditional `<hooks-dir>/<event>` script — git's `find_hook()`,
/// shared with every other hook site in zvcs so the lookup rules and the
/// `advice.ignoredHook` hint cannot drift between them.
///
/// `find_hook()` (hook.c:32-33) answers NULL when there is no repository.
fn hookdir_hook(repo: Option<&gix::Repository>, event: &str) -> Result<Option<PathBuf>> {
    match repo {
        Some(repo) => crate::hooks::find(repo, event),
        None => Ok(None),
    }
}

/// Build the child process for one `HOOK_CONFIGURED` hook command — git's
/// `prepare_shell_cmd`, reached through `cp->use_shell = true` "to enable
/// oneliners" (hook.c:615). A hook command need not be valid UTF-8, so its bytes
/// go through unconverted.
fn shell_command(command: &[u8], args: &[String]) -> Command {
    crate::external::prepare_shell_cmd(std::ffi::OsStr::from_bytes(command), args)
}

/// git's two diagnostics for a hook that never got off the ground, chosen the way
/// `start_command()` chooses between them.
///
/// `prepare_cmd()` (run-command.c:435-444) PATH-resolves the program word itself
/// when it holds no directory separator, and returns -1 *before* the fork when
/// nothing on `PATH` answers — with `errno` forced to `ENOENT` (run-command.c:442).
/// `start_command()` reports that as `error: cannot run %s: %s`
/// (run-command.c:757-762), through the ordinary error routine.
///
/// Everything else fails inside the forked child, which posts its `errno` back up
/// the notify pipe; `child_err_spew()` prints it as `fatal: cannot exec '%s': %s`
/// (run-command.c:403-405) — `fatal:` rather than `error:` because line 384
/// installs the *die* message routine for the duration.
///
/// Both name `cmd->args.v[0]`: the command as configured, never the resolved path
/// and never the `SHELL_PATH` wrapper `prepare_shell_cmd()` may have put in front
/// of it.
pub(crate) fn report_start_failure(command: &[u8], traditional: bool, err: &std::io::Error) {
    eprint!("{}", start_failure_message(command, traditional, err));
}

/// The line [`report_start_failure`] prints, newline included, for a caller whose
/// stderr is elsewhere: receive-pack's hooks print it into the sideband that
/// `prepare_sideband_async()` put on `STDERR_FILENO` (builtin/receive-pack.c:549-567).
pub(crate) fn start_failure_message(command: &[u8], traditional: bool, err: &std::io::Error) -> String {
    let shown = String::from_utf8_lossy(command);
    if locate_in_path(program_word(command, traditional)).is_none() {
        // `errno = ENOENT` (run-command.c:442) regardless of why the scan came up
        // empty, so the text is that of ENOENT and not of the spawn's own error.
        let enoent = std::io::Error::from_raw_os_error(libc::ENOENT);
        format!("error: cannot run {shown}: {}\n", crate::external::strerror(&enoent))
    } else {
        format!("fatal: cannot exec '{shown}': {}\n", crate::external::strerror(err))
    }
}

/// `prepare_cmd()`'s `out->v[1]` — the word the `locate_in_PATH()` test at
/// run-command.c:435 is applied to.
///
/// A traditional hook is a path pushed as argv[0] with no shell (hook.c:611-622),
/// and a configured one-liner holding a shell metacharacter has already had
/// `SHELL_PATH` prepended by `prepare_shell_cmd()` (run-command.c:293-305), so in
/// both of those cases the word is not the command string.
fn program_word(command: &[u8], traditional: bool) -> &[u8] {
    if !traditional && crate::external::needs_shell(command) {
        crate::external::SHELL_PATH.as_bytes()
    } else {
        command
    }
}

/// Port of `locate_in_PATH()` (run-command.c:191-221).
///
/// A word holding a directory separator is not a `PATH` lookup at all — exec takes
/// it as written (run-command.c:429-434) — so it answers `Some` for itself and
/// leaves the outcome to the exec. Otherwise each `PATH` entry is tried in order,
/// an empty entry meaning the current directory per POSIX, and the first
/// [`is_executable`] hit wins.
fn locate_in_path(word: &[u8]) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(word));
    if word.contains(&b'/') {
        return Some(path.to_owned());
    }
    let var = std::env::var_os("PATH")?;
    if var.is_empty() {
        return None;
    }
    std::env::split_paths(&var)
        .map(|dir| match dir.as_os_str().is_empty() {
            true => path.to_owned(),
            false => dir.join(path),
        })
        .find(|candidate| is_executable(candidate))
}

/// Port of `is_executable()` (run-command.c:131-171): a *regular* file — `stat`,
/// not `lstat` — carrying the owner execute bit.
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|md| md.is_file() && md.permissions().mode() & u32::from(libc::S_IXUSR) != 0)
        .unwrap_or(false)
}

/// The bare strerror text of an I/O error, without Rust's ` (os error N)` tail,
/// so diagnostics read like git's.
fn errno_str(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// Duplicate this process's stderr so it can be handed to a child as its stdout,
/// which is how git keeps hook output off its own stdout.
fn stderr_dup() -> Result<std::os::fd::OwnedFd> {
    use std::os::fd::AsFd;
    Ok(std::io::stderr().as_fd().try_clone_to_owned()?)
}

/// `hook` is `RUN_SETUP_GENTLY` (git.c:591): outside a repository it still
/// runs, with no hooks directory and only the system, global and
/// command-line configuration — `get_hook_config_cache()` (hook.c:453-477)
/// builds a throwaway map for a repository without a gitdir.
fn gentle_repo() -> Option<gix::Repository> {
    crate::setup::discover().ok()
}

/// Hand `f` the configuration `repo_config()` walks: the repository's merged
/// snapshot, or the repository-less cascade.
fn with_config<T>(
    repo: Option<&gix::Repository>,
    f: impl FnOnce(&gix::config::File) -> T,
) -> T {
    match repo {
        Some(repo) => f(repo.config_snapshot().plumbing()),
        None => f(&crate::config::global_config()),
    }
}
