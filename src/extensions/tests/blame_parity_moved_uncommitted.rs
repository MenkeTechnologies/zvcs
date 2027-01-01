#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

fn git_env(bin: &str, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
}

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root(label: &str) -> Root {
    let root = std::env::temp_dir().join(format!("zvcs-blame-moved-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("repo")).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

fn run(stock: &str, dir: &Path, args: &[&str]) {
    let (code, _, err) = git_env(stock, dir, args, &[]);
    assert_eq!(code, 0, "{args:?}: {err}");
}

fn init(stock: &str, dir: &Path) {
    run(stock, dir, &["init", "-q", "-b", "main"]);
    run(stock, dir, &["config", "maintenance.auto", "false"]);
}

fn commit(stock: &str, dir: &Path, message: &str) {
    run(stock, dir, &["add", "-A"]);
    run(stock, dir, &["commit", "-q", "-m", message]);
}

/// Every `command option` pair, run read-only by both binaries in `dir`.
fn compare(stock: &str, dir: &Path, commands: &[&str], options: &[&str], env: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for command in commands {
        for option in options {
            let args: Vec<&str> = command.split(' ').chain(option.split(' ')).filter(|a| !a.is_empty()).collect();
            let want = git_env(stock, dir, &args, env);
            let got = git_env(ZVCS, dir, &args, env);
            if want != got {
                wrong.push(format!("git {}\n  stock: {want:?}\n  zvcs:  {got:?}", args.join(" ")));
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

fn write(dir: &Path, rel: &str, body: &str) {
    std::fs::write(dir.join(rel), body).unwrap();
}

fn lines(tag: &str, range: std::ops::RangeInclusive<u32>) -> String {
    range.map(|i| format!("  call_{tag}_function_{i}(argument, value_{i});\n")).collect()
}

/// Uncommitted lines carry the time of the run; everything else has to match.
fn compare_blame(stock: &str, dir: &Path, files: &[&str], detection: &[&str], formats: &[&str]) {
    let undated = |(code, out, err): (i32, String, String)| {
        let out: Vec<String> = out
            .split('\n')
            .map(|l| match l.split_once(' ') {
                Some((key @ ("author-time" | "committer-time"), _)) => key.to_string(),
                _ => l.to_string(),
            })
            .collect();
        (code, out, err)
    };
    let mut wrong = Vec::new();
    for file in files {
        for how in detection {
            for format in formats {
                let command = format!("blame {how} {format} {file}");
                let args: Vec<&str> = command.split_whitespace().collect();
                let want = undated(git_env(stock, dir, &args, &[]));
                let got = undated(git_env(ZVCS, dir, &args, &[]));
                if want != got {
                    wrong.push(format!("git {command}\n  stock: {want:?}\n  zvcs:  {got:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

const DETECTION: &[&str] = &["", "-M", "-M5", "-C", "-C -C", "-C -C -C", "-M -C", "-M -w", "-M200"];

#[test]
fn lines_moved_in_the_worktree_are_found_where_they_came_from() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("worktree");
    let dir = &root.0.join("repo");
    init(&stock, dir);
    write(dir, "f", &lines("x", 1..=40));
    write(dir, "g", &lines("y", 1..=30));
    write(dir, "gone", &lines("del", 1..=15));
    commit(&stock, dir, "one");
    write(dir, "f", &(lines("x", 1..=40) + &lines("n", 1..=5)));
    commit(&stock, dir, "two");
    write(
        dir,
        "f",
        &(lines("x", 21..=40) + &lines("n", 1..=5) + &lines("x", 1..=20) + &lines("new", 1..=3) + &lines("y", 5..=12)),
    );
    run(&stock, dir, &["rm", "-q", "--cached", "gone"]);
    write(dir, "nw", &(lines("del", 3..=9) + &lines("new", 7..=8) + &lines("y", 2..=4)));
    run(&stock, dir, &["add", "nw"]);
    compare_blame(
        &stock,
        dir,
        &["f", "nw"],
        DETECTION,
        &["-s", "-f -n -s", "-p", "--incremental", "-s -L2,25", "-L3,8 --incremental"],
    );
}

#[test]
fn lines_of_a_merge_in_progress_are_looked_for_in_every_parent() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("merge");
    let dir = &root.0.join("repo");
    init(&stock, dir);
    write(dir, "f", &lines("x", 1..=30));
    commit(&stock, dir, "base");
    run(&stock, dir, &["checkout", "-q", "-b", "side"]);
    write(dir, "f", &(lines("s", 1..=6) + &lines("x", 1..=30)));
    write(dir, "zz", &lines("z", 1..=9));
    commit(&stock, dir, "side");
    run(&stock, dir, &["checkout", "-q", "main"]);
    write(dir, "f", &(lines("x", 1..=29) + &lines("m", 1..=5)));
    commit(&stock, dir, "main");
    run(&stock, dir, &["merge", "-q", "--no-commit", "side"]);
    write(
        dir,
        "f",
        &(lines("x", 16..=30) + &lines("s", 1..=6) + &lines("x", 1..=15) + &lines("m", 1..=5) + &lines("z", 2..=7)),
    );
    compare_blame(&stock, dir, &["f"], DETECTION, &["-s", "-p", "--incremental", "-s -L4,20"]);
}
