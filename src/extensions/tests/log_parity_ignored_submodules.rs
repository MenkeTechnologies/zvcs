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
    let root = std::env::temp_dir().join(format!("zvcs-log-ignored-sub-{label}-{}", std::process::id()));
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
    let mut modules = String::new();
    for (sub, ignore) in [("s1", ""), ("s2", "\tignore = all\n")] {
        let inner = dir.join(sub);
        std::fs::create_dir(&inner).unwrap();
        init(stock, &inner);
        for body in ["1\n", "2\n"] {
            write(&inner, "f", body);
            commit(stock, &inner, "sub");
        }
        run(stock, &inner, &["checkout", "-q", "HEAD~1"]);
        modules += &format!("[submodule \"{sub}\"]\n\tpath = {sub}\n\turl = ./{sub}\n{ignore}");
    }
    write(dir, ".gitmodules", &modules);
    write(dir, "a", "a\n");
    commit(stock, dir, "base");
    for sub in ["s1", "s2"] {
        run(stock, &dir.join(sub), &["checkout", "-q", "main"]);
    }
    write(dir, "a", "a\nb\n");
    commit(stock, dir, "mixed");
    run(stock, &dir.join("s1"), &["checkout", "-q", "HEAD~1"]);
    commit(stock, dir, "only a submodule");
    run(stock, dir, &["rm", "-q", "--cached", "s1"]);
    std::fs::remove_dir_all(dir.join("s1")).unwrap();
    write(dir, "s1", "a file now\n");
    commit(stock, dir, "type change");
}

const COMMANDS: &[&str] = &[
    "log -p",
    "log --stat",
    "log --raw",
    "log -m --summary",
    "log --name-status --exit-code",
    "log -p --diff-filter=M",
    "show HEAD~1",
    "show --raw HEAD~2",
    "show --exit-code -s HEAD~1",
    "format-patch --stdout -4",
    "format-patch --stdout --cover-letter -2",
    "whatchanged --i-still-use-this",
];

#[test]
fn log_show_and_format_patch_take_ignore_submodules() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("option");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    compare(
        &stock,
        dir,
        COMMANDS,
        &[
            "",
            "--ignore-submodules",
            "--ignore-submodules=all",
            "--ignore-submodules=none",
            "--ignore-submodules=dirty",
            "--ignore-submodules=bogus",
            "--ignore-submodules --ignore-submodules=none",
        ],
        &[],
    );
}

#[test]
fn log_show_and_format_patch_read_the_ignore_configuration() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("config");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    for (key, value) in
        [("diff.ignoreSubmodules", "all"), ("submodule.s1.ignore", "all"), ("submodule.s2.ignore", "none")]
    {
        run(&stock, dir, &["config", key, value]);
        compare(&stock, dir, COMMANDS, &["", "--ignore-submodules=none"], &[]);
        run(&stock, dir, &["config", "--unset", key]);
    }
}
