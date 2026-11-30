//! `git pull` against stock git where the fetch rewrites history or the merge
//! message is read out of `FETCH_HEAD`.
//!
//! * `--rebase` after the upstream was rewound: `get_rebase_fork_point()` runs
//!   `merge-base --fork-point <tracking ref> <branch>` before the fetch
//!   (builtin/pull.c:646-683, :1083-1084), and `get_rebase_newbase_and_upstream()`
//!   hands the rebase `--onto <fetched head> <fork point>` (:725-743, :552-554), so
//!   the commit the upstream dropped is not replayed. zvcs rebased onto the fetched
//!   head with no fork point and replayed it.
//! * `pull <remote> +<b>:<b>` over a diverged branch: the fetch force-updates the
//!   checked-out branch and the working tree is fast-forwarded to it, but the
//!   divergence test still compares the fetched head with `orig_head` (:1138-1139),
//!   so stock refuses with the divergent-branches advice; zvcs compared with the new
//!   `HEAD` and reported `Already up to date.`.
//! * The merge message of `git merge FETCH_HEAD`: `fmt_merge_msg_title()` names a
//!   `HEAD` fetch's bare `<url>` line by itself (fmt-merge-msg.c:466-473),
//!   `find_merge_parents()` keeps two lines naming one commit (:591-648), and the
//!   shortlog origin keeps the ` of <src>` tail (:196-203).

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(bin: &str, cwd: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("spawn git");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().expect("no signal"),
    )
}

/// `up` with `base` and `up1`, its clone `wc` (remote URL `../up`), and whatever
/// `shape` adds; built with stock git.
fn fixture(stock: &str, root: &Path, shape: &str) {
    let ok = |dir: &Path, args: &[&str]| {
        let mut full = vec!["-c", "maintenance.auto=false", "-c", "init.defaultBranch=main"];
        full.extend_from_slice(args);
        let (_, err, code) = run(stock, dir, &full);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |path: PathBuf, text: &str| std::fs::write(path, text).unwrap();
    std::fs::create_dir_all(root).unwrap();
    let up = root.join("up");
    let wc = root.join("wc");
    ok(root, &["init", "-q", "up"]);
    write(up.join("f"), "base\n");
    ok(&up, &["add", "f"]);
    ok(&up, &["commit", "-qm", "base"]);
    ok(root, &["clone", "-q", "up", "wc"]);
    ok(&wc, &["config", "remote.origin.url", "../up"]);
    write(up.join("u"), "up1\n");
    ok(&up, &["add", "u"]);
    ok(&up, &["commit", "-qm", "up1"]);
    match shape {
        // The clone takes `up1`, builds on it, and `up` then drops `up1`.
        "rewound" => {
            ok(&wc, &["pull", "-q", "--ff-only"]);
            write(wc.join("mine"), "mine\n");
            ok(&wc, &["add", "mine"]);
            ok(&wc, &["commit", "-qm", "mine"]);
            ok(&up, &["reset", "-q", "--hard", "HEAD~1"]);
            write(up.join("re"), "re\n");
            ok(&up, &["add", "re"]);
            ok(&up, &["commit", "-qm", "rewritten"]);
        }
        // A local commit the upstream lacks, and a second branch at `up`'s tip.
        "diverged" => {
            write(wc.join("mine"), "mine\n");
            ok(&wc, &["add", "mine"]);
            ok(&wc, &["commit", "-qm", "mine"]);
            ok(&up, &["branch", "other"]);
        }
        _ => unreachable!(),
    }
}

/// Run `args` in `wc` of twin fixtures under stock and zvcs; return each side's
/// output plus the post-state `inspect` reads with stock git.
fn twin(tag: &str, shape: &str, args: &[&str]) -> Option<[(String, String, i32, String); 2]> {
    let stock = stock_git()?;
    let base = std::env::temp_dir().join(format!("zvcs-pull-fork-title-{tag}-{}", std::process::id()));
    let _guard = Scratch(base.clone());
    let mut sides = Vec::new();
    for (side, bin) in [("stock", stock), ("zvcs", ZVCS)] {
        let root = base.join(side);
        fixture(stock, &root, shape);
        let wc = root.join("wc");
        let (out, err, code) = run(bin, &wc, args);
        let state = [
            run(stock, &wc, &["log", "--format=%H %P %s%n%b", "-4"]).0,
            run(stock, &wc, &["status", "--porcelain=v2"]).0,
            run(stock, &wc, &["ls-files", "-s"]).0,
        ]
        .concat();
        sides.push((out, err, code, state));
    }
    Some(sides.try_into().unwrap())
}

fn assert_twin(tag: &str, shape: &str, args: &[&str]) {
    let Some([stock, zvcs]) = twin(tag, shape, args) else {
        return;
    };
    assert_eq!(zvcs, stock, "git {args:?}");
}

#[test]
fn rebase_starts_from_the_fork_point_of_a_rewound_upstream() {
    assert_twin("rebase", "rewound", &["pull", "--rebase"]);
    assert_twin("merges", "rewound", &["-c", "pull.rebase=merges", "pull"]);
}

#[test]
fn a_forced_update_of_the_current_branch_is_still_divergent() {
    assert_twin("forced", "diverged", &["pull", "origin", "+main:main"]);
}

#[test]
fn fetch_head_merge_message_names_url_lines_and_every_line() {
    assert_twin("url", "diverged", &["pull", "--no-rebase", "--log", "../up"]);
    assert_twin("two", "diverged", &["pull", "--no-rebase", "--log", "origin", "main", "other"]);
}
