//! `maintenance run` with a stray argument under a bad `maintenance.strategy`,
//! and `maintenance register --config-file` into a directory that does not
//! exist.
//!
//! `maintenance_run()` parses with `PARSE_OPT_STOP_AT_NON_OPTION` and refuses a
//! leftover argument only after `gc_config()` and `initialize_task_config()`
//! (builtin/gc.c:1668-1683), so the strategy dies first. The config writer takes
//! `<file>.lock` without creating directories (config.c:3062-3071), so a
//! `--config-file` in a missing directory is `could not lock config file`.
//!
//! Expectations are stock's, measured on identical fixtures with the environment
//! isolated and dates pinned.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Side {
    root: PathBuf,
}

impl Drop for Side {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Side {
    fn new(stock: &str, tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-maint-runpos-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let side = Side { root: root.canonicalize().unwrap() };
        assert!(side.command(stock).args(["init", "-q", "-b", "main", "."]).status().unwrap().success());
        side
    }

    fn command(&self, bin: &str) -> Command {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&self.root)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("global"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com");
        cmd
    }

    fn run(&self, bin: &str, args: &[&str]) -> (String, String, Option<i32>, bool) {
        let out = self.command(bin).args(args).output().unwrap();
        let root = self.root.display().to_string();
        (
            String::from_utf8_lossy(&out.stdout).replace(&root, "ROOT"),
            String::from_utf8_lossy(&out.stderr).replace(&root, "ROOT"),
            out.status.code(),
            self.root.join("nodir").exists(),
        )
    }
}

fn compare(tag: &str, args: &[&str]) -> Option<(String, String, Option<i32>, bool)> {
    let stock = stock_git()?;
    let s = Side::new(stock, &format!("{tag}-s"));
    let z = Side::new(stock, &format!("{tag}-z"));
    let want = s.run(stock, args);
    let got = z.run(BIN, args);
    assert_eq!(got, want, "{args:?}");
    Some(want)
}

#[test]
fn a_bad_strategy_dies_before_a_stray_argument_is_refused() {
    let Some((_, err, code, _)) = compare("extra", &["-c", "maintenance.strategy=bogus", "maintenance", "run", "extra"])
    else {
        return;
    };
    assert_eq!((err.as_str(), code), ("fatal: unknown maintenance strategy: 'bogus'\n", Some(128)));
    // Options after the positional are not parsed at all.
    let Some((_, err, code, _)) = compare("extra2", &["maintenance", "run", "extra", "--bogus"]) else {
        return;
    };
    assert!(err.starts_with("usage: git maintenance run"), "{err}");
    assert_eq!(code, Some(129));
}

#[test]
fn register_does_not_create_the_config_file_directory() {
    let Some((_, err, code, created)) = compare("nodir", &["maintenance", "register", "--config-file", "nodir/m.cfg"])
    else {
        return;
    };
    assert!(err.starts_with("error: could not lock config file nodir/m.cfg: No such file or directory\n"), "{err}");
    assert_eq!((code, created), (Some(128), false));
}
