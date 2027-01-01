//! Client-side hook execution — the veto/notify hooks git runs around commits,
//! merges, pushes and rebases (`pre-commit`, `commit-msg`, `pre-push`,
//! `pre-rebase`, `pre-merge-commit`, `post-commit`, `post-merge`, …).
//!
//! The hooks for an event are every `hook.<friendly-name>.command` configured
//! for it, run through the shell, followed by the executable file
//! `<hooks-dir>/<event>` (`core.hooksPath` or `<git-dir>/hooks`) — git's
//! `list_hooks()` (hook.c:536-553). Each runs at the top of the work tree with `GIT_PREFIX`
//! naming the directory the command was typed in, its stdout pointed at stderr
//! (`hook.h:174`; `pre-push` alone keeps them apart, `transport.c:1411`), and —
//! for hooks that receive one — a payload on stdin. A non-zero exit aborts the
//! operation that invoked it. `GIT_DIR` is exported only when git itself would
//! have exported it; see [`git_dir_env`].
//!
//! The commit hooks additionally get `GIT_INDEX_FILE` naming the index that
//! commit is being built from (`commit.c:1994`), which is not always the
//! repository's own; [`run_with_env`] carries it, and reports back whether a hook
//! was there to run at all, because `git commit` re-reads that index afterwards
//! precisely when one was (`builtin/commit.c:1101-1109`).
//!
//! This is git's `find_hook()` (`hook.c:26-64`) plus the `git_path()` machinery
//! it leans on (`path.c:387-431`), and it is the single lookup every hook site in
//! zvcs goes through — `git hook` included — so the path git would name and the
//! path zvcs stats can never drift apart.

use anyhow::Result;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Locate `<hooks-dir>/<event>`, returning it only when it exists and is
/// executable. A present-but-non-executable file draws git's `advice.ignoredHook`
/// hint (`hook.c:48-62`), once per hook name per process.
pub(crate) fn find(repo: &gix::Repository, event: &str) -> Result<Option<PathBuf>> {
    let (path, shown) = paths(repo, event)?;
    let Ok(meta) = std::fs::metadata(&path) else {
        return Ok(None);
    };
    // `find_hook()` asks `access(path, X_OK)` and nothing else (`hook.c:38`), so a
    // *directory* named `hooks/<event>` passes the test — 0755 carries the execute
    // bits — and is handed to `start_command()`, which then fails to exec it. git
    // reports that failure rather than quietly behaving as though no hook existed,
    // so this must not filter directories out.
    if meta.permissions().mode() & 0o111 != 0 {
        return Ok(Some(path));
    }
    // `hook.c` bakes the disable sentence into the message and calls plain
    // `advise()`, so there is no `Disable this message with …` trailer — but the
    // call *is* behind `advice_enabled()`, which `GIT_ADVICE=0` also squelches,
    // and behind a `string_list` of names already advised about, so a hook looked
    // up repeatedly in one process (receive-pack runs `update` once per ref) is
    // still only reported once.
    if !crate::advice::Advice::IgnoredHook.enabled_in(repo) {
        return Ok(None);
    }
    if !advise_once(event) {
        return Ok(None);
    }
    crate::advice::print_hint(&format!(
        "The '{shown}' hook was ignored because it's not set as executable.\n\
         You can disable this warning with `git config set advice.ignoredHook false`."
    ));
    Ok(None)
}

/// `hook.c:50-53`'s `advise_given` string list: true the first time this process
/// is asked about `event`, false afterwards.
fn advise_once(event: &str) -> bool {
    ADVISED
        .get_or_init(Default::default)
        .lock()
        .map(|mut s| s.insert(event.to_owned()))
        .unwrap_or(true)
}

static ADVISED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

/// Run `f` as the `git commit` child git starts for it (`run_git_commit()`,
/// sequencer.c:1133-1175), which zvcs runs in process: the child begins with an
/// empty `advise_given` list (hook.c:50-53) and its own hook config cache
/// (hook.c:453-477), so it repeats the hints and warnings its parent has
/// already printed. The parent's state is back in place afterwards.
pub(crate) fn as_child_process<T>(f: impl FnOnce() -> T) -> T {
    let take = || ADVISED.get_or_init(Default::default).lock().map(|mut s| std::mem::take(&mut *s)).ok();
    let parent = take();
    let out = crate::porcelain::hook::with_fresh_config_cache(f);
    if let (Some(parent), Ok(mut s)) = (parent, ADVISED.get_or_init(Default::default).lock()) {
        *s = parent;
    }
    out
}

/// [`as_child_process`] for a command git really runs as a child: a `die()` in it is reported
/// and ends the child alone, and its status is what `run_command()` hands the caller. A lock
/// the child cannot take is its `die()` too, not contention for the dispatcher to queue the
/// whole parent on.
pub(crate) fn as_exiting_child(
    f: impl FnOnce() -> Result<std::process::ExitCode>,
) -> Result<std::process::ExitCode> {
    use crate::fatal;
    let status = |code: u8| Ok(std::process::ExitCode::from(code));
    let e = match as_child_process(|| crate::hosted::catch_exit(f)) {
        Err(code) => return status(code as u8),
        Ok(Ok(code)) => return Ok(code),
        Ok(Err(e)) => e,
    };
    if let Some(silent) = e.downcast_ref::<fatal::Silent>() {
        return status(silent.0);
    }
    let message = fatal::lock_held_fatal(&e).or_else(|| e.downcast_ref::<fatal::Fatal>().map(|f| f.0.clone()));
    match message {
        Some(message) => {
            fatal::write_report("fatal: ", &message);
            status(fatal::EXIT_FATAL)
        }
        None => Err(e),
    }
}

/// The hook file as two strings: the path to stat and run, and the path git would
/// print for it.
///
/// They differ because git has already `chdir`'d to the top of the work tree by
/// the time it builds either one (`setup.c`), while zvcs stays where it was
/// invoked. So a git directory git spells `.git` reaches zvcs from a
/// subdirectory as `../.git`, and a relative `core.hooksPath` — which
/// `adjust_git_path()` splices in verbatim (`path.c:400-401`) — is resolved by
/// git against the work tree root, not against the current directory.
fn paths(repo: &gix::Repository, event: &str) -> Result<(PathBuf, String)> {
    // `repo_settings_get_hooks_path()` (repo-settings.c:204-209):
    // `repo_config_get_pathname()`, which dies through `git_die_config()` on a
    // valueless key and on a `~user` it cannot expand.
    let cwd = crate::setup::setup_cwd(repo).unwrap_or_default();
    let setup = crate::setup::after_setup(repo);
    let (dir, shown_dir) = match crate::config::config_get_pathname(Some(repo), "core.hookspath", &cwd) {
        Some(p) => {
            // A relative value names a directory relative to wherever setup left
            // git standing.
            let base = setup.as_ref().map(|s| s.cwd.as_path()).or(repo.workdir());
            let on_disk = match base {
                Some(top) if p.is_relative() => top.join(&p),
                _ => p.clone(),
            };
            (on_disk, p)
        }
        None => {
            // `hooks` is a common path (`path.c:101`), so a linked worktree shares
            // the main repository's hooks directory.
            // `git_path("hooks/<event>")` is `repo->gitdir` as setup left it,
            // spelled verbatim — `../.git`, `<abs>/sub/../.git` and all.
            let git_dir = repo.common_dir();
            // A linked worktree's common directory is `get_common_dir()`'s real
            // path (setup.c:323-352), not a spelling of `repo->gitdir`.
            let linked = repo.common_dir() != repo.git_dir();
            let shown = match &setup {
                Some(s) if !linked => s.git_dir.join("hooks"),
                _ => git_dir_as_git_spells_it(repo).join("hooks"),
            };
            (git_dir.join("hooks"), shown)
        }
    };
    let shown = shown_dir.join(event).display().to_string();
    // `strbuf_cleanup_path()` (`path.c:52-57`) drops a leading `./`.
    let shown = shown.strip_prefix("./").unwrap_or(&shown).to_owned();
    Ok((dir.join(event), shown))
}

/// `repo->gitdir` as git spells it in messages: relative to the top of the work
/// tree for an ordinary discovered repository (`.git`, however deep the command
/// was run), and absolute when it lies outside the work tree — a separate git
/// directory, a linked worktree's common directory, or an absolute `GIT_DIR`.
fn git_dir_as_git_spells_it(repo: &gix::Repository) -> PathBuf {
    let git_dir = lexical_normalize(repo.common_dir());
    if git_dir.is_absolute() {
        return git_dir;
    }
    let (Some(top), Ok(cwd)) = (repo.workdir(), std::env::current_dir()) else {
        return git_dir;
    };
    let abs_git_dir = lexical_normalize(&cwd.join(&git_dir));
    let abs_top = lexical_normalize(&cwd.join(top));
    match abs_git_dir.strip_prefix(&abs_top) {
        Ok(rel) => rel.to_path_buf(),
        Err(_) => abs_git_dir,
    }
}

/// `path` as an absolute path, resolved against the current directory and then
/// collapsed textually.
///
/// Anything a hook is handed — the executable, its working directory, `GIT_DIR`,
/// `GIT_INDEX_FILE` — has to survive the child's `chdir` into the work tree root,
/// and gitoxide hands back exactly the relative paths the repository was
/// discovered with.
pub(crate) fn absolutize(path: &Path) -> PathBuf {
    let joined = match std::env::current_dir() {
        Ok(cwd) if path.is_relative() => cwd.join(path),
        _ => path.to_owned(),
    };
    lexical_normalize(&joined)
}

/// Collapse `.` and `..` textually, without touching the filesystem. gitoxide
/// hands back a linked worktree's common directory as
/// `…/.git/worktrees/<id>/../..`; git prints the collapsed form.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                // `/..` is `/`; a leading `..` has nothing to cancel against.
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// What a hook run amounted to: whether a hook was actually there to run, and
/// whether it let the operation proceed.
///
/// The two are distinct because git keeps them distinct. `run_commit_hook()`
/// takes an `int *invoked_hook` out-parameter (`commit.h:379-380`) that
/// `run_hooks_opt()` clears to 0 before the lookup (`hook.c:823-824`) and sets to
/// 1 only once a hook is about to be executed (`hook.c:659-660`) — and
/// `prepare_to_commit()` keys its post-hook index re-read on that flag, not on
/// the exit status (`builtin/commit.c:1101`). A repository with no `pre-commit`
/// hook therefore keeps the index it already read, which is the difference
/// between "nothing ran" and "something ran and changed nothing".
pub struct Outcome {
    /// A hook file was found, was executable, and was executed —
    /// `*opt->invoked_hook = 1` (`hook.c:659-660`).
    pub invoked: bool,
    /// The operation may proceed: no hook, or a hook that exited 0.
    pub ok: bool,
}

/// Run the client-side hook `event` if present, feeding `args` and (optionally)
/// `stdin`. Returns `Ok(true)` to proceed — no hook installed, or the hook exited
/// 0 — and `Ok(false)` when the hook exited non-zero, which the caller treats as
/// a veto and aborts the operation, exactly as git does.
pub fn run(
    repo: &gix::Repository,
    event: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> Result<bool> {
    Ok(run_with_env(repo, event, args, stdin, &[])?.ok)
}

/// `run_commit_hook()` (commit.c:1994-2016): `GIT_INDEX_FILE=<index_file>` and,
/// when no editor will be launched, `GIT_EDITOR=:`.
pub fn run_commit_hook(
    repo: &gix::Repository,
    editor_is_used: bool,
    index_file: &Path,
    event: &str,
    args: &[&str],
) -> Result<Outcome> {
    let mut env: Vec<(&str, &Path)> = vec![("GIT_INDEX_FILE", index_file)];
    if !editor_is_used {
        env.push(("GIT_EDITOR", Path::new(":")));
    }
    run_with_env(repo, event, args, None, &env)
}

/// [`run`], plus the environment git exports to the hook and the `invoked_hook`
/// flag git needs back from it.
///
/// `env` is git's `strvec_pushf(&opt.env, "GIT_INDEX_FILE=%s", index_file)`
/// (`commit.c:1994`): the commit hooks do not see whatever index the caller
/// happens to discover, they see *the index this commit is being built from*,
/// which for `--only` is a temporary file and for `-a`/`-i` is the locked one.
/// A hook that runs `git add` therefore stages into the same index the commit
/// will read back, which is the whole reason an auto-formatter hook works.
pub fn run_with_env(
    repo: &gix::Repository,
    event: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &Path)],
) -> Result<Outcome> {
    // `list_hooks()` (hook.c:536-553): every `hook.<friendly-name>.command`
    // configured for the event first, then the hookdir script.
    let configured = crate::porcelain::hook::configured_commands(repo, event)?;
    let traditional = find(repo, event)?;
    if configured.is_empty() && traditional.is_none() {
        return Ok(Outcome { invoked: false, ok: true });
    }

    // Hooks run in the worktree (or the git dir for a bare repo), and git points
    // their stdout at stderr so hook chatter never pollutes the command's own
    // stdout.
    //
    // Every path handed to the child is absolute first. git can afford relative
    // ones because `setup.c` has already `chdir`'d it to the top of the work tree,
    // so its `.git/hooks/pre-commit` means the same thing before and after the
    // spawn; zvcs stays where it was invoked, and a repository discovered from a
    // subdirectory spells the same file `../.git/hooks/pre-commit`. Handing *that*
    // to `Command` while also moving the child's cwd to the work tree root points
    // the exec one directory above the repository, and `git commit` from any
    // subdirectory of a repository with any hook installed failed outright:
    //
    // ```text
    // $ cd deep && git commit -m m
    // zvcs: commit: No such file or directory (os error 2)
    // ```
    let setup = crate::setup::after_setup(repo);
    let workdir = match &setup {
        // `run_hooks_opt()` leaves `cp->dir` NULL for these hooks (hook.c:609), so
        // the hook starts wherever setup left git standing — the top of the work
        // tree, or the directory the command was typed in when that lies outside
        // it and no `setup_work_tree()` moved git.
        Some(s) => s.cwd.clone(),
        None => absolutize(repo.workdir().unwrap_or_else(|| repo.git_dir())),
    };

    let mut rc = 0;
    let mut invoked = false;
    let hooks = configured
        .iter()
        .map(|command| (command.as_slice(), None))
        .chain(traditional.iter().map(|path| (&b""[..], Some(path.as_path()))));
    for (command, path) in hooks {
        // `pick_next_hook()` (hook.c:611-626): a `HOOK_CONFIGURED` command is a
        // one-liner run with `cp->use_shell`, a `HOOK_TRADITIONAL` hook the path
        // `find_hook()` returned, pushed as argv[0] — git's spelling of it, not the
        // absolutized rewrite the spawn needs.
        let shown = match path {
            Some(_) => paths(repo, event)?.1,
            None => String::from_utf8_lossy(command).into_owned(),
        };
        let mut cmd = match path {
            Some(path) => {
                let mut cmd = Command::new(spawn_spelling(&shown, path, &workdir, setup.is_some()));
                cmd.args(args);
                cmd
            }
            None => {
                use std::os::unix::ffi::OsStrExt;
                crate::external::prepare_shell_cmd(std::ffi::OsStr::from_bytes(command), args)
            }
        };
        cmd.current_dir(&workdir);
        // `GIT_PREFIX` — the work-tree-relative directory the command was typed in,
        // with a trailing `/` — plus, under the setup model, the `GIT_DIR` and
        // `GIT_WORK_TREE` setup left in git's environment.
        export_setup(repo, setup.as_ref(), &workdir, &mut cmd);
        cmd.envs(env.iter().map(|(k, v)| (*k, v.as_os_str())))
            // `RUN_HOOKS_OPT_INIT` sets `.stdout_to_stderr = 1` (`hook.h:171-176`), so
            // a hook's own chatter can never land on the command's stdout; `pre-push`
            // is the single caller that clears it, for backwards compatibility
            // (`transport.c:1405-1411`).
            .stdout(if event == "pre-push" {
                Stdio::inherit()
            } else {
                use std::os::fd::AsFd;
                Stdio::from(std::io::stderr().as_fd().try_clone_to_owned()?)
            })
            .stderr(Stdio::inherit())
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });

        // `start_command()`'s `fflush(NULL)` (run-command.c:743) — a hook's output
        // must not overtake the buffered output of the command that ran it.
        crate::cstdio::before_spawn();
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                match path {
                    // The exec fails inside the forked child, whose errno comes back
                    // up the notify pipe as `fatal: cannot exec '<argv[0]>':
                    // <strerror>` (`run-command.c:403-405`, printed through the
                    // *die* routine `child_err_spew()` installs at
                    // `run-command.c:384`).
                    Some(_) => {
                        eprintln!("fatal: cannot exec '{shown}': {}", crate::external::strerror(&e))
                    }
                    None => crate::porcelain::hook::report_start_failure(command, false, &e),
                }
                // `notify_start_failure()` ORs 1 into the result and returns 1
                // (`hook.c:638-647`), which shuts the run down: no later hook is
                // started, and `*invoked_hook` is not set for this one.
                rc |= 1;
                break;
            }
        };
        if let Some(data) = stdin {
            if let Some(mut sink) = child.stdin.take() {
                // A hook that exits without reading its input is no error: the
                // feeders ignore `EPIPE` (refs.c:2635-2637, hook.c), as `SIGPIPE`
                // is ignored here.
                if let Err(e) = sink.write_all(data) {
                    if e.kind() != std::io::ErrorKind::BrokenPipe {
                        return Err(e.into());
                    }
                }
            }
        }
        // `notify_hook_finished()` (hook.c:650-662) ORs each hook's result in and
        // sets `*invoked_hook`.
        let status = child.wait()?;
        rc |= status.code().unwrap_or(255);
        invoked = true;
    }
    Ok(Outcome { invoked, ok: rc == 0 })
}

/// What setup leaves a hook started in `workdir` (`cp->dir` NULL): `GIT_PREFIX`, and
/// the `GIT_DIR`/`GIT_WORK_TREE` git exported — under the [`crate::setup::after_setup`]
/// model, or by [`git_dir_env`]'s reckoning without it.
pub(crate) fn export_setup(
    repo: &gix::Repository,
    setup: Option<&crate::setup::AfterSetup>,
    workdir: &Path,
    cmd: &mut Command,
) {
    crate::setup::export_to_child(repo, setup, cmd);
    if setup.is_none() {
        cmd.envs(git_dir_env(repo, workdir).map(|v| ("GIT_DIR", v)));
    }
}

/// `hook_exists()` (hook.c:555-571): a hookdir script, or a configured hook that
/// is not disabled.
pub(crate) fn exists(repo: &gix::Repository, event: &str) -> Result<bool> {
    Ok(!crate::porcelain::hook::configured_commands(repo, event)?.is_empty() || find(repo, event)?.is_some())
}

/// The program the hook `event` found at `path` is exec'd as by a caller that
/// spawns it itself, starting it in `workdir`: [`spawn_spelling`] of git's name for it.
pub(crate) fn exec_name(repo: &gix::Repository, event: &str, path: &Path, workdir: &Path) -> PathBuf {
    let shown = paths(repo, event).map(|(_, shown)| shown).unwrap_or_default();
    spawn_spelling(&shown, path, workdir, crate::setup::after_setup(repo).is_some())
}

/// The program a hook is exec'd as, `shown` being git's spelling of the file at
/// `path` and `workdir` the directory the hook starts in.
///
/// What the exec is handed is also what the hook sees as its own name — the
/// kernel passes a `#!` script the pathname given to `execve()`, so `$0` is
/// `.git/hooks/pre-commit` under git and a hook's `dirname "$0"` is relative
/// to the work tree root it runs in. So git's spelling is exec'd when it is
/// relative and names this same file from the child's directory (`Command`
/// resolves a relative program containing `/` after the child's `chdir`).
///
/// With [`crate::setup::after_setup`]'s model of the spelling — an explicit
/// `GIT_DIR`/`GIT_WORK_TREE` included — an absolute spelling is exec'd
/// verbatim too, since git's may be unnormalized (`<abs>/sub/../.git/...`).
/// Without the model, only a discovered repository's relative spelling is
/// trusted. A spelling without a `/` that `execvp()` would look up on `PATH`
/// keeps the absolute path either way.
fn spawn_spelling(shown: &str, path: &Path, workdir: &Path, modelled: bool) -> PathBuf {
    let discovered = modelled
        || (std::env::var_os("GIT_DIR").is_none() && std::env::var_os("GIT_WORK_TREE").is_none());
    match Path::new(shown) {
        abs if modelled
            && abs.is_absolute()
            && crate::setup::realpath(abs) == crate::setup::realpath(path) =>
        {
            abs.to_path_buf()
        }
        rel if discovered
            && rel.is_relative()
            && shown.contains('/')
            && crate::setup::realpath(&workdir.join(rel)) == crate::setup::realpath(path) =>
        {
            rel.to_path_buf()
        }
        _ => absolutize(path),
    }
}

/// `GIT_DIR` as git leaves it for a hook, or `None` when git exports nothing.
///
/// `setup_discovered_git_dir()` calls `set_git_dir()` — the only thing that
/// `setenv`s `GIT_DIR` (`setup.c:1070-1074`) — only when the discovered directory
/// is *not* the default `.git` (`setup.c:1240-1241`), so the ordinary case leaves
/// the variable unset and the hook rediscovers the repository from the work tree
/// root it was started in. An explicit `--git-dir`/`GIT_DIR` takes
/// `setup_explicit_git_dir()`, which always exports it, and a bare repository
/// entered at its own root exports `.` (`setup.c:1284`).
fn git_dir_env(repo: &gix::Repository, workdir: &Path) -> Option<std::ffi::OsString> {
    if git_dir_as_git_spells_it(repo) == Path::new(".git") {
        return None;
    }
    let git_dir = absolutize(repo.git_dir());
    if repo.workdir().is_none() && git_dir == workdir {
        return Some(".".into());
    }
    Some(git_dir.into_os_string())
}

thread_local! {
    /// The repositories the `reference-transaction` hook has been looked up for on this
    /// thread, by the git directory of their ref store, each with the path the hook would
    /// be found at — so that a repository without the hook pays one `stat()` per phase,
    /// the `access()` `find_hook()` makes (hook.c:26-64).
    static TRANSACTION_HOOK_REPOS: std::cell::RefCell<Vec<(PathBuf, gix::Repository, PathBuf)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Make `repo` the repository the `reference-transaction` hook of a ref store with its
/// git directory runs for, so the hook sees the configuration — command-line overrides
/// included — that the command was set up with.
pub(crate) fn remember_for_transaction_hook(repo: &gix::Repository) {
    let Ok((hook, _)) = paths(repo, "reference-transaction") else {
        return;
    };
    TRANSACTION_HOOK_REPOS.with(|repos| {
        let mut repos = repos.borrow_mut();
        repos.retain(|(git_dir, ..)| git_dir != repo.git_dir());
        repos.push((repo.git_dir().to_owned(), repo.clone(), hook));
    });
}

/// `run_transaction_hook()` (refs.c:2663-2678, v2.56.0) for gix-ref's transactions: run
/// the `reference-transaction` hook of the repository `store` belongs to with `state` as
/// its argument and the transaction's lines on stdin; `true` unless a hook ran and failed.
pub(crate) fn run_reference_transaction(store: &gix::refs::file::Store, state: &str, stdin: &[u8]) -> bool {
    let known = TRANSACTION_HOOK_REPOS.with(|repos| {
        repos
            .borrow()
            .iter()
            .find(|(git_dir, ..)| git_dir == store.git_dir())
            .map(|(_, repo, hook)| (repo.clone(), hook.clone()))
    });
    let repo = match known {
        Some((repo, hook)) => {
            // A hook path that names nothing is the common case, answered here.
            if std::fs::symlink_metadata(&hook).is_err() {
                return true;
            }
            repo
        }
        None => {
            let Ok(repo) = gix::open(store.git_dir()) else {
                return true;
            };
            remember_for_transaction_hook(&repo);
            repo
        }
    };
    run(&repo, "reference-transaction", &[state], Some(stdin)).unwrap_or(false)
}

/// The `die()` of `ref_transaction_prepare()` once the hook refused (refs.c:2715-2727).
/// The transaction has released its locks; any other tempfile goes with the process,
/// as git's `atexit` handler removes it.
pub(crate) fn reference_transaction_die(message: &str) -> ! {
    gix::tempfile::registry::cleanup_tempfiles();
    crate::trace2::error(message);
    eprintln!("fatal: {message}");
    std::process::exit(i32::from(crate::fatal::EXIT_FATAL));
}
