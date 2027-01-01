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
    let root = std::env::temp_dir().join(format!("zvcs-log-filter-count-{label}-{}", std::process::id()));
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

fn history(stock: &str, dir: &Path) {
    init(stock, dir);
    let body = "a\nb\nc\nd\n";
    write(dir, "f", body);
    write(dir, "ty", body);
    commit(stock, dir, "one");
    write(dir, "f", "a\nb\nc\nd\ne\n");
    commit(stock, dir, "modify");
    write(dir, "g", "g\n");
    commit(stock, dir, "add");
    std::fs::remove_file(dir.join("ty")).unwrap();
    std::os::unix::fs::symlink("f", dir.join("ty")).unwrap();
    commit(stock, dir, "type change");
    write(dir, "f", "a\nb\nc\n");
    commit(stock, dir, "modify again");
    std::fs::remove_file(dir.join("g")).unwrap();
    commit(stock, dir, "delete");
    std::fs::remove_file(dir.join("ty")).unwrap();
    write(dir, "ty", "x\n");
    commit(stock, dir, "type change back");
}

#[test]
fn a_commit_the_filter_empties_uses_no_slot() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("count");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    compare(
        &stock,
        dir,
        &["log -1", "log -2", "log -3 --skip=1", "log -n0", "log -20"],
        &[
            "--diff-filter=M --format=%s",
            "--diff-filter=A --name-status",
            "--diff-filter=D --oneline -p",
            "--diff-filter=T --raw",
            "--diff-filter=m --stat",
            "--diff-filter=M --graph --oneline",
            "--diff-filter=M --reverse --oneline",
            "--diff-filter=A -s",
        ],
        &[],
    );
}

#[test]
fn a_type_change_is_a_deletion_and_a_creation_in_a_mailed_patch() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("type");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    compare(
        &stock,
        dir,
        &["format-patch --stdout -6"],
        &["", "-R", "-D", "-B", "--binary --no-prefix", "--color", "--word-diff", "-w", "--numstat -p", "--diff-filter=T"],
        &[],
    );
}

#[test]
fn show_stops_at_the_first_commit_with_a_status() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("show");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    run(&stock, dir, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    compare(
        &stock,
        dir,
        &["show HEAD HEAD~1 HEAD~2", "show HEAD~1 HEAD", "show HEAD HEAD~2:f HEAD~3"],
        &["--exit-code", "--exit-code --raw", "--exit-code -s", "--exit-code -w", "--quiet", "-p"],
        &[],
    );
}
