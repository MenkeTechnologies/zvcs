//! `--ext-diff`, `--submodule` and `--anchored` outside `git diff`, against stock git.
//!
//! * `run_diff_cmd()` hands a pair to the program from `GIT_EXTERNAL_DIFF` or from the path's
//!   driver once `--ext-diff` raises `allow_external` (diff.c:4916-4951), in `diff-files` and
//!   `diff-index` as anywhere else. With `--exit-code` the pair is asked about first, which fills
//!   the ids a raw listing shows (:5338-5339, :7190-7192).
//! * `builtin_diff()` replaces a gitlink pair's section under `--submodule=log|diff`.
//! * `diff_opt_anchored()` selects the anchored patience diff for every command (:5544-5556), and a
//!   later `--patience` forgets the anchors (:5845-5853).
//! * `o->diff_path_counter` is the command's, so `log` counts on from one commit to the next.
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
    let root = std::env::temp_dir().join(format!("zvcs-ext-sub-{label}-{}", std::process::id()));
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

fn executable(path: &Path, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

/// Two commits that change a file, add one, remove one and move a gitlink, then a dirty work tree
/// whose submodule moved back and holds a local change.
fn fixture(stock: &str, dir: &Path) {
    init(stock, dir);
    let sub = &dir.join("sub");
    std::fs::create_dir(sub).unwrap();
    init(stock, sub);
    for n in 1..=3 {
        write(sub, "s", &format!("{n}\n"));
        commit(stock, sub, &format!("s{n}"));
    }
    run(stock, sub, &["checkout", "-q", "HEAD~1"]);
    write(dir, ".gitmodules", "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n");
    write(dir, ".gitattributes", "*.drv diff=named\n");
    write(dir, "f", "a\nb\nc\nd\ne\n");
    write(dir, "gone", "x\n");
    write(dir, "k.drv", "1\n");
    commit(stock, dir, "one");
    run(stock, sub, &["checkout", "-q", "main"]);
    write(dir, "f", "c\na\nb\nd\ne\n");
    write(dir, "new", "y\n");
    write(dir, "k.drv", "2\n");
    std::fs::remove_file(dir.join("gone")).unwrap();
    commit(stock, dir, "two");
    write(dir, "f", "c\na\nb\nd\ne\nm\n");
    write(dir, "k.drv", "3\n");
    run(stock, sub, &["checkout", "-q", "HEAD~2"]);
    write(sub, "s", "local\n");
}

const WORKTREE: &[&str] = &["diff-files -p", "diff-files", "diff-index -p HEAD", "diff-index HEAD", "diff-index -p --cached HEAD^"];
const HISTORY: &[&str] = &["show HEAD", "log -p -2", "diff-tree -p HEAD", "format-patch --stdout -2"];

/// The program prints every argument but the temporary file names, which are random.
#[test]
fn an_external_program_is_run_by_the_plumbing_too() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("ext");
    let dir = &root.0.join("repo");
    fixture(stock, dir);
    let print = "echo \"$1 $3 $4 $6 $7 [$8] $GIT_DIFF_PATH_COUNTER/$GIT_DIFF_PATH_TOTAL\"\n";
    let program = executable(&root.0.join("ext.sh"), &format!("#!/bin/sh\n{print}"));
    let quiet = executable(&root.0.join("same.sh"), "#!/bin/sh\nexit 0\n");
    let named = executable(&root.0.join("named.sh"), &format!("#!/bin/sh\necho named\n{print}"));
    let options = [
        "--ext-diff",
        "--ext-diff -R",
        "--ext-diff --stat",
        "--ext-diff --raw -p",
        "--ext-diff --exit-code",
        "--ext-diff --no-ext-diff",
        "--ext-diff --submodule=log",
        "--ext-diff --line-prefix=>",
    ];
    let env: &[(&str, &str)] = &[("GIT_EXTERNAL_DIFF", &program)];
    compare(stock, dir, WORKTREE, &options, env);
    compare(stock, dir, HISTORY, &["--ext-diff", "--ext-diff -R"], env);
    compare(stock, dir, WORKTREE, &options, &[]);
    let trusted: &[(&str, &str)] = &[("GIT_EXTERNAL_DIFF", &quiet), ("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE", "true")];
    compare(stock, dir, WORKTREE, &["--ext-diff --exit-code", "--ext-diff --quiet"], trusted);
    run(stock, dir, &["config", "diff.named.command", &named]);
    compare(stock, dir, WORKTREE, &["", "--ext-diff", "--ext-diff --exit-code"], &[]);
}

#[test]
fn diff_index_and_diff_files_summarise_a_submodule() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("sub");
    let dir = &root.0.join("repo");
    fixture(stock, dir);
    let options = [
        "--submodule",
        "--submodule=log",
        "--submodule=diff",
        "--submodule=short",
        "--submodule=log -R",
        "--submodule=log --stat",
        "--submodule=log --color --line-prefix=>",
    ];
    compare(stock, dir, WORKTREE, &options, &[]);
}

#[test]
fn every_command_takes_anchored() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("anchored");
    let dir = &root.0.join("repo");
    fixture(stock, dir);
    let options = [
        "--anchored=c",
        "--anchored c",
        "--anchored=c --patience",
        "--anchored=c --histogram",
        "--anchored=none --anchored=c",
        "--anchored",
    ];
    compare(stock, dir, HISTORY, &options, &[]);
    compare(stock, dir, WORKTREE, &options, &[]);
}
