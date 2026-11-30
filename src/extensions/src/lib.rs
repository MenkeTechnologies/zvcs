//! zvcs — the git-shadowing superset engine, as a library.
//!
//! The `git` binary (`src/main.rs`) is a thin entry point over [`run`]. Exposing
//! the engine as a library lets integration tests drive the coordination layer
//! (e.g. [`lock::RepoLock`] against a live `zdaemon`) directly.

pub mod abbrev;
pub mod advice;
pub mod alias;
pub mod alternate_refs;
pub mod autocorrect;
pub mod autostart;
pub mod comment_char_config;
pub mod config;
pub mod config_store;
pub mod crawler;
pub mod cstdio;
pub mod date;
pub mod db;
pub mod cmd_config;
pub mod default_config;
pub mod diff_config;
pub mod log_config;
pub mod status_config;
pub mod diffopt;
pub mod dispatch;
pub mod editor;
pub mod external;
pub mod fatal;
pub mod gitcomp;
pub mod gitsig;
pub mod held_index;
pub mod hooks;
pub mod hosted;
pub mod index_commit;
pub mod index_open;
pub mod index_racy;
pub mod jobpool;
pub mod jobrun;
pub mod listcmds;
pub mod lock;
pub mod mailmap;
pub mod merge_apply;
pub mod merge_guard;
pub mod merge_msg;
pub mod merge_ws;
pub mod namespace;
pub mod objname;
pub mod odb_write;
pub mod oidhash;
pub mod objpath;
pub mod optint;
pub mod pager;
pub mod parseopt;
pub mod path;
pub mod pathspec;
pub mod pkg;
pub mod plugin_host;
pub mod porcelain;
pub mod precompose;
pub mod progress;
pub mod quote;
pub mod rawarg;
pub mod rcache;
pub mod refname;
pub mod refsort;
pub mod refstore;
pub mod remote_legacy;
pub mod repo_settings;
pub mod revfilter;
pub mod revopt;
pub mod sequencer;
pub mod setup;
pub mod sparse_index;
pub mod shallow_serve;
pub mod showdate;
pub mod sigpipe;
pub mod superset;
pub mod threads;
pub mod tmp_objdir;
pub mod userdiff;
pub mod transport_err;
pub mod trace;
pub mod trace2;
pub mod unicode_width;
pub mod unpack_sparse;
pub mod untracked_cache;
pub mod unix_socket;
pub mod utf8;
pub mod worktree;

use std::process::ExitCode;

/// Parse `argv`, dispatch the subcommand, and return the process exit code.
/// Errors are reported terse on stderr as `zvcs: <command>: <reason>`.
///
/// Wraps [`run_command`] in Trace2's session bracket, so the `start` record is
/// written before any argument is looked at and the `exit`/`atexit` pair covers
/// every path out — including the ones that return early. Both calls are inert
/// unless a Trace2 event target is configured.
pub fn run() -> ExitCode {
    let argv: Vec<String> = rawarg::args();
    remove_lock_files_on_abort();
    trace::install();
    trace2::start(&argv);
    let code = run_command(&argv);
    trace2::exit(exit_status(code));
    code
}

/// Remove this process's registered lock files (`index.lock`, ref locks — every
/// `gix::lock` file lives in the tempfile registry) when it aborts.
///
/// git cleans its tempfiles on the termination signals and at `exit`, but not on
/// `SIGABRT`, and an abort is exactly what a runtime library raises when it gives
/// up — libobjc's fork-safety check among them. Without this an aborted writer
/// leaves a 0-byte `index.lock` that fails every later writer with "File exists"
/// until someone deletes it by hand.
///
/// The handler is one-shot (`SA_RESETHAND`) and only unlinks through the
/// registry's signal-safe walk; when it returns, `abort()` re-raises with the
/// default disposition, so the process still dies of `SIGABRT` and its parent
/// still sees 134. Installed by the standalone binary only: a host owns its
/// own signal dispositions.
pub fn remove_lock_files_on_abort() {
    extern "C" fn on_abort(_: libc::c_int) {
        gix::tempfile::registry::cleanup_tempfiles_signal_safe();
    }
    // Safety: a zeroed `sigaction` is a valid "no flags, empty mask" value, and
    // the handler only performs the registry's async-signal-safe cleanup.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_abort as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESETHAND;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGABRT, &action, std::ptr::null_mut());
    }
}

/// Run one `git` invocation inside a host process and return its exit status.
///
/// This is the entry point a host without a fork uses — the `git` shell
/// builtin in zshrs-native, where zvcs is linked into the shell and `git
/// status` costs no process at all. `argv` is the whole command line,
/// `argv[0]` included, exactly as `main` would have received it.
///
/// The difference from [`run`] is not the arguments; it is that this promises
/// to come back. Everything that makes that true — an `exit` from deep inside
/// a rendering loop, a panic, a `-C` that moved the working directory — is
/// handled by [`hosted::run`], which this wraps.
pub fn run_argv(argv: &[String]) -> i32 {
    hosted::run(|| {
        // A forked copy of the host (a pipeline element) may not run a verb
        // in-process: see `hosted`'s "A forked copy of the host".
        if hosted::forked_from_host() {
            if let Some(code) = hosted::run_in_child(argv) {
                return code;
            }
        }
        trace::install();
        trace2::start(argv);
        let code = exit_status(run_command(argv));
        trace2::exit(code);
        code
    })
}

/// The numeric status an [`ExitCode`] will hand the shell.
///
/// `ExitCode` exposes no accessor on stable Rust — only `From<u8>` and equality
/// — so the value is recovered by finding the one byte that constructs an equal
/// code. There are 256 candidates and the scan runs once per process, at exit.
pub(crate) fn exit_status(code: ExitCode) -> i32 {
    (0u8..=255).find(|&n| code == ExitCode::from(n)).map_or(1, i32::from)
}

/// `handle_options()`'s `-C <path>` branch (git.c), shared with the copy that
/// runs inside `run_argv`'s alias loop ([`alias::resolve`]).
///
/// Two details of the C are easy to lose. The chdir is guarded by
/// `if ((*argv)[1][0])`, so an *empty* path is a deliberate no-op — `git -C ""`
/// succeeds and stays put. And the failure is `die_errno("cannot change to
/// '%s'", …)`, so the message carries the bare `strerror` text and the caller
/// exits 128, not 1.
///
/// Returns the `die_errno` message (without git's `fatal: ` prefix) on failure.
pub fn chdir_global(dir: &str) -> Result<(), String> {
    if dir.is_empty() {
        return Ok(());
    }
    std::env::set_current_dir(dir)
        .map_err(|e| format!("cannot change to '{dir}': {}", errno_text(&e)))
}

/// `usage(git_usage_string)` after one of `handle_options`' "no value given"
/// complaints: the reason on stderr, then git's top-level usage block, exit 129.
///
/// git prints the reason with a plain `fprintf(stderr, …)` — no `fatal: ` and no
/// `error: ` prefix — and `usage()` follows it with `usage: <git_usage_string>`.
fn usage_missing_value(reason: &str) -> ExitCode {
    eprintln!("{reason}");
    eprintln!("usage: {}", porcelain::help::GIT_USAGE_STRING);
    ExitCode::from(129)
}

/// One `git_config_push_split_parameter()` pair — a command-line configuration
/// override from `-c <name>[=<value>]` or `--config-env <name>=<envvar>`.
///
/// `value` is `None` for the bool-only `-c <name>` form, which git records with
/// no `=` in `GIT_CONFIG_PARAMETERS` and reads back as true.
pub struct ConfigOverride {
    key: String,
    value: Option<String>,
}

/// What one pass of [`handle_options`] left behind.
pub enum Handled {
    /// The number of leading tokens consumed; the command begins after them.
    Consumed(usize),
    /// The pass finished the process' work — a query global that printed and
    /// exits, or a failure it already reported. Leave with this code.
    Exit(ExitCode),
}

/// Faithful port of git.c's `handle_options()`, the loop that consumes the
/// git-global options ahead of the subcommand.
///
/// git runs this same function twice: once over the command line in `cmd_main`,
/// and again over every alias expansion inside `run_argv`'s loop — which is why
/// it lives here rather than being written once per caller. The alias caller is
/// the one that passes a non-null `envchanged` in the C, and it is set by every
/// option that reaches a child process through the environment; `handle_alias`
/// then refuses the alias outright ([`alias::resolve`]).
///
/// Four details of the C shape the control flow:
///
/// * The loop stops at the first token that does not start with `-`, and also at
///   `-h`/`--help`/`-v`/`--version`, which `cmd_main` rewrites into the `help`
///   and `version` verbs afterwards. Anything else beginning with `-` is either
///   a known global or `unknown option: <x>` + usage, exit 129 — there is no
///   "leave it for the dispatcher" path. `--super-prefix` was one of the known
///   globals until 2.45 removed it, so on 2.55 it is an unknown option like any
///   other.
/// * `-c` is *pushed*, not parsed: git validates a command-line override only
///   when the configuration is first read, which is why `git -c foo --version`
///   succeeds. See [`validate_config_overrides`].
/// * `--exec-path` is a `skip_prefix` test, so it also matches spellings that
///   merely *begin* with it; only `=` after the prefix means "set". The bare
///   option, `--html-path`, `--man-path` and `--info-path` print one directory
///   and exit 0, ignoring everything after them.
/// * The loop can consume the entire command line. `--shallow-file` takes the
///   next token whatever it is (`git --shallow-file log` uses `log` as the
///   file name), and `--bare` needs no argument at all, so reaching the end
///   with no verb left is a normal outcome — `cmd_main` prints the usage block
///   and exits 1 for it.
///
/// `--list-cmds=<what>` is served by [`listcmds`], which answers git's
/// `commands[]`-table groups from this port's own dispatch tables and the
/// `command-list.txt` categories from the tables `git help -a` prints.
pub fn handle_options(
    argv: &[String],
    pager_forced: &mut Option<bool>,
    overrides: &mut Vec<ConfigOverride>,
    envchanged: &mut bool,
) -> Handled {
    let mut idx = 0;
    while idx < argv.len() {
        let cmd = argv[idx].as_str();
        if !cmd.starts_with('-') {
            break;
        }
        // "For legacy reasons, the version and help commands can be written
        // with -- prepended to make them look like flags."
        if matches!(cmd, "--help" | "-h" | "--version" | "-v") {
            break;
        }

        match cmd {
            // `skip_prefix(cmd, "--exec-path", &cmd)` is a *prefix* test, and the
            // only thing looked at afterwards is whether the remainder starts with
            // `=`. So `--exec-path=<dir>` sets the directory, and every other
            // spelling that merely begins with `--exec-path` — the bare option and
            // `--exec-pathZZZ` alike — prints the directory and exits 0 with the
            // remainder ignored. It is the first branch of the chain, so no later
            // option can be shadowed by the prefix.
            s if s.starts_with("--exec-path") => {
                match s["--exec-path".len()..].strip_prefix('=') {
                    Some(dir) => {
                        std::env::set_var("GIT_EXEC_PATH", dir);
                        idx += 1;
                    }
                    None => {
                        println!("{}", exec_path());
                        return Handled::Exit(ExitCode::SUCCESS);
                    }
                }
            }
            // The three `print_system_path()` queries beside it in
            // `handle_options`: each prints one directory of the installation and
            // exits, ignoring whatever follows. git's prefix is its build's; this
            // port's is `$ZVCS_HOME`, which is where its man pages, HTML pages and
            // info tree are installed — the same paths `git help -m/-w/-i` resolve
            // against, so a scripted `git --html-path` and `git help -w` agree.
            //
            // `--html-path` is the one that can name a directory outside that
            // prefix: `git help -w <cmd>` opens the git installation's own HTML
            // manual where the host has one, so that is the directory reported,
            // and the generated set only when it does not.
            "--html-path" => {
                println!("{}", superset::htmldoc::reported_dir().display());
                return Handled::Exit(ExitCode::SUCCESS);
            }
            "--man-path" => {
                println!("{}", superset::manpage::man_dir().display());
                return Handled::Exit(ExitCode::SUCCESS);
            }
            "--info-path" => {
                println!("{}", porcelain::help::info_dir().display());
                return Handled::Exit(ExitCode::SUCCESS);
            }
            // `skip_prefix(cmd, "--list-cmds=", &cmd)` (git.c:325-337), the
            // completion query. Like the three path queries it prints and exits,
            // but unlike them it names itself to Trace2 first — `_query_` is the
            // command name every `--list-cmds` run records, since no subcommand
            // will ever be dispatched to supply one.
            //
            // `parseopt` is answered by the caller in the C rather than by
            // `list_cmds()`, because its output format is different (see
            // [`listcmds::parseopt`]); the split is kept here.
            s if s.starts_with("--list-cmds=") => {
                let spec = &s["--list-cmds=".len()..];
                // `handle_options()` has already pushed every `-c` ahead of this
                // option (git.c:264-269, 325) when `list_cmds()` reads
                // `completion.commands`; record them for the diagnostics too.
                setup::set_cli_overrides(overrides);
                return Handled::Exit(match spec {
                    "parseopt" => listcmds::parseopt(),
                    _ => listcmds::list_cmds(spec),
                });
            }
            "-p" | "--paginate" => {
                *pager_forced = Some(true);
                idx += 1;
            }
            "-P" | "--no-pager" => {
                *pager_forced = Some(false);
                *envchanged = true;
                idx += 1;
            }
            "--no-replace-objects" => {
                std::env::set_var("GIT_NO_REPLACE_OBJECTS", "1");
                *envchanged = true;
                idx += 1;
            }
            // `--git-dir`/`--work-tree`/`--namespace`/`--attr-source` set the
            // well-known environment variables, in both the `--flag <val>` and
            // `--flag=<val>` forms. Each is its own arm in the C with its own
            // "no value given" wording, which is what the table reproduces.
            "--git-dir" | "--work-tree" | "--namespace" | "--attr-source" => {
                let (key, missing) = match cmd {
                    "--git-dir" => ("GIT_DIR", "no directory given for '--git-dir' option"),
                    "--work-tree" => ("GIT_WORK_TREE", "no directory given for '--work-tree' option"),
                    "--namespace" => ("GIT_NAMESPACE", "no namespace given for --namespace"),
                    _ => ("GIT_ATTR_SOURCE", "no attribute source given for --attr-source"),
                };
                let Some(val) = argv.get(idx + 1) else {
                    return Handled::Exit(usage_missing_value(missing));
                };
                std::env::set_var(key, val);
                *envchanged = true;
                idx += 2;
            }
            s if s.starts_with("--git-dir=") => {
                std::env::set_var("GIT_DIR", &s["--git-dir=".len()..]);
                *envchanged = true;
                idx += 1;
            }
            s if s.starts_with("--work-tree=") => {
                std::env::set_var("GIT_WORK_TREE", &s["--work-tree=".len()..]);
                *envchanged = true;
                idx += 1;
            }
            s if s.starts_with("--namespace=") => {
                std::env::set_var("GIT_NAMESPACE", &s["--namespace=".len()..]);
                *envchanged = true;
                idx += 1;
            }
            s if s.starts_with("--attr-source=") => {
                std::env::set_var("GIT_ATTR_SOURCE", &s["--attr-source=".len()..]);
                *envchanged = true;
                idx += 1;
            }
            // `--bare` names the *current directory* as the repository, with
            // `setenv(…, 0)` so an inherited `$GIT_DIR` still wins, and turns off
            // the implicit work tree. git dies from `xgetcwd()` when the cwd
            // cannot be read, which is `die_errno` and so 128.
            //
            // Before any of that it sets `is_bare_repository_cfg = 1`
            // (git.c:256-258), which setup then consults ahead of `core.worktree`
            // (setup.c:1144-1153).
            "--bare" => {
                let cwd = match std::env::current_dir() {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("fatal: unable to get current working directory: {}", errno_text(&e));
                        return Handled::Exit(ExitCode::from(fatal::EXIT_FATAL));
                    }
                };
                gix::open::set_bare_repository_cfg();
                if std::env::var_os("GIT_DIR").is_none() {
                    std::env::set_var("GIT_DIR", cwd);
                }
                std::env::set_var("GIT_IMPLICIT_WORK_TREE", "0");
                *envchanged = true;
                idx += 1;
            }
            "-c" => {
                let Some(text) = argv.get(idx + 1) else {
                    return Handled::Exit(usage_missing_value("-c expects a configuration string"));
                };
                // `git_config_push_parameter()`: split at the *first* `=`, so a
                // value keeps every later one; a missing `=` is the bool-only form.
                let (key, value) = match text.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (text.clone(), None),
                };
                push_config_override(overrides, ConfigOverride { key, value });
                idx += 2;
            }
            // `--config-env <name>=<envvar>` reads the value out of the
            // environment instead of the command line. Unlike `-c` its three
            // failures are `die()` at push time, so they are reported here and
            // exit 128 — and the *key* is still left for the deferred check.
            "--config-env" => {
                let Some(spec) = argv.get(idx + 1) else {
                    return Handled::Exit(usage_missing_value("no config key given for --config-env"));
                };
                if let Some(code) = push_config_env(overrides, &spec) {
                    return Handled::Exit(code);
                }
                idx += 2;
            }
            s if s.starts_with("--config-env=") => {
                if let Some(code) = push_config_env(overrides, &s["--config-env=".len()..]) {
                    return Handled::Exit(code);
                }
                idx += 1;
            }
            "--literal-pathspecs" => {
                std::env::set_var("GIT_LITERAL_PATHSPECS", "1");
                *envchanged = true;
                idx += 1;
            }
            "--no-literal-pathspecs" => {
                std::env::set_var("GIT_LITERAL_PATHSPECS", "0");
                *envchanged = true;
                idx += 1;
            }
            "--glob-pathspecs" => {
                std::env::set_var("GIT_GLOB_PATHSPECS", "1");
                *envchanged = true;
                idx += 1;
            }
            "--noglob-pathspecs" => {
                std::env::set_var("GIT_NOGLOB_PATHSPECS", "1");
                *envchanged = true;
                idx += 1;
            }
            "--icase-pathspecs" => {
                std::env::set_var("GIT_ICASE_PATHSPECS", "1");
                *envchanged = true;
                idx += 1;
            }
            "--no-optional-locks" => {
                std::env::set_var("GIT_OPTIONAL_LOCKS", "0");
                *envchanged = true;
                idx += 1;
            }
            "--no-lazy-fetch" => {
                std::env::set_var("GIT_NO_LAZY_FETCH", "1");
                *envchanged = true;
                idx += 1;
            }
            "--no-advice" => {
                std::env::set_var("GIT_ADVICE", "0");
                *envchanged = true;
                idx += 1;
            }
            // `--shallow-file <path>` overrides the repository's shallow list.
            // git sets it on `the_repository`; this port has no such object to
            // set it on, so it goes through the same bridge every other global
            // uses to reach the engine — the environment. `GIT_SHALLOW_FILE` is
            // the name the vendored `gix` already honours
            // (`gix/src/config/tree/sections/gitoxide.rs`), which is why the
            // environment spelling of this setting worked while the flag did
            // not: the flag was consumed and dropped.
            //
            // 2.56 sets `GIT_SHALLOW_FILE` the same way (git.c:306-315) and
            // checks for the value first, as `-C` does: a bare `--shallow-file`
            // is "no file given for '--shallow-file' option" plus the usage
            // synopsis, exit 129.
            "--shallow-file" => {
                let Some(path) = argv.get(idx + 1) else {
                    return Handled::Exit(usage_missing_value("no file given for '--shallow-file' option"));
                };
                std::env::set_var("GIT_SHALLOW_FILE", path);
                *envchanged = true;
                idx += 2;
            }
            // `-C <path>` chdirs, guarded by `if ((*argv)[1][0])` — an empty path
            // is a deliberate no-op that succeeds and stays put, and does *not*
            // count as an environment change for an alias. The failure is
            // `die_errno`, so it carries the bare `strerror` text and exits 128.
            "-C" => {
                let Some(dir) = argv.get(idx + 1) else {
                    return Handled::Exit(usage_missing_value("no directory given for '-C' option"));
                };
                if !dir.is_empty() {
                    if let Err(msg) = chdir_global(dir) {
                        eprintln!("fatal: {msg}");
                        return Handled::Exit(ExitCode::from(fatal::EXIT_FATAL));
                    }
                    *envchanged = true;
                }
                idx += 2;
            }
            _ => {
                eprintln!("unknown option: {cmd}");
                eprintln!("usage: {}", porcelain::help::GIT_USAGE_STRING);
                return Handled::Exit(ExitCode::from(129));
            }
        }
    }
    Handled::Consumed(idx)
}

/// `strerror(errno)` without the ` (os error <n>)` tail Rust appends, so a
/// `die_errno` message reads exactly as git's does.
fn errno_text(e: &std::io::Error) -> String {
    let text = e.to_string();
    text.split(" (os error ").next().unwrap_or(&text).to_string()
}

/// Port of config.c's `git_config_push_env()`: `--config-env <name>=<envvar>`
/// takes the value from the environment, splitting at the **last** `=` so the
/// key may contain one.
///
/// All three failures are `die()`, so they are reported here and exit 128. The
/// key itself is not checked — git validates it when the configuration is read,
/// which [`validate_config_overrides`] does.
fn push_config_env(overrides: &mut Vec<ConfigOverride>, spec: &str) -> Option<ExitCode> {
    let Some(split) = spec.rfind('=') else {
        eprintln!("fatal: invalid config format: {spec}");
        return Some(ExitCode::from(fatal::EXIT_FATAL));
    };
    let (key, env_name) = (&spec[..split], &spec[split + 1..]);
    if env_name.is_empty() {
        eprintln!("fatal: missing environment variable name for configuration '{key}'");
        return Some(ExitCode::from(fatal::EXIT_FATAL));
    }
    let Some(value) = std::env::var_os(env_name) else {
        eprintln!("fatal: missing environment variable '{env_name}' for configuration '{key}'");
        return Some(ExitCode::from(fatal::EXIT_FATAL));
    };
    push_config_override(
        overrides,
        ConfigOverride {
            key: key.to_string(),
            value: Some(value.to_string_lossy().into_owned()),
        },
    );
    None
}

/// git's deferred validation of the command-line configuration, run at the point
/// the configuration would first be read: `error: <reason>` for the first key
/// that fails, then `fatal: unable to parse command-line config`, exit 128.
///
/// git has no such point — `git_config_from_parameters()` is called by whatever
/// reads config first, so a command that never reads any (`git -c foo version`,
/// `git -c foo --exec-path`) never notices a bad key. For a builtin that first
/// read is repository setup, which comes after the `$GIT_OBJECT_DIRECTORY`
/// discovery refusal (measured against git 2.55.0: `GIT_OBJECT_DIRECTORY=<missing>
/// git -c bad=1 status` is `not a git repository`), so a builtin is left to
/// [`setup::command_line_config_gate`], which runs at that point. Anything else
/// is on its way to `alias_lookup()`, which reads the configuration first.
pub(crate) fn validate_config_overrides(
    overrides: &[ConfigOverride],
    sub: &str,
    rest: &[String],
) -> Option<ExitCode> {
    if dispatch::is_verb(sub) || sub == "version" || (sub == "help" && rest.is_empty()) {
        return None;
    }
    report_bad_config_overrides(overrides)
}

/// The diagnostic half of [`validate_config_overrides`], for the places that
/// read configuration unconditionally rather than only when the command does.
///
/// [`alias::resolve`] is the caller: `alias_lookup()` reads the configuration
/// on every turn of `run_argv`'s loop whatever the command turns out to be, so
/// there is no verb to exempt there.
pub(crate) fn report_bad_config_overrides(overrides: &[ConfigOverride]) -> Option<ExitCode> {
    // A `GIT_CONFIG_PARAMETERS` that did not parse is the same `die()`; its `error:` line
    // was already printed where the list was read.
    if BOGUS_CONFIG_PARAMETERS.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("fatal: unable to parse command-line config");
        return Some(ExitCode::from(fatal::EXIT_FATAL));
    }
    let reason = config_from_parameters(overrides).err()?;
    eprintln!("error: {reason}");
    eprintln!("fatal: unable to parse command-line config");
    Some(ExitCode::from(fatal::EXIT_FATAL))
}

/// `git_config_from_parameters()` (config.c:731-790) as far as its failures go:
/// the inherited `GIT_CONFIG_COUNT` entries first, then `GIT_CONFIG_PARAMETERS` —
/// which is where the C puts every `-c` — each handed to the reader in turn, so
/// the first one that fails either check is the one named. `Err` is the
/// `error()` line; the caller adds the `die()`.
fn config_from_parameters(overrides: &[ConfigOverride]) -> Result<(), String> {
    setup::for_each_inherited_config_entry(|key, value| command_line_include(key, Some(value)))?;
    for o in overrides {
        config::check_config_key(&o.key)?;
        command_line_include(&o.key, o.value.as_deref())?;
    }
    Ok(())
}

/// `git_config_include()` (config.c:416-448) over one command-line entry:
/// `handle_path_include()`'s refusal as `Err`, or `Ok` when the reader would
/// follow (or quietly skip) it.
///
/// A command-line value has no file behind it (`kvi->origin_type` is
/// `CONFIG_ORIGIN_CMDLINE`), so `handle_path_include()` (config.c:142-191) says:
///
/// ```c
/// if (!path)
///         return config_error_nonbool("include.path");
/// expanded = interpolate_path(path, 0);
/// if (!expanded)
///         return error(_("could not expand include path '%s'"), path);
/// if (!is_absolute_path(path)) {
///         if (!kvi || kvi->origin_type != CONFIG_ORIGIN_FILE) {
///                 ret = error(_("relative config includes must come from files"));
/// ```
///
/// and the negative return makes `do_git_config_sequence()` die with `unable to
/// parse command-line config` (config.c:1600-1602). The empty value is relative.
/// An absolute path that does not exist is skipped silently
/// (`access_or_die()`), as it is here.
///
/// `includeIf.<cond>.<key>` evaluates the condition before it looks at the key:
///
/// ```c
/// if (!parse_config_key(var, "includeif", &cond, &cond_len, &key) &&
///     cond && include_condition_is_true(ctx->kvi, inc, cond, cond_len) &&
///     !strcmp(key, "path")) {
/// ```
///
/// A true condition with a relative path is the same refusal; a false one is
/// never followed. A `gitdir:./` condition is `prepare_include_condition_pattern()`'s
/// own `error()` (config.c:214-219) — printed on the spot, whatever the key — and
/// its `-1` is truthy in that `&&` chain, so a `path` is then followed as if the
/// condition held: two `error:` lines for a relative one, and only the first for
/// an absolute one, which leaves the command running.
fn command_line_include(key: &str, value: Option<&str>) -> Result<(), String> {
    let key = config::normalize_key(key);
    if key != "include.path" {
        let Some((cond, name)) = key.strip_prefix("includeif.").and_then(|rest| rest.rsplit_once('.')) else {
            return Ok(());
        };
        let holds = config::command_line_include_condition(cond).unwrap_or_else(|reason| {
            eprintln!("error: {reason}");
            true
        });
        if !holds || name != "path" {
            return Ok(());
        }
    }
    let Some(value) = value else {
        return Err("missing value for 'include.path'".to_string());
    };
    let Some(path) = setup::interpolate_path(value) else {
        return Err(format!("could not expand include path '{value}'"));
    };
    match path.is_absolute() {
        true => Ok(()),
        false => Err("relative config includes must come from files".to_string()),
    }
}

/// Parse `argv`, dispatch the subcommand, and return the process exit code.
/// Errors are reported terse on stderr as `zvcs: <command>: <reason>`.
fn run_command(argv: &[String]) -> ExitCode {
    // Legacy `remotes/` and `branches/` files join every remote lookup.
    remote_legacy::install();
    // The very first thing any git process does with the environment:
    // `read_very_early_config()` opens the sequence with
    // `git_config_system()` (config.c:1541), which is
    // `return !git_env_bool("GIT_CONFIG_NOSYSTEM", 0);`. `git_env_bool()` dies on
    // a value that is not a boolean, so `GIT_CONFIG_NOSYSTEM=bogus` refuses
    // *every* invocation — measured against git 2.55.0, `git --version`,
    // `git --exec-path`, `git init`, `git config --list` and `git status` all
    // print `fatal: bad boolean environment value 'bogus' for
    // 'GIT_CONFIG_NOSYSTEM'` and exit 128, inside a repository and outside one
    // alike. It also *outranks* a malformed `~/.gitconfig`: the system gate is
    // consulted before the user file is opened, so with both wrong git reports
    // the environment value and never mentions the file.
    //
    // Hence this line, ahead of the early-config gate below and ahead of
    // `handle_options`. [`setup::git_env_bool`] carries the grammar and the
    // standing warning against extending this to variables git does not
    // validate.
    let _ = setup::git_env_bool("GIT_CONFIG_NOSYSTEM", false);

    // `setup_original_cwd()` (setup.c:515) records the directory the process was started
    // in so that nothing later removes it. It has to be captured before any command can
    // `chdir` away, which is why it is taken here rather than where it is read.
    let _ = worktree::original_cwd();

    // `init_git()` (common-init.c:53-83) runs before `cmd_main()` ever sees the
    // command line, and one of the things it runs is `trace2_initialize()`, whose
    // `tr2_sysenv_load()` calls `read_very_early_config()`. That reads the system,
    // XDG and user config files — with `CONFIG_ERROR_DIE` per file, like the whole
    // sequence — so a malformed one of *those* three kills the invocation before a
    // single argument has been looked at. Measured against git 2.55.0 with `[]` in
    // `~/.gitconfig`: `git --version`, `git --exec-path`, `git --html-path`,
    // `git --man-path`, `git --help`, `git version`, `git help`, `git stripspace`
    // and an unknown verb all print `fatal: bad config line 1 in file <path>` and
    // exit 128. So this precedes `handle_options`, exactly as `init_git` precedes
    // `cmd_main`. The repository half of the sequence is a separate, later gate —
    // see `dispatch::run` and `config::ConfigScopes`.
    if let Some(msg) = config::bad_config_line(config::ConfigScopes::EarlyGlobal, config::GitDirNaming::AsDiscovered) {
        trace2::error(&msg);
        eprintln!("fatal: {msg}");
        return ExitCode::from(fatal::EXIT_FATAL);
    }

    // Dashed invocation: run as `git-<verb>` (a symlink in `~/.zvcs/bin`, or any
    // `git-*` on PATH) and git dispatches `<verb>` — git.c strips the `git-` prefix
    // from argv[0]. We fold it in by prepending the verb to the argument list;
    // `from_dashed` then suppresses external re-dispatch of that verb (it would
    // re-exec this same binary and loop). No git-global option layer applies to a
    // dashed form — `git-add -C x` is git-add's own `-C`, not the wrapper's.
    let from_dashed = dashed_subcommand(argv.first().map(String::as_str).unwrap_or_default());
    let mut raw: Vec<String> = argv.iter().skip(1).cloned().collect();
    if let Some(verb) = &from_dashed {
        raw.insert(0, verb.clone());
    }
    let from_dashed = from_dashed.is_some();

    // git.c's `handle_options()` — the git-global option layer that runs before
    // any subcommand is dispatched. `-C <dir>` chdirs here (before autostart /
    // failure-surfacing, which key off the cwd), the pager flags force paging on
    // or off, and the environment-carried globals are exported for the verb and
    // for any child it runs. Anything else that begins with `-`, other than the
    // `-h`/`--help`/`-v`/`--version` legacy spellings the loop stops at, is
    // `unknown option: <x>` + usage, exit 129.
    let mut pager_forced: Option<bool> = None;
    let mut config_overrides: Vec<ConfigOverride> = Vec::new();
    // The configuration a parent git handed down. Read before `handle_options`
    // so this process's own `-c` is pushed after it and therefore wins, which is
    // the order `git_config_from_parameters()` produces in the C.
    inherit_config_parameters(&mut config_overrides);
    setup::capture_inherited_config_count();
    // Only the alias caller looks at this; on the command line an option that
    // changes the environment is exactly what the user asked for.
    let mut envchanged = false;
    let idx = match handle_options(&raw, &mut pager_forced, &mut config_overrides, &mut envchanged) {
        Handled::Consumed(n) => n,
        Handled::Exit(code) => return code,
    };
    // Record the overrides for the diagnostics that run before configuration is
    // read; the configuration itself takes them from `GIT_CONFIG_PARAMETERS`.
    setup::set_cli_overrides(&config_overrides);
    let args = &raw[idx..];

    // `cmd_main`'s `if (!argc)` — nothing left after the option layer, so the
    // user gets the same three `printf`s `git help` ends with (the synopsis, the
    // common command groups, the trailer) on **stdout**, and the process leaves
    // with 1. `handle_options` can consume the whole command line without ever
    // reaching a verb — `git --bare`, `git -c x.y=1`, `git --shallow-file log`
    // (the shallow path swallows the token after it) — so this is not only the
    // bare `git` case.
    let Some(sub) = args.first() else {
        if let Err(e) = porcelain::help(&[]) {
            eprintln!("zvcs: help: {e:#}");
        }
        return ExitCode::FAILURE;
    };

    // Faithful port of `cmd_main()` in git.c: `handle_options()` breaks out early
    // on `-v`/`--version`/`-h`/`--help`, then `cmd_main` rewrites the command token
    // (`argv[0] = "version"` / `argv[0] = "help"`) before dispatch. Without this,
    // `git --version` reaches the dispatch table as an unknown verb and errors
    // "is not a git command" instead of printing the version.
    let sub = match sub.as_str() {
        "--version" | "-v" => "version",
        "--help" | "-h" => "help",
        other => other,
    };
    let rest = &args[1..];

    // The verb is known, so the deferred check on any `-c`/`--config-env` key can
    // run — this is git's `git_config_from_parameters()` reporting a malformed
    // command-line override the first time configuration is read.
    if let Some(code) = validate_config_overrides(&config_overrides, sub, rest) {
        return code;
    }

    // Surface any headless autonomous-op failures recorded since last time, on
    // this next `git` invocation. Async/daemon failures carry no exit code back,
    // so this at-least-once notification is their only channel. stderr only, so
    // `$(git …)` capture stays clean. Skipped for `zdaemon` to avoid self-noise.
    if sub != "zdaemon" {
        surface_pending_failures();
    }

    // Bring up the singleton coordinator when `[zvcs]` autonomy is configured, so
    // the user never starts it by hand. Skipped for `zdaemon` (it would self-race).
    if sub != "zdaemon" {
        autostart::ensure_if_configured();
    }

    // Resolve gitconfig `alias.<cmd>` before paging and dispatch, mirroring git's
    // run_argv: a real verb wins over a same-named alias, otherwise the alias is
    // expanded (recursively) and a `!shell` alias is run directly. Done before
    // the pager so paging keys off the resolved command, not the alias name.
    //
    // `typed` is `cmd_main`'s `cmd`, the verb as it stood before any expansion.
    // It is the name the alias-failure diagnostic below names, whatever depth the
    // chain reached.
    let typed = sub.to_string();
    let mut was_alias = false;
    let (sub, rest): (String, Vec<String>) =
        match alias::resolve(sub, rest, &mut pager_forced, &mut was_alias, &mut config_overrides) {
            alias::Outcome::Shell(code) | alias::Outcome::Exit(code) => return code,
            alias::Outcome::Fatal(msg) => {
                eprintln!("fatal: {msg}");
                return ExitCode::from(fatal::EXIT_FATAL);
            }
            alias::Outcome::Command(head, args) => (head, args),
        };

    // The chain is resolved, so any `-c` an expansion pushed is now checked
    // against the command that will actually read it — git's re-exec of the
    // expanded command inherits `GIT_CONFIG_PARAMETERS` and reports the bad key
    // from inside it, so `alias.x = "-c foo status"` complains and
    // `alias.x = "-c foo version"` does not.
    if let Some(code) = validate_config_overrides(&config_overrides, &sub, &rest) {
        return code;
    }

    // An unknown verb (not a builtin, not an alias) follows git's exact
    // precedence: `execv_dashed_external` first — exec `git-<verb>` from PATH so
    // third-party subcommands (`git fuzzy`, `git lfs`, `git flow`, …) work when
    // zvcs shadows `git` — and only if none is found does it fall to git's
    // `help_unknown_cmd`: `help.autocorrect` may auto-run the nearest command,
    // otherwise git's "not a git command" message + suggestions is printed. A
    // correction may itself be an alias, so it is re-resolved before dispatch.
    let (sub, rest): (String, Vec<String>) = if dispatch::is_verb(&sub) {
        (sub, rest)
    } else {
        // Not a builtin. An installed plugin (`git znative`) gets the verb
        // first: that is the slot zsh gives an autoloaded module builtin and
        // git gives nothing at all, and it must precede the PATH lookup below
        // so a plugin verb never loses to a same-named script someone happens
        // to have installed. One failed `stat` on `$ZVCS_HOME/pkg/verbs.tsv`
        // when no plugin is installed.
        if let Some(result) = plugin_host::try_verb(&sub, &rest) {
            return match result {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("zvcs: {sub}: {e:#}");
                    ExitCode::FAILURE
                }
            };
        }

        // Not a builtin. Try an external `git-<verb>` from PATH first (git's
        // precedence: builtin → external → help_unknown_cmd). Skip it when we were
        // ourselves invoked AS `git-<verb>` — the matching external is this very
        // binary, so re-execing it would loop.
        if !from_dashed {
            // Trace2's `exec` record has to be written *before* the exec: a
            // successful one never returns, so this is the session's last word.
            // Only a failed exec comes back to report an `exec_result`.
            let exec_id = trace2::exec(&format!("git-{sub}"), &rest);
            // The external existed and either was exec'd (never returns) or
            // failed to exec (returns a failure code). `None` falls through.
            let outcome = external::try_dashed(&sub, &rest);
            // Reaching here at all means the exec failed — a missing external
            // and an unrunnable one alike — which is `execvp`'s -1 return.
            trace2::exec_result(exec_id, -1);
            if let Some(code) = outcome {
                return code;
            }
        }
        // `cmd_main`'s `if (was_alias)`: a verb that came out of an alias and
        // still resolves to nothing is reported against the name the user typed,
        // and `help_unknown_cmd` — suggestions and `help.autocorrect` alike — is
        // never reached for it. Exit 1.
        if was_alias {
            eprintln!("expansion of alias '{typed}' failed; '{sub}' is not a git command");
            return ExitCode::FAILURE;
        }
        match autocorrect::correct(&sub) {
            autocorrect::Correction::None => return ExitCode::FAILURE,
            autocorrect::Correction::Use(corrected) => {
                let mut corrected_alias = false;
                match alias::resolve(
                    &corrected,
                    &rest,
                    &mut pager_forced,
                    &mut corrected_alias,
                    &mut config_overrides,
                ) {
                    alias::Outcome::Shell(code) | alias::Outcome::Exit(code) => return code,
                    alias::Outcome::Fatal(msg) => {
                        eprintln!("fatal: {msg}");
                        return ExitCode::from(fatal::EXIT_FATAL);
                    }
                    alias::Outcome::Command(head, args) => (head, args),
                }
            }
        }
    };

    // The verb is final here — aliases expanded, autocorrection applied — which
    // is where git calls `trace2_cmd_name`, and where the `def_param` records for
    // `trace2.configParams` / `trace2.envVars` follow it.
    trace2::cmd_name(&sub);

    // `precompose_argv_prefix(argc, argv, NULL)` (git.c:488), which `run_builtin()`
    // runs over the dispatched command's arguments — after repository setup, so
    // `core.precomposeunicode` is readable, and after alias expansion, so an alias
    // is still looked up under the name that was typed. macOS only; see the module.
    let mut rest = rest;
    precompose::argv(&mut rest);

    // git's repository setup runs next. Its refusals fire in the order
    // `setup_git_directory_gently_1()` reaches them, which is observable whenever
    // two of them apply at once — see the section header in `setup.rs`.
    //
    // The discovery loop's own first line, `GIT_DISCOVERY_ACROSS_FILESYSTEM`
    // (setup.c:1597), which is read before the walk begins and so beats every
    // refusal below it.
    setup::discovery_environment_gate(&sub);
    // The walk itself: a `.git` file it cannot follow ends every command that runs
    // setup (setup.c:1634-1661), before anything below reads configuration.
    if let Some(code) = setup::dispatch_gitfile_gate(&sub) {
        return code;
    }
    // Discovery first: `$GIT_OBJECT_DIRECTORY` is part of the test that decides
    // whether a directory is a repository at all, and it runs before any
    // configuration has been read, so it beats even a malformed command-line
    // override.
    if let Some(code) = setup::object_directory_gate(&sub, &rest) {
        return code;
    }
    // `$GIT_COMMON_DIR` is the other half of that same test: `is_git_directory()`
    // looks for `objects` and `refs` under the *common* directory, so a variable
    // naming a directory that has neither disqualifies every candidate the walk
    // would try.
    if let Some(code) = setup::common_dir_gate(&sub, &rest) {
        return code;
    }
    // Then the first read of configuration, which `get_allowed_bare_repo()` and
    // `ensure_valid_ownership()` both make: a bad `-c` / `GIT_CONFIG_COUNT` triple
    // is reported before either policy refusal below.
    if let Some(code) = setup::command_line_config_gate(&sub, &rest, &config_overrides) {
        return code;
    }
    // `setup_explicit_git_dir()` (setup.c:1176-1190): with `$GIT_DIR` set there is
    // no walk, so a directory that is not a repository is reported by name rather
    // than as a failed search.
    //
    // `archive` and `grep` are `RUN_SETUP_GENTLY` entries that call `setup_git_directory()`
    // themselves once their options are parsed, so a `$GIT_DIR` that is no repository is
    // the usage error, the `--list` output or the `-h` text first; the refusal comes from
    // the command when it reaches for its repository.
    if !matches!(sub.as_str(), "archive" | "grep") {
        if let Some(code) = setup::explicit_git_dir_gate(&sub, &rest) {
            return code;
        }
    }
    // `safe.bareRepository` (setup.c:1676-1678), one line ahead of ownership.
    if let Some(code) = disallowed_bare_repository(&sub) {
        return code;
    }
    // `safe.directory` (setup.c:1651-1656): the gate that stops git operating on a
    // repository someone else owns, whose hooks and configuration would otherwise
    // run as us.
    if let Some(code) = setup::dubious_ownership(&sub, &rest) {
        return code;
    }
    // The walk is over, so `setup_discovered_git_dir()` hands its result to
    // `setup_explicit_git_dir()` whenever `$GIT_WORK_TREE` is *set* — the empty
    // string included (setup.c:1217) — and `set_git_work_tree(repo, "")` dies on
    // the empty path before any of `setup_git_env_internal()` runs.
    if let Some(code) = setup::work_tree_environment_gate(&sub) {
        return code;
    }
    // The repository survived the walk, so `setup_git_env_internal()` runs and
    // with it `GIT_NO_LAZY_FETCH` (setup.c:1066) — after the two policy gates
    // above, which is the order git reaches them in.
    setup::no_lazy_fetch_environment_gate(&sub);
    // Not a refusal: the object database names each alternate that has gone
    // missing and the command carries on.
    setup::report_missing_alternates(&sub);

    // Install the pager (over stdout, and stderr when it is a tty) before the
    // command runs, so its output — and any error below — flows through it. Torn
    // down after the command and after error reporting, so the error lands in the
    // pager and control returns to the shell only once the user quits it.
    pager::maybe_setup(&sub, pager_forced);
    let code = match dispatch::run(&sub, &rest) {
        Ok(code) => code,
        // A closed stdout is not a command failure. git dies from SIGPIPE here
        // and prints nothing; reporting it as an error meant `zvcs <cmd> | head`
        // printed a spurious diagnostic and exited 1.
        Err(e) if sigpipe::is_broken_pipe(e.as_ref()) => sigpipe::exit_broken_pipe(),
        // A message git itself would `die()` with is rendered the way git renders
        // it — `fatal: <message>`, exit 128 — and without the anyhow context
        // chain, which git has no equivalent of. Anything else is this port
        // speaking for itself and keeps the `zvcs: <verb>:` prefix that says so.
        // The diagnostic is already on stderr; only the exit code is left.
        Err(e) if e.downcast_ref::<fatal::Silent>().is_some() => {
            ExitCode::from(e.downcast_ref::<fatal::Silent>().expect("checked").0)
        }
        Err(e) if e.downcast_ref::<fatal::Fatal>().is_some() => {
            let msg = e.downcast_ref::<fatal::Fatal>().expect("checked").0.clone();
            trace2::error(&msg);
            fatal::write_report("fatal: ", &msg);
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // Repository setup is git's, not this port's. git runs it in the
        // dispatcher (`run_builtin()`, for every `RUN_SETUP` entry of the
        // `commands[]` table) and dies there; the port lets each command find
        // its own repository, so the failure arrives here instead — but it is
        // the same failure and says the same thing, `fatal: …` at 128. Reading
        // it off the error rather than checking up front is what keeps the
        // commands that legitimately run without one working: `grep --no-index`,
        // `archive --remote`, and `rev-parse --parseopt` never ask.
        Err(e) if fatal::discovery_fatal(&e).is_some() => {
            let msg = fatal::discovery_fatal(&e).expect("checked");
            trace2::error(&msg);
            eprintln!("fatal: {msg}");
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // The other half of setup: the repository was found but its configuration
        // could not be used. git raises these from the config reader and from
        // `read_and_verify_repository_format()` (setup.c:751-816), both of which
        // `die()`, so they are git's words at 128 and not this port's at 1. The
        // gates above catch them before the command runs for the verbs that git
        // gates; this arm is what covers a command that opens a *second*
        // repository — a submodule, a worktree, a clone source — mid-run.
        Err(e) if config::setup_fatal(&e).is_some() => {
            let msg = config::setup_fatal(&e).expect("checked");
            trace2::error(&msg);
            eprintln!("fatal: {msg}");
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // Another process holds a lock the command needs: git `die()`s with
        // `unable_to_lock_message()` at 128; see [`fatal::lock_held_fatal`].
        Err(e) if fatal::lock_held_fatal(&e).is_some() => {
            let msg = fatal::lock_held_fatal(&e).expect("checked");
            trace2::error(&msg);
            // The sequencer reports a failed ref update with `error()` and ends the command at 1.
            if matches!(sub.as_str(), "cherry-pick" | "revert") {
                eprintln!("error: {msg}");
                ExitCode::FAILURE
            } else {
                eprintln!("fatal: {msg}");
                ExitCode::from(fatal::EXIT_FATAL)
            }
        }
        // A `packed-refs` record the parser refuses is a `die()` inside the
        // packed backend (`die_invalid_line()`, refs/packed-backend.c:257-268,
        // v2.39.0-rc2), below every command — so in git no verb arranges this
        // and every verb gets it. `run_command` is where this port is below
        // every command, so it is wired here rather than in the handful of verbs
        // that happened to be measured. The predicate matches only an error
        // chain carrying `gix::refs::packed::InvalidLine`, which nothing but the
        // `packed-refs` parser raises; see [`fatal::packed_refs_fatal`].
        Err(e) if fatal::packed_refs_fatal(&e).is_some() => {
            let msg = fatal::packed_refs_fatal(&e).expect("checked");
            trace2::error(&msg);
            eprintln!("fatal: {msg}");
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // A `required` smudge driver that fails is `convert_to_working_tree_ca_internal()`'s
        // `die()` (convert.c:1516-1517); see [`fatal::smudge_filter_fatal`].
        Err(e) if fatal::smudge_filter_fatal(&e).is_some() => {
            let msg = fatal::smudge_filter_fatal(&e).expect("checked");
            trace2::error(&msg);
            fatal::write_report("fatal: ", &msg);
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // A gitlink whose `<path>/.git` is no git directory is
        // `is_submodule_modified()`'s `die()`; see [`fatal::submodule_git_dir_fatal`].
        Err(e) if fatal::submodule_git_dir_fatal(&e).is_some() => {
            let msg = fatal::submodule_git_dir_fatal(&e).expect("checked");
            trace2::error(&msg);
            eprintln!("fatal: {msg}");
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // An index entry with an extended flag git does not know is
        // `create_from_disk()`'s `die()` (read-cache.c:1826), and its sentence is
        // computed from the same bytes; see [`fatal::index_entry_format_fatal`].
        Err(e) if fatal::index_entry_format_fatal(&e).is_some() => {
            let msg = fatal::index_entry_format_fatal(&e).expect("checked");
            trace2::error(&msg);
            eprintln!("fatal: {msg}");
            ExitCode::from(fatal::EXIT_FATAL)
        }
        // Data git cannot read is a `die()` in git, not a `return 1`: every arm
        // of `do_read_index()` that fails calls `die()`, and a loose ref whose
        // body will not parse ends the verbs that do not tolerate broken refs at
        // 128 as well. Past the entry-format sentence above, the port has no
        // sentence of git's for these, so the diagnostic stays in the port's own
        // voice and only the status is git's. See [`fatal::unreadable_repository_data`].
        Err(e) if fatal::unreadable_repository_data(&e) => {
            let msg = format!("{sub}: {e:#}");
            trace2::error(&msg);
            eprintln!("zvcs: {msg}");
            ExitCode::from(fatal::EXIT_FATAL)
        }
        Err(e) => {
            let msg = format!("{sub}: {e:#}");
            trace2::error(&msg);
            eprintln!("zvcs: {msg}");
            ExitCode::FAILURE
        }
    };
    // `exit()` flushing the stdio `stdout` buffer, which is what puts a command's
    // stdout output after the stderr it raced when both are captured together.
    // Before `pager::finish()`, which closes fd 1 out from under it.
    cstdio::flush();
    pager::finish();
    // Cache rows queued during the command are written by a background thread
    // (see `rcache::cache_write`); this is the one place that waits for it, after
    // the output is out and the pager has been torn down. A detached thread would
    // not outlive the process, so the wait has to happen — but by now the writer
    // has had the whole command, and usually the whole pager session, to get ahead.
    rcache::cache_flush();
    code
}

/// If this binary was invoked as `git-<verb>` (a dashed external form — a symlink
/// in `~/.zvcs/bin` or any `git-*` on PATH), return `<verb>`. Bare `git`, an empty
/// name, or a name lacking the `git-` prefix yields `None`. Mirrors git.c stripping
/// the `git-` prefix from argv[0] before dispatch.
fn dashed_subcommand(arg0: &str) -> Option<String> {
    let base = std::path::Path::new(arg0).file_name()?.to_str()?;
    let verb = base.strip_prefix("git-")?;
    (!verb.is_empty()).then(|| verb.to_string())
}

/// The verbs that keep working when repository setup comes up empty — git's
/// `RUN_SETUP_GENTLY` and no-setup entries in the `commands[]` table of `git.c`,
/// minus the handful (`grep`, `rev-parse`, `archive`) that call
/// `setup_git_directory()` themselves and therefore *do* die. Everything else
/// needs a repository, which is what makes `safe.bareRepository` refuse it.
///
/// `jump` is not in that table at all: it is the `contrib/git-jump` script,
/// which git runs through `execv_dashed_external()` with no setup, and whose
/// `mode_auto` turns a failed `git rev-parse --is-inside-work-tree` into its
/// usage and exit 1 rather than a fatal.
pub(crate) const NO_SETUP_VERBS: &[&str] = &[
    "apply",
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
    "filter-branch",
    "for-each-repo",
    "get-tar-commit-id",
    "hash-object",
    "help",
    "hook",
    "index-pack",
    "init",
    "init-db",
    "interpret-trailers",
    "jump",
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

/// Port of setup.c's `GIT_DIR_DISALLOWED_BARE` refusal: with
/// `safe.bareRepository = explicit`, a repository that was *found by walking up
/// from the current directory* and turns out to be bare is rejected, so a bare
/// repository can only be used when it was named outright (`--git-dir`,
/// `GIT_DIR`). `all` — the default — accepts every one.
///
/// Three parts of git's behaviour are reproduced, because each is observable:
///
/// * The value is read from *protected* configuration only (`git_protected_config`
///   → system, `~/.gitconfig` and the command line), never from the repository's
///   own `config`, so a bare repository cannot whitelist itself.
/// * `is_implicit_bare_repo()` exempts the three paths that are bare only as an
///   implementation detail: a `.git` directory, and `$GIT_DIR` of a secondary
///   worktree or of a submodule.
/// * Only commands that need a repository die. The ones git runs with
///   `RUN_SETUP_GENTLY` ([`NO_SETUP_VERBS`]) meet the other arm of
///   `GIT_DIR_DISALLOWED_BARE`, `*nongit_ok = 1` (setup.c:1994-2001), and carry
///   on as though there were no repository ([`setup::ignore_repository`]).
///
/// `allowed_bare_repo_cb()` (setup.c:1458-1476) accepts `explicit` and `all` and
/// returns -1 for anything else, which `git_protected_config()` turns into
/// `git_die_config_linenr()`. It is only consulted once the walk has found a git
/// directory itself, so a bad value refuses exactly the invocations that reach
/// that point.
///
/// Returns the exit code to leave with, or `None` to continue.
fn disallowed_bare_repository(sub: &str) -> Option<ExitCode> {
    // `setup_git_directory_gently_1` returns `GIT_DIR_EXPLICIT` before ever
    // reaching the bare check when `$GIT_DIR` names the repository.
    if std::env::var_os("GIT_DIR").is_some() {
        return None;
    }
    // A command that never runs setup never walks, so it never asks.
    if dispatch::SETUP_FREE_VERBS.contains(&sub) {
        return None;
    }
    let gentle = NO_SETUP_VERBS.contains(&sub);
    // `git_protected_config()`: system, global and command line, never the
    // repository's own file. Nothing to decide when the key is not set at all.
    let protected: Vec<config::ConfigValue> = config::walk_config_gently(None)
        .into_iter()
        .filter(|v| v.key == "safe.barerepository")
        .collect();
    if protected.is_empty() {
        return None;
    }
    let repo = crate::setup::discover().ok()?;
    let git_dir = std::fs::canonicalize(repo.path()).unwrap_or_else(|_| repo.path().to_owned());
    // `if (is_git_directory(dir->buf))` (setup.c:1673): the walk stands in a git
    // directory — a bare repository, or the inside of a `.git`.
    let in_git_dir = std::env::current_dir()
        .ok()
        .and_then(|cwd| std::fs::canonicalize(cwd).ok())
        .is_some_and(|cwd| cwd.starts_with(&git_dir));
    if repo.workdir().is_some() && !in_git_dir {
        return None;
    }
    // `get_allowed_bare_repo()`: every protected value in order, the first one the
    // callback refuses dying where it stands.
    let mut explicit = false;
    for v in &protected {
        match v.value.as_deref() {
            Some("explicit") => explicit = true,
            Some("all") => explicit = false,
            _ => {
                eprintln!("fatal: {}", v.origin.die_linenr(&v.key));
                return Some(ExitCode::from(128));
            }
        }
    }
    if !explicit || is_implicit_bare_repo(&git_dir) {
        return None;
    }
    if gentle {
        // `ls-remote` stays on the repository for the reason
        // `setup::dubious_ownership` gives.
        if sub != "ls-remote" {
            crate::setup::ignore_repository();
        }
        return None;
    }
    eprintln!(
        "fatal: cannot use bare repository '{}' (safe.bareRepository is 'explicit')",
        git_dir.display()
    );
    Some(ExitCode::from(128))
}

/// Port of setup.c's `is_implicit_bare_repo()`: the gitdir paths that are bare
/// without the user having made a bare repository — a work tree's own `.git`
/// directory, and the `$GIT_DIR` of a secondary worktree or of a submodule of a
/// non-bare superproject.
fn is_implicit_bare_repo(path: &std::path::Path) -> bool {
    if path.file_name().is_some_and(|n| n == ".git") {
        return true;
    }
    let text = path.to_string_lossy();
    text.contains("/.git/worktrees/") || text.contains("/.git/modules/")
}

/// Ensure a committer identity exists for reflog writes on paths that update refs
/// without making a commit — `fetch`/`pull` (remote-tracking reflogs) and
/// `receive-pack` (the pushed ref reflogs). For a *commit* git errors when
/// `user.name`/`user.email` are unset ("Please tell me who you are"), but for a
/// *reflog* it synthesizes a default from the system user and hostname and proceeds;
/// gix errors in both cases (its personas are cached at open, so an env override set
/// this late is never seen). Fill the reflog gap by injecting a synthesized
/// `user.name`/`user.email` into the repo's *in-memory* config — which `committer()`
/// falls back to — when nothing is configured. Nothing is written to disk, and a real
/// identity is left untouched, so `commit`'s own "who are you" behaviour is unchanged.
pub fn ensure_reflog_identity(repo: &mut gix::Repository) {
    // A configured identity (env or `user.*`, valid or not) is left as-is. The
    // author is looked at as well: a commit whose committer the environment gives in
    // full still defaults its author per field — `--author` keeps the default date —
    // the way `git_author_info()` does (ident.c:565-576).
    if repo.committer().is_some() && repo.author().is_some() {
        return;
    }
    // `fmt_ident()` defaults each field on its own (ident.c:468-503): a configured
    // `user.name` keeps its name and only the address is synthesized, and the other
    // way round. The default stands in for whichever role lacks its own value — a
    // `committer.email` alone leaves the author on `ident_default_email()` — so it is
    // injected as `user.<field>`, below every `<role>.<field>` and `GIT_<ROLE>_<FIELD>`,
    // whenever `user.<field>` itself is not configured.
    let resolved = |field: &str| repo.config_snapshot().string(format!("user.{field}").as_str()).is_some();
    let (name_missing, email_missing) = (!resolved("name"), !resolved("email"));
    // `ident_default_name()`/`ident_default_email()` (ident.c:162-189) compute nothing once
    // `set_ident()` read any `*.name`/`*.email` key (ident.c:610-671) — an `author.name`
    // alone leaves the committer's default name empty, which `fmt_ident()` replaces by the
    // login name (ident.c:507-516), and an `author.email` alone leaves its address empty.
    let config_given = |field: &str| {
        let cfg = repo.config_snapshot();
        ["author", "committer"].iter().any(|role| cfg.string(format!("{role}.{field}").as_str()).is_some())
    };
    let name = auto_name();
    let mut injected = gix::config::File::new(gix::config::file::Metadata::api());
    if name_missing {
        let display = if config_given("name") { &name.login } else { &name.display };
        let _ = injected.set_raw_value(&gix::config::tree::User::NAME, display.as_str());
    }
    if email_missing {
        // `git_default_email()`: the `EMAIL` environment variable outranks the
        // address built from the account and host, and is what most machines that
        // have no `user.email` actually go by.
        let email = if config_given("email") {
            String::new()
        } else {
            std::env::var("EMAIL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| auto_email(&name.login).0)
        };
        let _ = injected.set_raw_value(&gix::config::tree::User::EMAIL, email.as_str());
    }
    // Appended as its own `Source::Api` file, so [`prepare_fallback_ident`] can still
    // tell a synthesized field from a configured one. Committing the snapshot
    // rebuilds the cached personas so the injected identity takes effect.
    let mut cfg = repo.config_snapshot_mut();
    let _ = cfg.append(injected);
    let _ = cfg.commit();
}

/// `prepare_fallback_ident()` (ident.c:697-707), which `do_create_stash()` calls before
/// it writes a commit (builtin/stash.c:1521): every author and committer field that
/// neither the configuration nor the environment gives takes `name`/`email`, so a
/// stash made with no identity is `git stash <git@stash>` rather than the account's
/// synthesized default.
///
/// ```c
/// static void set_env_if(const char *key, const char *value, int *given, int bit)
/// {
///         if ((*given & bit) || getenv(key))
///                 return; /* nothing to do */
///         setenv(key, value, 0);
///         *given |= bit;
/// }
/// ```
///
/// `*given` holds what `set_ident()` recorded while the configuration was read: a
/// `user.<field>` sets the bit for both roles, an `<role>.<field>` for its own role
/// (ident.c:610-671). `EMAIL` does not count — only `ident_default_email()` sets the
/// bit for it, and nothing has asked for the default address yet. A field
/// [`ensure_reflog_identity`] synthesized is not configured either, so values from
/// `Source::Api` are not looked at. git sets the environment; the fallback goes into
/// the in-memory configuration instead, where the commits and reflog entries this
/// repository handle writes pick it up, and where a process that runs further
/// commands does not keep it.
/// `prepare_fallback_ident()`'s own half, `set_env_if()` exporting the fallback for every
/// field neither the configuration nor the environment gave, so the children a command runs
/// afterwards — `git stash push`'s `reset --hard` — log under it too. Run it after
/// [`prepare_fallback_ident`], whose test for a given field reads the same environment.
pub fn export_fallback_ident(repo: &gix::Repository, name: &str, email: &str) {
    let cfg = repo.config_snapshot();
    let configured = |key: String| {
        cfg.plumbing()
            .string_filter(key.as_str(), |meta| meta.source != gix::config::Source::Api)
            .is_some()
    };
    for (role, field, env, value) in [
        ("author", "name", "GIT_AUTHOR_NAME", name),
        ("author", "email", "GIT_AUTHOR_EMAIL", email),
        ("committer", "name", "GIT_COMMITTER_NAME", name),
        ("committer", "email", "GIT_COMMITTER_EMAIL", email),
    ] {
        if !configured(format!("{role}.{field}")) && !configured(format!("user.{field}")) && std::env::var_os(env).is_none() {
            std::env::set_var(env, value);
        }
    }
}

pub fn prepare_fallback_ident(repo: &mut gix::Repository, name: &str, email: &str) {
    let given = |role: &str, field: &str, env: &str| {
        let cfg = repo.config_snapshot();
        let configured = |key: String| {
            cfg.plumbing()
                .string_filter(key.as_str(), |meta| meta.source != gix::config::Source::Api)
                .is_some()
        };
        configured(format!("{role}.{field}"))
            || configured(format!("user.{field}"))
            || std::env::var_os(env).is_some()
    };
    let mut fallback = gix::config::File::new(gix::config::file::Metadata::api());
    for (role, field, env, value) in [
        ("author", "name", "GIT_AUTHOR_NAME", name),
        ("author", "email", "GIT_AUTHOR_EMAIL", email),
        ("committer", "name", "GIT_COMMITTER_NAME", name),
        ("committer", "email", "GIT_COMMITTER_EMAIL", email),
    ] {
        if !given(role, field, env) {
            let _ = fallback.set_raw_value_by(role, None, field, value);
        }
    }
    if fallback.sections().next().is_none() {
        return;
    }
    let mut cfg = repo.config_snapshot_mut();
    let _ = cfg.append(fallback);
    let _ = cfg.commit();
}

/// The account's login and display names, as `ident.c` reads them: the passwd
/// gecos field up to its first comma is the name git shows, and the login name
/// is what the auto address is built from.
struct AutoName {
    login: String,
    display: String,
}

fn auto_name() -> AutoName {
    let (login, gecos) = passwd_self();
    // `copy_gecos()` (ident.c:60-78) copies the field up to its first comma,
    // expanding `&` to the login name with its first letter capitalized, and
    // `ident_default_name()` trims the result.
    let display = copy_gecos(&gecos, &login);
    // `fmt_ident()` (ident.c:509-518): a gecos field that yields nothing falls
    // back to the login name itself.
    let display = if display.is_empty() { login.clone() } else { display };
    AutoName { login, display }
}

/// `copy_gecos()`: the gecos field up to its first comma, with each `&` replaced
/// by the login name capitalized, trimmed as `ident_default_name()` trims it.
fn copy_gecos(gecos: &str, login: &str) -> String {
    let mut name = String::new();
    for ch in gecos.chars().take_while(|&c| c != ',') {
        if ch == '&' {
            let mut chars = login.chars();
            if let Some(first) = chars.next() {
                name.extend(first.to_uppercase());
                name.push_str(chars.as_str());
            }
        } else {
            name.push(ch);
        }
    }
    name.trim().to_string()
}

/// `ident_default_name()` (ident.c:162-169): `user.name` as configured, computed
/// from the passwd gecos through `copy_gecos()` only when it is empty and none of
/// `user.name`, `author.name` or `committer.name` was read at all
/// (`IDENT_NAME_GIVEN`, ident.c:610-660). No login-name fallback; that is
/// `fmt_ident()`'s.
pub(crate) fn ident_default_name(user_name: String, name_given: bool) -> String {
    if name_given || !user_name.is_empty() {
        return user_name;
    }
    let (login, gecos) = passwd_self();
    copy_gecos(&gecos, &login)
}

/// `ident_default_email()` (ident.c:171-189): `user.email` as configured, or,
/// when it is empty and no `*.email` key was read (`IDENT_MAIL_GIVEN`), a
/// non-empty `EMAIL`, else the address built from the login and host name,
/// trimmed.
pub(crate) fn ident_default_email(user_email: String, mail_given: bool) -> String {
    ident_default_email_bogus(user_email, mail_given).0
}

/// [`ident_default_email`] with `default_email_is_bogus` beside it: set only when
/// the address was built from the account and a host name without a domain
/// (`copy_email()` → `add_domainname()`, ident.c:129-160), which `fmt_ident()`
/// refuses under `IDENT_STRICT` (ident.c:481-484).
pub(crate) fn ident_default_email_bogus(user_email: String, mail_given: bool) -> (String, bool) {
    if mail_given || !user_email.is_empty() {
        return (user_email, false);
    }
    match std::env::var("EMAIL").ok().filter(|e| !e.is_empty()) {
        Some(email) => (email.trim().to_string(), false),
        None => {
            let (addr, bogus) = auto_email(&auto_name().login);
            (addr.trim().to_string(), bogus)
        }
    }
}

/// `xgetpwuid_self()` (ident.c:41-58): this uid's `(pw_name, pw_gecos)`, or the
/// `("unknown", "Unknown")` stand-in git substitutes when there is no passwd
/// entry. git reads the account from the passwd database only — `USER` and
/// `LOGNAME` never take part — so an environment without them still yields the
/// same address stock git builds.
pub(crate) fn passwd_self() -> (String, String) {
    let pw = gix::sec::identity::passwd_self();
    (pw.name, pw.gecos)
}

/// `<login>@<domain>` the way `add_domainname()` builds it, and whether git
/// considers the result bogus.
///
/// A hostname that already carries a domain is used as-is; otherwise the
/// canonical name from the resolver is tried; when neither yields a domain git
/// appends `.(none)` and marks the address as *not* auto-detected — which is
/// what makes a `commit` on a domain-less machine refuse while its reflogs are
/// written with that same address.
fn auto_email(login: &str) -> (String, bool) {
    // `copy_email()` (ident.c:147-160) takes the host from `/etc/mailname`
    // (Debian) when `add_mailname_host()` reads a line from it, ahead of
    // `add_domainname()`.
    if let Some(host) = mailname_host() {
        return (format!("{login}@{host}"), false);
    }
    let host = hostname().unwrap_or_else(|| "(none)".to_string());
    if host.contains('.') {
        return (format!("{login}@{host}"), false);
    }
    match canonical_hostname(&host) {
        Some(fqdn) if fqdn.contains('.') => (format!("{login}@{fqdn}"), false),
        _ => (format!("{login}@{host}.(none)"), true),
    }
}

/// `add_mailname_host()` (ident.c:80-101): the first line of `/etc/mailname`, or
/// `None` when it cannot be opened or holds no line. `fopen_or_warn()` is
/// silent for a missing file and warns for any other failure to open it
/// (wrapper.c:479-498); a read error after a successful open warns as
/// `warning_errno()` does.
fn mailname_host() -> Option<String> {
    use std::io::BufRead;
    const PATH: &str = "/etc/mailname";
    let file = match std::fs::File::open(PATH) {
        Ok(file) => file,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => return None,
        Err(e) => {
            eprintln!("warning: unable to access '{PATH}': {}", crate::external::strerror(&e));
            return None;
        }
    };
    let mut line = Vec::new();
    match std::io::BufReader::new(file).read_until(b'\n', &mut line) {
        Ok(0) => None,
        Ok(_) => {
            // `strbuf_getline()`: the LF and a CR before it are dropped.
            if line.last() == Some(&b'\n') {
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
            }
            Some(String::from_utf8_lossy(&line).into_owned())
        }
        Err(e) => {
            eprintln!("warning: cannot read {PATH}: {}", crate::external::strerror(&e));
            None
        }
    }
}

/// The resolver's canonical name for `host` (`getaddrinfo` with `AI_CANONNAME`),
/// which is how git finds a domain for a short hostname.
fn canonical_hostname(host: &str) -> Option<String> {
    let c_host = std::ffi::CString::new(host).ok()?;
    let hints = libc::addrinfo {
        ai_flags: libc::AI_CANONNAME,
        ai_family: libc::AF_UNSPEC,
        ai_socktype: 0,
        ai_protocol: 0,
        ai_addrlen: 0,
        ai_canonname: std::ptr::null_mut(),
        ai_addr: std::ptr::null_mut(),
        ai_next: std::ptr::null_mut(),
    };
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `c_host` outlives the call, `hints` is fully initialized, and the
    // list `res` points at is freed before returning.
    let rc = unsafe { libc::getaddrinfo(c_host.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 || res.is_null() {
        return None;
    }
    let canon = unsafe { (*res).ai_canonname };
    let out = if canon.is_null() {
        None
    } else {
        unsafe { std::ffi::CStr::from_ptr(canon) }.to_str().ok().map(str::to_string)
    };
    unsafe { libc::freeaddrinfo(res) };
    out
}

/// git's identity rules for a command that writes a **commit or tag object**.
///
/// `fmt_ident()` fills each half the user did not give — the name from the
/// system account, the email from `<user>@<host>` — and only refuses when
/// `user.useConfigOnly` turns that auto-detection off. The refusal is a block of
/// advice and `fatal: no <field> was given and auto-detection is disabled`,
/// exit 128, with the missing *email* reported ahead of a missing name.
///
/// `role` is the word git heads the block with: `Author` for the commit-shaped
/// commands (`commit`, `notes`, `commit-tree`) and `Committer` for `tag`.
/// Commands that write an object *without* the strict check — `git stash` makes
/// a commit under `user.useConfigOnly` just fine — want
/// [`ensure_reflog_identity`] instead.
///
/// Returns the exit code to hand back when git would refuse; `None` means the
/// identity is settled and the caller proceeds.
pub fn ensure_object_identity(repo: &mut gix::Repository, role: &str) -> Option<std::process::ExitCode> {
    let env_set = |key: &str| std::env::var_os(key).is_some_and(|v| !v.is_empty());
    let cfg = repo.config_snapshot();
    let cfg_set = |key: &str| cfg.string(key).is_some_and(|v| !v.is_empty());
    let upper = role.to_uppercase();
    // git reads `GIT_<ROLE>_NAME`/`_EMAIL` ahead of the config, and `EMAIL` as a
    // last resort for the address alone.
    let name = env_set(&format!("GIT_{upper}_NAME")) || cfg_set("user.name");
    // `EMAIL` is a fallback, not a setting: `user.useConfigOnly` refuses over a
    // missing `user.email` even on a machine that exports one.
    let email_configured = env_set(&format!("GIT_{upper}_EMAIL")) || cfg_set("user.email");
    let email = email_configured || env_set("EMAIL");
    let use_config_only = cfg.boolean("user.useConfigOnly").unwrap_or(false);
    drop(cfg);

    if name && email_configured {
        return None;
    }
    if use_config_only {
        let missing = if !email_configured { "email" } else { "name" };
        identity_advice(role);
        eprintln!("fatal: no {missing} was given and auto-detection is disabled");
        return Some(std::process::ExitCode::from(128));
    }
    if name && email {
        return None;
    }
    // The address git would auto-detect, and whether it counts as detected at
    // all: on a machine whose hostname carries no domain it does not, and that
    // is what a strict command refuses over.
    let auto = auto_name();
    let (auto_addr, bogus) = auto_email(&auto.login);
    if !email && bogus {
        identity_advice(role);
        eprintln!("fatal: unable to auto-detect email address (got '{auto_addr}')");
        return Some(std::process::ExitCode::from(128));
    }
    ensure_reflog_identity(repo);
    None
}

/// The refusals of `fmt_ident()` under `IDENT_STRICT` (ident.c:456-542), for a
/// caller that asks only whether the identity is usable — `cmd_merge`'s bare
/// `git_committer_info(IDENT_STRICT)` (builtin/merge.c:1722, 1764), whose result
/// is thrown away.
///
/// `role` is `Author` or `Committer`, the word `ident_env_hint()` heads its
/// block with; it also picks `GIT_<ROLE>_NAME`/`_EMAIL`/`_DATE` and the
/// `<role>.name`/`<role>.email` config. Each check stands where `fmt_ident()`
/// makes it:
///
/// * the email: the environment variable (set, even empty, is given), then
///   `<role>.email`, then — unless `user.useConfigOnly` refuses an identity no
///   `*.email` key gave — `ident_default_email()`, refused when the address it
///   built from the account and host is bogus;
/// * the name, the same way through `ident_default_name()`, then an empty name
///   and a name made only of `crud()` characters;
/// * `GIT_<ROLE>_DATE`, which `parse_date()` must accept.
///
/// `default_name_is_bogus` — a uid with no passwd entry — is not modelled:
/// [`passwd_self`] substitutes `unknown`/`Unknown` without saying it did.
///
/// The verdict depends only on the environment and the config, so a caller that
/// goes on to inject a reflog identity ([`ensure_reflog_identity`]) takes it
/// first and reports it, through [`IdentRefusal::die`], where git calls
/// `fmt_ident()`. `None` means the identity would be formatted.
pub fn fmt_ident_strict(repo: &gix::Repository, role: &str) -> Option<IdentRefusal> {
    let upper = role.to_uppercase();
    let lower = role.to_lowercase();
    let env = |key: &str| std::env::var_os(key).map(|v| v.to_string_lossy().into_owned());
    let cfg = repo.config_snapshot();
    let cfg_str = |key: &str| cfg.string(key).map(|v| v.to_string());
    // `set_ident()` (ident.c:610-675): any of the three `*.email` keys, or of the
    // three `*.name` keys, marks `ident_config_given`, even with an empty value.
    let given = |field: &str| ["user", "author", "committer"].iter().any(|s| cfg.string(&format!("{s}.{field}")).is_some());
    let mail_given = given("email");
    let name_given = given("name");
    let use_config_only = cfg.boolean("user.useConfigOnly").unwrap_or(false);
    let die = |hint: bool, msg: String| {
        Some(IdentRefusal {
            role: hint.then(|| role.to_string()),
            msg,
            date: false,
        })
    };

    // `if (!email) { … git_<role>_email.len … }`: an empty `<role>.email` is no
    // email at all, where an empty environment variable is one.
    let email = match env(&format!("GIT_{upper}_EMAIL")).or_else(|| cfg_str(&format!("{lower}.email")).filter(|s| !s.is_empty())) {
        Some(email) => email,
        None => {
            if use_config_only && !mail_given {
                return die(true, "no email was given and auto-detection is disabled".into());
            }
            // `ident_default_email()` (ident.c:171-189) computes only when no
            // `*.email` key was read and `user.email` is empty; otherwise it
            // answers `git_default_email`, which is `user.email` or empty.
            let user_email = cfg_str("user.email").unwrap_or_default();
            if mail_given || !user_email.is_empty() {
                user_email
            } else if let Some(email) = env("EMAIL").filter(|s| !s.is_empty()) {
                email.trim().to_string()
            } else {
                let (addr, bogus) = auto_email(&auto_name().login);
                let addr = addr.trim().to_string();
                if bogus {
                    return die(true, format!("unable to auto-detect email address (got '{addr}')"));
                }
                addr
            }
        }
    };

    let (name, using_default) =
        match env(&format!("GIT_{upper}_NAME")).or_else(|| cfg_str(&format!("{lower}.name")).filter(|s| !s.is_empty())) {
            Some(name) => (name, false),
            None => {
                if use_config_only && !name_given {
                    return die(true, "no name was given and auto-detection is disabled".into());
                }
                // `ident_default_name()` (ident.c:162-169): `copy_gecos()` of the
                // passwd entry, trimmed, unless a `*.name` key was read.
                let user_name = cfg_str("user.name").unwrap_or_default();
                if name_given || !user_name.is_empty() {
                    (user_name, true)
                } else {
                    let (login, gecos) = passwd_self();
                    (copy_gecos(&gecos, &login), true)
                }
            }
        };
    if name.is_empty() {
        return die(using_default, format!("empty ident name (for <{email}>) not allowed"));
    }
    // `has_non_crud()` over `crud()` (ident.c:203-223).
    let crud = |c: u8| c <= 32 || b",:;<>\"\\'".contains(&c);
    if name.bytes().all(crud) {
        return die(false, format!("name consists only of disallowed characters: {name}"));
    }
    ident_date_strict(role)
}

/// The date half of [`fmt_ident_strict`]: `fmt_ident()`'s `want_date` arm, which
/// `die()`s when `parse_date()` refuses the `date_str` it was handed
/// (ident.c:531-536). A caller that hands `fmt_ident()` a date of its own instead
/// of `GIT_<ROLE>_DATE` — `git commit --date`, or the date of the commit an
/// `--amend`/`-C` reuses — never meets it.
pub fn ident_date_strict(role: &str) -> Option<IdentRefusal> {
    let date = std::env::var_os(format!("GIT_{}_DATE", role.to_uppercase()))?;
    let date = date.to_string_lossy();
    if date.is_empty() || crate::date::parse_date_basic(&date).is_some() {
        return None;
    }
    Some(IdentRefusal {
        role: None,
        msg: format!("invalid date format: {date}"),
        date: true,
    })
}

/// The verdicts of `write_commit_tree()`'s `git_author_info(IDENT_STRICT)` and
/// `git_committer_info(IDENT_STRICT)` (commit.c:1709-1714), judged once per process.
static COMMIT_IDENTS: std::sync::OnceLock<(Option<IdentRefusal>, Option<IdentRefusal>)> =
    std::sync::OnceLock::new();

/// Judge the identity every `commit_tree()` of this process is written with, then
/// inject the defaults the objects and reflogs carry ([`ensure_reflog_identity`]).
///
/// Like [`fmt_ident_strict`] the verdict reads only the environment and the
/// configuration, so it has to be taken before anything is injected — the first call
/// of the process takes it, and a command run in-process by another (a pick under a
/// rebase, a stash under a merge) keeps that verdict. [`commit_tree_refusal`] reports
/// it where git calls `commit_tree()`.
pub fn settle_commit_identity(repo: &mut gix::Repository) {
    COMMIT_IDENTS.get_or_init(|| (fmt_ident_strict(repo, "Author"), fmt_ident_strict(repo, "Committer")));
    ensure_reflog_identity(repo);
}

/// What `commit_tree_extended()` dies over, if anything: an unusable author is
/// reported ahead of an unusable committer, the order `write_commit_tree()` asks in
/// (commit.c:1709-1714). `author_given` is a caller that hands `commit_tree()` an
/// author of its own — an `--amend`, or a pick reusing the original commit's — which
/// skips the first lookup. `None` before [`settle_commit_identity`] ran.
pub fn commit_tree_refusal(author_given: bool) -> Option<&'static IdentRefusal> {
    let (author, committer) = commit_ident_verdicts();
    match author {
        Some(refusal) if !author_given => Some(refusal),
        _ => committer,
    }
}

/// The author and the committer verdict of [`settle_commit_identity`] apart, for a
/// command that asks for each at its own point (`git commit`). Both `None` before it
/// ran.
pub fn commit_ident_verdicts() -> (Option<&'static IdentRefusal>, Option<&'static IdentRefusal>) {
    match COMMIT_IDENTS.get() {
        Some((author, committer)) => (author.as_ref(), committer.as_ref()),
        None => (None, None),
    }
}

/// git's `committer_ident_sufficiently_given()` (ident.c:591-603): whether
/// `IDENT_MAIL_GIVEN` is in `committer_ident_explicitly_given`, i.e. the committer's
/// address was given rather than worked out from the account and host.
///
/// The bit comes from `GIT_COMMITTER_EMAIL` being set at all, even empty
/// (`getenv()`, ident.c:582-583), from a `committer.email` or `user.email` key
/// (`set_ident()`, ident.c:642-650, :663-671), and from `EMAIL` when
/// `ident_default_email()` took it (ident.c:173-179) — which it computes only
/// while no `*.email` key was read. The fields [`ensure_reflog_identity`] and
/// [`prepare_fallback_ident`] inject live in `Source::Api` files and were given by
/// nobody, so they do not count.
pub fn committer_ident_sufficiently_given(repo: &gix::Repository) -> bool {
    let cfg = repo.config_snapshot();
    let configured = |key: &str| {
        cfg.plumbing()
            .string_filter(key, |meta| meta.source != gix::config::Source::Api)
            .is_some()
    };
    if std::env::var_os("GIT_COMMITTER_EMAIL").is_some()
        || configured("committer.email")
        || configured("user.email")
    {
        return true;
    }
    !configured("author.email") && std::env::var_os("EMAIL").is_some_and(|v| !v.is_empty())
}

/// The ` Committer:` part of `print_commit_summary()` (sequencer.c:1453-1460),
/// as the text that follows the ` Date:` line: nothing when
/// [`committer_ident_sufficiently_given`], otherwise ` Committer: <ident>` and,
/// under `advice.implicitIdentity`, `implicit_ident_advice()` on its own lines. The
/// format's terminator closes the advice with the blank line before the stat.
pub fn summary_committer_block(repo: &gix::Repository, committer_ident: &str) -> String {
    if committer_ident_sufficiently_given(repo) {
        return String::new();
    }
    let mut out = format!(" Committer: {committer_ident}\n");
    if crate::advice::Advice::ImplicitIdentity.enabled_in(repo) {
        out.push_str(implicit_ident_advice());
        out.push('\n');
    }
    out
}

/// `implicit_ident_advice()` (sequencer.c:1374-1413): the `config` wording when
/// `~/.gitconfig` or `$XDG_CONFIG_HOME/git/config` (else `~/.config/git/config`)
/// exists, the `--edit` wording otherwise.
fn implicit_ident_advice() -> &'static str {
    const NOCONFIG: &str = "Your name and email address were configured automatically based\n\
on your username and hostname. Please check that they are accurate.\n\
You can suppress this message by setting them explicitly. Run the\n\
following command and follow the instructions in your editor to edit\n\
your configuration file:\n\
\n\
\x20   git config --global --edit\n\
\n\
After doing this, you may fix the identity used for this commit with:\n\
\n\
\x20   git commit --amend --reset-author\n";
    const CONFIG: &str = "Your name and email address were configured automatically based\n\
on your username and hostname. Please check that they are accurate.\n\
You can suppress this message by setting them explicitly:\n\
\n\
\x20   git config --global user.name \"Your Name\"\n\
\x20   git config --global user.email you@example.com\n\
\n\
After doing this, you may fix the identity used for this commit with:\n\
\n\
\x20   git commit --amend --reset-author\n";
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let user_config = home.as_ref().map(|h| h.join(".gitconfig"));
    // `xdg_config_home_for()` (path.c:1545-1560).
    let xdg_config = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => Some(std::path::PathBuf::from(dir).join("git/config")),
        None => home.as_ref().map(|h| h.join(".config/git/config")),
    };
    let exists = |p: &Option<std::path::PathBuf>| p.as_ref().is_some_and(|p| p.exists());
    if exists(&user_config) || exists(&xdg_config) {
        CONFIG
    } else {
        NOCONFIG
    }
}

/// How [`fmt_ident_strict`] found the identity unusable: the `die()` message, and
/// the role `ident_env_hint()` heads its advice with when the death prints one.
#[derive(Clone)]
pub struct IdentRefusal {
    role: Option<String>,
    msg: String,
    /// The refusal is [`ident_date_strict`]'s: the name and the email passed.
    date: bool,
}

impl IdentRefusal {
    /// Whether only the date was refused, which a caller supplying its own date
    /// never reaches.
    pub fn is_date(&self) -> bool {
        self.date
    }

    /// Print what `fmt_ident()` prints on its way out and answer `die()`'s 128.
    pub fn die(&self) -> std::process::ExitCode {
        if let Some(role) = &self.role {
            identity_advice(role);
        }
        eprintln!("fatal: {}", self.msg);
        std::process::ExitCode::from(128)
    }

    /// [`die`](Self::die) for a caller that unwinds through `Result`: the advice is
    /// printed now and the `fatal:` line by whoever reports the error.
    pub fn into_fatal(self) -> anyhow::Error {
        if let Some(role) = &self.role {
            identity_advice(role);
        }
        crate::fatal::die(self.msg)
    }
}

/// The block `fmt_ident()` prints before it gives up, verbatim.
pub(crate) fn identity_advice(role: &str) {
    eprintln!(
        "{role} identity unknown\n\n\
         *** Please tell me who you are.\n\n\
         Run\n\n\
         \x20 git config --global user.email \"you@example.com\"\n\
         \x20 git config --global user.name \"Your Name\"\n\n\
         to set your account's default identity.\n\
         Omit --global to set the identity only in this repository.\n"
    );
}

/// The machine's hostname (`gethostname`), for the synthesized reflog identity.
fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..end]).ok().filter(|s| !s.is_empty()).map(str::to_string)
}

/// The exec-path `git --exec-path` reports: `$GIT_EXEC_PATH` when set, else the zvcs
/// bin directory where the shadow's `git-*` helper symlinks live (`$HOME/.zvcs/bin`).
/// Unlike stock git's `libexec/git-core`, the shadow serves every `git-*` helper from
/// one binary, so that install dir is the honest answer.
pub(crate) fn exec_path() -> String {
    if let Ok(p) = std::env::var("GIT_EXEC_PATH") {
        if !p.is_empty() {
            return p;
        }
    }
    format!("{}/bin", system_prefix())
}

/// `system_prefix()` for a build without `RUNTIME_PREFIX` (exec-cmd.c:275-278),
/// which is every Unix build: config.mak.uname sets `RUNTIME_PREFIX` only in its
/// Windows toolchain blocks (:512, :719). git answers with its compiled-in
/// `prefix`; this port is installed per user under `$HOME/.zvcs`, so that is the
/// prefix it answers with, and the directory [`exec_path`] names sits beneath it.
pub(crate) fn system_prefix() -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() => format!("{h}/.zvcs"),
        _ => ".zvcs".to_string(),
    }
}

/// `system_path()` (exec-cmd.c:290-299): an absolute `path` is returned as it
/// stands, anything else is `"%s/%s"` of [`system_prefix`] and `path`. It never
/// fails, which is why `interpolate_path()` can hand it `%(prefix)/` unguarded
/// (path.c:706-707). The join is textual, so an empty `path` keeps the trailing
/// slash: stock's `config --type=path` prints `%(prefix)/` as `<prefix>/`.
pub(crate) fn system_path(path: &str) -> String {
    if std::path::Path::new(path).is_absolute() {
        path.to_string()
    } else {
        format!("{}/{path}", system_prefix())
    }
}

/// Record one command-line configuration override and publish it:
/// `git_config_push_split_parameter()` (config.c:449-467, git v2.56.0) appends it to
/// `GIT_CONFIG_PARAMETERS`, and that is the only place it goes. Every configuration
/// read in this process, and in every child it starts, takes it from there
/// (`git_config_from_parameters()`, config.c:731-790, which `gix-config`'s
/// `File::from_env()` ports) once, after the inherited `GIT_CONFIG_COUNT` entries,
/// spelled as typed, and a valueless `-c <name>` as the implicit `true`.
///
/// The `overrides` list is kept for [`validate_config_overrides`], which is
/// where git's own diagnostics for a malformed key are produced.
fn push_config_override(overrides: &mut Vec<ConfigOverride>, over: ConfigOverride) {
    export_config_parameter(&over);
    overrides.push(over);
}

/// Append one override to `GIT_CONFIG_PARAMETERS`, the channel git itself
/// exports so children inherit what the parent was run with
/// (`git_config_push_split_parameter`, config.c).
///
/// The port reads this on startup ([`inherit_config_parameters`]) and now
/// writes it too, which is what carries a valueless `-c` across a process
/// boundary — the environment triple cannot hold one. The spelling is git's:
/// each entry single-quoted, `'\''` for an embedded quote, entries separated by
/// a space, and a key with no value written as `'key'`.
fn export_config_parameter(over: &ConfigOverride) {
    let mut out = std::env::var("GIT_CONFIG_PARAMETERS").unwrap_or_default();
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(&sq_quote(&over.key));
    // git writes the `=` either way: `'a.b'='c'` for a value, `'d.e'=` for a
    // bare key. Both spellings read back the same (a trailing `=` with nothing
    // after it is still "no value"), but this is the one stock produces.
    out.push('=');
    if let Some(value) = &over.value {
        out.push_str(&sq_quote(value));
    }
    std::env::set_var("GIT_CONFIG_PARAMETERS", out);
}

/// `git_config_push_parameter()` (config.c:466-501): split `text` at its first `=` —
/// the value is kept intact rather than the key — and append the pair to
/// `GIT_CONFIG_PARAMETERS`, so every child started afterwards reads it as if it had
/// been given `-c`. A `text` with no `=` is the bool-only form. The running process'
/// own configuration is untouched, as in the C.
pub(crate) fn git_config_push_parameter(text: &str) {
    let (key, value) = match text.split_once('=') {
        Some((key, value)) => (key, Some(value.to_string())),
        None => (text, None),
    };
    export_config_parameter(&ConfigOverride { key: key.to_string(), value });
}

/// `sq_quote_buf()` (quote.c:28-48): wrap in single quotes, and spell each embedded
/// `'` or `!` (`need_bs_quote()`, quote.c:11-14) as `'\<c>'`: close the run, the
/// escaped character, reopen.
fn sq_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' || c == '!' {
            out.push_str("'\\");
            out.push(c);
            out.push('\'');
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Apply the configuration a parent process handed down in
/// `GIT_CONFIG_PARAMETERS`.
///
/// This is git's *other* command-line-config channel and the one it exports:
/// `git -c a.b=c <verb>` re-exports `'a.b'='c'` to every child, so a hook, a
/// filter, an `!`-alias or a `submodule foreach` body inherits the settings the
/// parent was run with.
///
/// The grammar is `sq_dequote_step()` applied in a loop
/// (`parse_config_env_list`, config.c). Each entry is a single-quoted key,
/// optionally followed by `=` and a single-quoted value; `'\''` inside a quoted
/// run is a literal quote. Measured against stock 2.55.0, all four spellings
/// below are accepted and the first three mean the same thing:
///
/// ```text
/// 'user.useConfigOnly'            -> true
/// 'user.useConfigOnly'=           -> true   (a bare `=` is still no value)
/// 'user.useConfigOnly'='true'     -> true
/// 'user.useConfigOnly=true'       -> true   (the whole pair inside one run)
/// ```
///
/// A malformed list is git's `error: bogus format in GIT_CONFIG_PARAMETERS`.
/// Everything parsed before the malformed entry is kept, as in the C, which
/// pushes each parameter as it reads it.
/// Set once a `GIT_CONFIG_PARAMETERS` entry does not parse, so the deferred
/// command-line-config check turns it into the `die()` git raises.
///
/// ```c
/// if (!opts->ignore_cmdline && git_config_from_parameters(fn, data) < 0)
///         die(_("unable to parse command-line config"));
/// ```
///
/// (`config_with_options()`, config.c:1601-1602.) `parse_config_env_list()`'s
/// `error()` returns -1 all the way up, so a malformed list is fatal the first time
/// configuration is read — not, as this port had it, a line on stderr followed by the
/// command carrying on with whatever parsed before it.
static BOGUS_CONFIG_PARAMETERS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn bogus_config_parameters() {
    eprintln!("error: bogus format in GIT_CONFIG_PARAMETERS");
    BOGUS_CONFIG_PARAMETERS.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn inherit_config_parameters(overrides: &mut Vec<ConfigOverride>) {
    let Ok(raw) = std::env::var("GIT_CONFIG_PARAMETERS") else { return };
    let mut rest = raw.as_str();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return;
        }
        let Some((key, after)) = sq_dequote_step(rest) else {
            bogus_config_parameters();
            return;
        };
        // ```c
        // if (!cur || isspace(*cur)) {
        //         /* old-style 'key=value' */
        //         if (git_config_parse_parameter(key, fn, data) < 0) return -1;
        // } else if (*cur == '=') {
        //         /* new-style 'key'='value' */
        //         …
        // } else {
        //         return error(_("bogus format in %s"), CONFIG_DATA_ENVIRONMENT);
        // }
        // ```
        //
        // (`parse_config_env_list()`, config.c:679-725.) Which form this is decides
        // whether the key may contain an `=`: only the old style splits the quoted run at
        // its first `=` (`git_config_push_parameter()`, config.c:466-501), so
        // `'key.with=equals.newbool'=` is one whole key with no value, while
        // `'key.with=equals.oldbool'` is `key.with` set to `equals.oldbool`.
        let (key, value, next) = match after.chars().next() {
            None => (key, None, after),
            Some(c) if c.is_whitespace() => (key, None, after),
            Some('=') => {
                let tail = &after[1..];
                match tail.chars().next() {
                    // `'key'='value'`: a quoted value, which must be followed by
                    // whitespace or the end of the list.
                    Some('\'') => {
                        let Some((value, next)) = sq_dequote_step(tail) else {
                            bogus_config_parameters();
                            return;
                        };
                        if !next.is_empty() && !next.starts_with(char::is_whitespace) {
                            bogus_config_parameters();
                            return;
                        }
                        (key, Some(value), next)
                    }
                    // `'key'=` — the implicit bool, git's NULL value.
                    None => (key, None, tail),
                    Some(c) if c.is_whitespace() => (key, None, tail),
                    Some(_) => {
                        bogus_config_parameters();
                        return;
                    }
                }
            }
            // A closing quote followed by anything else is not a form git knows.
            Some(_) => {
                bogus_config_parameters();
                return;
            }
        };
        // The old-style spelling puts the whole pair inside one quoted run.
        let (key, value) = match value {
            None if !after.starts_with('=') => match key.split_once('=') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (key, None),
            },
            _ => (key, value),
        };
        // Already in the environment, where every configuration read takes it from
        // (`File::from_env()`); it is recorded only for the diagnostics.
        overrides.push(ConfigOverride { key, value });
        rest = next;
    }
}

/// One single-quoted run, dequoted: `sq_dequote_step()` (quote.c). Returns the
/// unquoted text and the rest of the input, or `None` when the run does not
/// start with a quote or is never closed. Inside a run, `'\''` is a literal
/// quote — the only escape the format has.
fn sq_dequote_step(src: &str) -> Option<(String, &str)> {
    let mut rest = src.strip_prefix('\'')?;
    let mut out = String::new();
    loop {
        let end = rest.find('\'')?;
        out.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        // A closing quote followed by `\'` or `\!` and a quote re-opens the run with
        // that character (`need_bs_quote()`, quote.c:146-157); anything else ends it.
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0] == b'\\' && matches!(b[1], b'\'' | b'!') && b[2] == b'\'' {
            out.push(b[1] as char);
            rest = &rest[3..];
        } else {
            return Some((out, rest));
        }
    }
}

#[cfg(test)]
mod config_parameters_tests {
    use super::sq_dequote_step;

    /// The one escape the format has: `'\''` is a literal quote inside a run.
    #[test]
    fn dequotes_a_run_and_its_escapes() {
        assert_eq!(sq_dequote_step("'plain' rest"), Some(("plain".into(), " rest")));
        assert_eq!(sq_dequote_step("'has space'"), Some(("has space".into(), "")));
        // `it's me`, as git writes it.
        assert_eq!(sq_dequote_step(r"'it'\''s me'"), Some(("it's me".into(), "")));
        // The trailing text is handed back so the caller can read `=` after it.
        assert_eq!(sq_dequote_step("'a.b'='c'"), Some(("a.b".into(), "='c'")));
    }

    /// A run that never opens or never closes is the `bogus format` case.
    #[test]
    fn refuses_an_unquoted_or_unterminated_run() {
        assert_eq!(sq_dequote_step("bare.key=1"), None);
        assert_eq!(sq_dequote_step("'never closed"), None);
        assert_eq!(sq_dequote_step(""), None);
    }
}

/// The current session key for attributing operations to an agent: `ZVCS_SESSION`
/// if set (export `ZVCS_SESSION=$$` per shell), else the parent process id. Used
/// by claims, job submission, and the op ledger.
pub fn session_key() -> String {
    // Treat a set-but-EMPTY `ZVCS_SESSION` as unset. `env::var` returns `Ok("")`
    // for it, which would otherwise collapse every such shell to the one session
    // key `""` — cross-session claim release / false "already mine".
    std::env::var("ZVCS_SESSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("pid-{}", std::os::unix::process::parent_id()))
}

/// Print (once) any unnotified failed autonomous jobs for the current repo, then
/// mark them notified. Cheap no-op when there is no ledger or no failures; never
/// creates the ledger (only reads/updates one the daemon already made).
fn surface_pending_failures() {
    if !db::db_path().exists() {
        return;
    }
    let Ok(repo) = crate::setup::discover() else {
        return;
    };
    let git_dir = match repo.git_dir().canonicalize() {
        Ok(p) => p,
        Err(_) => return,
    };
    // Read with the cheap RO handle: this runs on EVERY git invocation across all
    // concurrent instances, and the common case is zero pending failures. Opening
    // RW here would replay the whole schema DDL and take a write lock every time,
    // purely to run a SELECT. Only take the RW handle when there is something to
    // clear.
    let Ok(conn) = db::open_ro() else {
        return;
    };
    let Ok(pending) = db::pending_failures(&conn, &git_dir) else {
        return;
    };
    if pending.is_empty() {
        return;
    }
    let ids: Vec<i64> = pending.iter().map(|(id, _, _)| *id).collect();
    for (_, kind, reason) in &pending {
        if reason.is_empty() {
            eprintln!("zvcs: {kind} failed");
        } else {
            eprintln!("zvcs: {kind} failed: {reason}");
        }
    }
    if let Ok(wconn) = db::open_rw() {
        let _ = db::mark_notified(&wconn, &ids);
    }
}
