//! `maintenance start` and `maintenance stop` against mocked schedulers.
//!
//! `GIT_TEST_MAINT_SCHEDULER` replaces the scheduler commands with mocks, as
//! git's own t7900 does (get_schedule_cmd(), builtin/gc.c:1931-1969): a
//! scheduler it names is available and runs the mock, one it leaves out is
//! unavailable, and the random minute is 13. Nothing here reaches a real
//! launchd, cron, systemd or Task Scheduler; plists and unit files land under
//! the fixture's own `$HOME` and `$XDG_CONFIG_HOME`.
//!
//! What each side leaves behind is compared after replacing its own
//! `--exec-path`, which every scheduled command line embeds.
//!
//! Expectations are stock's, measured on identical fixtures with the environment
//! isolated and dates pinned.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// Logs its arguments; as `crontab` it also lists and installs `cron.txt`, the
/// way t7900's `test-tool crontab` does.
const MOCK: &str = r#"#!/bin/sh
echo "$*" >>"$MOCK_DIR/log"
if [ "$1" = crontab ]; then
  if [ "$2" = -l ]; then cat "$MOCK_DIR/cron.txt" 2>/dev/null; else cat "$2" >"$MOCK_DIR/cron.txt"; fi
fi
exit 0
"#;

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
        let root = std::env::temp_dir().join(format!("zvcs-maint-sched-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo")).unwrap();
        std::fs::create_dir_all(root.join("mock")).unwrap();
        let side = Side { root: root.canonicalize().unwrap() };
        let mock = side.root.join("mock/sched");
        std::fs::write(&mock, MOCK).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(side.root.join("mock/cron.txt"), "# user line\n").unwrap();
        let out = side.command(stock, "").args(["init", "-q", "-b", "main", "."]).output().unwrap();
        assert!(out.status.success());
        side
    }

    fn command(&self, bin: &str, schedulers: &str) -> Command {
        let mock = self.root.join("mock/sched");
        let list: Vec<String> = schedulers
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| format!("{s}:{} {s}", mock.display()))
            .collect();
        let repo = self.root.join("repo");
        let mut cmd = Command::new(bin);
        cmd.current_dir(&repo)
            .env("HOME", &self.root)
            .env("PWD", &repo)
            .env("XDG_CONFIG_HOME", self.root.join("xdg"))
            .env("MOCK_DIR", self.root.join("mock"))
            .env("GIT_TEST_MAINT_SCHEDULER", list.join(","))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        cmd
    }

    /// stdout, stderr and exit code, then every file under the fixture root
    /// outside the repository's objects, with this side's exec-path and root
    /// replaced.
    fn run(&self, bin: &str, schedulers: &str, args: &[&str]) -> (String, String, Option<i32>, Vec<(String, String)>) {
        let exec = self.command(bin, "").arg("--exec-path").output().unwrap();
        let exec = String::from_utf8_lossy(&exec.stdout).trim_end().to_string();
        let out = self.command(bin, schedulers).args(args).output().unwrap();
        let norm = |s: &[u8]| {
            let mut text = String::from_utf8_lossy(s)
                .replace(&exec, "EXEC")
                .replace(&self.root.display().to_string(), "ROOT");
            // The `mks_tempfile_t()` suffixes of the tables handed to `crontab`.
            const TMP: &str = ".git_cron_edit_tmp";
            let mut from = 0;
            while let Some(at) = text[from..].find(TMP).map(|i| from + i + TMP.len()) {
                let end = (at + 6).min(text.len());
                text.replace_range(at..end, "XXXXXX");
                from = at;
            }
            text
        };
        let mut files = Vec::new();
        collect(&self.root, &self.root, &mut files);
        let files = files
            .into_iter()
            .map(|(p, data)| (p, norm(&data)))
            .collect();
        (norm(&out.stdout), norm(&out.stderr), out.status.code(), files)
    }
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let rel = path.strip_prefix(root).unwrap().display().to_string();
        // The object store, hooks and the zvcs user cache are not this test's subject.
        if rel.starts_with("repo/.git/objects/") && !rel.ends_with(".lock")
            || rel.starts_with("repo/.git/hooks")
            || rel.starts_with(".zvcs")
            || rel == "mock/sched"
        {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, out);
        } else {
            out.push((rel, std::fs::read(&path).unwrap()));
        }
    }
}

fn compare(tag: &str, prepare: impl Fn(&Side), steps: &[(&str, &[&str])]) -> Option<Vec<(String, String, Option<i32>)>> {
    let stock = stock_git()?;
    let s = Side::new(stock, &format!("{tag}-s"));
    let z = Side::new(stock, &format!("{tag}-z"));
    prepare(&s);
    prepare(&z);
    let mut seen = Vec::new();
    for (schedulers, args) in steps {
        let want = s.run(stock, schedulers, args);
        let got = z.run(BIN, schedulers, args);
        assert_eq!(got, want, "{args:?} under {schedulers:?}");
        seen.push((want.0, want.1, want.2));
    }
    Some(seen)
}

/// launchd: three plists bootstrapped (after a bootout each), the repository
/// registered; `stop` boots them out and removes them.
#[test]
fn launchctl_start_then_stop() {
    let Some(seen) = compare(
        "launchctl",
        |_| {},
        &[
            ("launchctl", &["maintenance", "start", "--scheduler=launchctl"]),
            ("launchctl", &["maintenance", "stop"]),
        ],
    ) else {
        return;
    };
    assert_eq!(seen[0].2, Some(0));
    assert_eq!(seen[1].2, Some(0));
}

/// cron, named by its `cron` alias in another case: the git region replaces
/// itself inside the existing table and `stop` leaves only the user's line;
/// launchd, also available, is cleaned up on the way.
#[test]
fn crontab_start_then_stop() {
    let Some(seen) = compare(
        "crontab",
        |_| {},
        &[
            ("launchctl,crontab", &["maintenance", "start", "--scheduler=CRON"]),
            ("crontab", &["maintenance", "start", "--scheduler=crontab"]),
            ("crontab", &["maintenance", "stop"]),
        ],
    ) else {
        return;
    };
    assert!(seen.iter().all(|s| s.2 == Some(0)));
}

/// systemd: a service template and three timer units under
/// `$XDG_CONFIG_HOME/systemd/user`, each enabled; `stop` disables and deletes
/// them.
#[test]
fn systemd_timer_start_then_stop() {
    let Some(seen) = compare(
        "systemd",
        |_| {},
        &[
            ("systemctl", &["maintenance", "start", "--scheduler=systemd-timer"]),
            ("systemctl", &["maintenance", "stop"]),
        ],
    ) else {
        return;
    };
    assert!(seen.iter().all(|s| s.2 == Some(0)));
}

/// A scheduler the mock list leaves out is unavailable; an unknown name is a
/// parse error.
#[test]
fn unavailable_and_unknown_schedulers() {
    let Some(seen) = compare(
        "refuse",
        |_| {},
        &[
            ("launchctl", &["maintenance", "start", "--scheduler=schtasks"]),
            ("launchctl", &["maintenance", "start", "--scheduler=systemd"]),
            ("launchctl", &["maintenance", "start", "--scheduler=bogus"]),
        ],
    ) else {
        return;
    };
    assert_eq!(seen[0].1, "fatal: schtasks scheduler is not available\n");
    assert_eq!(seen[1].1, "fatal: systemctl scheduler is not available\n");
    assert_eq!((seen[2].1.as_str(), seen[2].2), ("error: unrecognized --scheduler argument 'bogus'\n", Some(129)));
}

/// `<objdir>/schedule.lock` held: `stop` reports it and returns -1 (exit 255),
/// `start` dies after the same report; the lock is left alone.
#[test]
fn a_held_schedule_lock() {
    let Some(seen) = compare(
        "lock",
        |side| std::fs::write(side.root.join("repo/.git/objects/schedule.lock"), "").unwrap(),
        &[
            ("launchctl", &["maintenance", "stop"]),
            ("launchctl", &["maintenance", "start", "--scheduler=launchctl"]),
        ],
    ) else {
        return;
    };
    assert_eq!(seen[0].2, Some(255));
    assert!(seen[1].1.ends_with("fatal: failed to set up maintenance schedule\n"), "{}", seen[1].1);
}
