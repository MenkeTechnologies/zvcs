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
    let root = std::env::temp_dir().join(format!("zvcs-diff-trusted-{label}-{}", std::process::id()));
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

/// A program that calls `same*` unchanged (0), `bad*` broken (3) and the rest changed (1).
fn program(root: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join("ext.sh");
    std::fs::write(
        &path,
        "#!/bin/sh\necho \"EXT $1 $4 $7 $GIT_DIFF_PATH_COUNTER/$GIT_DIFF_PATH_TOTAL\"\n\
         case \"$1\" in same*) exit 0;; bad*) exit 3;; *) exit 1;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_string()
}

fn history(stock: &str, dir: &Path) {
    let body = "a\nb\nc\nd\ne\nf\n";
    init(stock, dir);
    for f in ["f", "same1", "same2", "ws", "ty", "bad"] {
        write(dir, f, body);
    }
    commit(stock, dir, "base");
    write(dir, "same1", "a\nb\nc\nd\ne\nf\nx\n");
    commit(stock, dir, "only same");
    write(dir, "f", "a\nb\nc\nd\ne\nf\ny\n");
    write(dir, "same2", "a\nb\nc\nd\ne\nf\ny\n");
    commit(stock, dir, "mixed");
    write(dir, "ws", "a\nb  \nc\nd\ne\nf\n");
    commit(stock, dir, "whitespace");
    std::fs::remove_file(dir.join("ty")).unwrap();
    std::os::unix::fs::symlink("f", dir.join("ty")).unwrap();
    commit(stock, dir, "type");
    write(dir, "same2", "a\nb\nc\nd\ne\nf\ny\nz\n");
    commit(stock, dir, "last same");
}

const OPTIONS: &[&str] = &[
    "--exit-code",
    "--quiet",
    "-s --exit-code",
    "--raw --exit-code",
    "--name-only --exit-code",
    "--raw -p --exit-code",
    "--stat --exit-code",
    "--numstat --summary --exit-code",
    "--summary --exit-code",
    "--dirstat --exit-code",
    "-w --summary --exit-code",
    "--check --exit-code",
    "-w --exit-code",
    "-w --raw",
    "-w -s --exit-code",
    "-R --raw --exit-code",
    "--exit-code --no-ext-diff",
];

const COMMITTED: &[&str] = &[
    "log -3 -p --ext-diff",
    "log --ext-diff",
    "log -1 HEAD~4 --ext-diff",
    "show HEAD --ext-diff",
    "show HEAD~5 --ext-diff",
    "show HEAD~1 --ext-diff",
    "show HEAD~4 HEAD~3 --ext-diff",
    "show HEAD~3 HEAD~4 --ext-diff",
    "diff HEAD~5 HEAD --ext-diff",
    "diff HEAD~5 HEAD~4 --ext-diff",
    "diff-tree HEAD~1 --ext-diff",
    "diff-tree -p HEAD~3 --ext-diff",
];

const WORKTREE: &[&str] = &[
    "diff --ext-diff",
    "diff HEAD --ext-diff",
    "diff-files --ext-diff",
    "diff-files -p --ext-diff",
    "diff-index HEAD --ext-diff",
    "diff-index -p HEAD --ext-diff",
];

#[test]
fn a_trusted_program_decides_what_changed() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("trusted");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    run(&stock, dir, &["config", "diff.external", &program(&root.0)]);
    run(&stock, dir, &["config", "diff.trustExitCode", "true"]);
    compare(&stock, dir, COMMITTED, OPTIONS, &[]);
    write(dir, "same1", "dirty\n");
    compare(&stock, dir, WORKTREE, OPTIONS, &[]);
    write(dir, "f", "dirty\n");
    compare(&stock, dir, WORKTREE, &OPTIONS[..6], &[]);
}

#[test]
fn an_untrusted_program_always_reports_a_change() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("untrusted");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    run(&stock, dir, &["config", "diff.external", &program(&root.0)]);
    compare(&stock, dir, COMMITTED, OPTIONS, &[]);
}

#[test]
fn the_environment_can_vouch_for_the_program() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("env");
    let dir = &root.0.join("repo");
    history(&stock, dir);
    let program = program(&root.0);
    let env = [("GIT_EXTERNAL_DIFF", program.as_str()), ("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE", "1")];
    compare(&stock, dir, COMMITTED, &["--exit-code", "--quiet", "--raw --exit-code"], &env);
}
