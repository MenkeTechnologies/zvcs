//! `git am` with an `apply.whitespace` or `apply.ignoreWhitespace` that `git apply` refuses:
//! `init_apply_state()` fails (apply.c:139-144), which `run_apply()` calls a `BUG()`
//! (builtin/am.c:1501-1502), and `BUG()` ends in `abort()`. zvcs took it for a patch that does
//! not apply.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn git(bin: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("ZVCS_HOME", dir.join(".git/zhome"))
        .output()
        .unwrap()
}

/// What `git -c <config> am` says, the signal that ends it, and the session it leaves.
fn am(bin: &str, tag: &str, config: &str) -> (String, String, Option<i32>, bool) {
    let dir = std::env::temp_dir().join(format!("zvcs-am-bug-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git(bin, &dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a"), "1\n").unwrap();
    git(bin, &dir, &["add", "a"]);
    git(bin, &dir, &["commit", "-qm", "one"]);
    std::fs::write(dir.join("a"), "2\n").unwrap();
    git(bin, &dir, &["commit", "-qam", "two"]);
    git(bin, &dir, &["format-patch", "-q", "-1"]);
    git(bin, &dir, &["reset", "-q", "--hard", "HEAD~"]);
    let out = git(bin, &dir, &["-c", config, "am", "0001-two.patch"]);
    let session = dir.join(".git/rebase-apply").is_dir();
    let _ = std::fs::remove_dir_all(&dir);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.signal(),
        session,
    )
}

#[test]
fn a_refused_whitespace_option_aborts() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for (tag, config) in [("ws", "apply.whitespace=bogus"), ("iws", "apply.ignoreWhitespace=bogus")] {
        let want = am(stock, &format!("s{tag}"), config);
        assert_eq!(want.2, Some(6), "{want:?}");
        assert_eq!(am(BIN, &format!("z{tag}"), config), want, "{config}");
    }
}
