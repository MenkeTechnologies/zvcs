//! The hunk selector and the interactive menu rewrite the index after they change it, against stock
//! git, as the `post-index-change` hook sees it.
//!
//! `apply_patch()` reads the index `git apply` left and calls `repo_refresh_and_write_index()` on it
//! (add-patch.c:1577-1581); `run_add_i()` does the same before its first listing
//! (add-interactive.c:1126-1130) and `run_revert()` after its own write (:773-778).
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Fixture {
    root: PathBuf,
    stock: &'static str,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// An empty repository, or `None` without a stock git to compare with.
    fn empty() -> Option<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let Some(stock) = stock_git() else {
            eprintln!("skipping: no stock git to compare against");
            return None;
        };
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("zvcs-post-apply-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let f = Fixture { root, stock };
        f.git(&["init", "-q", "-b", "main"]);
        f.git(&["config", "maintenance.auto", "false"]);
        Some(f)
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn write(&self, path: &str, data: &str) {
        let path = self.repo().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    fn cmd(&self, bin: &str, dir: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(bin);
        c.args(args)
            .current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_PAGER", "cat")
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_EXTERNAL_DIFF");
        c
    }

    fn git(&self, args: &[&str]) {
        let out = self.cmd(self.stock, &self.repo(), args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn run(&self, bin: &str, args: &[&str]) -> (String, String, i32) {
        let out = self.cmd(bin, &self.repo(), args).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap(),
        )
    }

    /// Every line of `cases`, split at spaces, under both gits from the same index.
    fn compare(&self, cases: &str) {
        let index = self.repo().join(".git/index");
        let saved = self.root.join("index");
        assert!(Command::new("cp").arg("-p").args([&index, &saved]).status().unwrap().success());
        let mut wrong = Vec::new();
        for case in cases.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let args: Vec<&str> = case.split(' ').collect();
            let [stock, ours] = [self.stock, BIN].map(|bin| {
                assert!(Command::new("cp").arg("-p").args([&saved, &index]).status().unwrap().success());
                self.run(bin, &args)
            });
            if stock != ours {
                wrong.push(format!("git {case}\n  stock {stock:?}\n  zvcs  {ours:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;

/// What `args`, fed `input`, printed and left behind in a repository of its own.
fn select(f: &Fixture, bin: &str, label: &str, staged: bool, args: &[&str], input: &str) -> [String; 4] {
    let dir = f.root.join(label);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = f.cmd(f.stock, &dir, args).output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "maintenance.auto", "false"]);
    let lines = |first: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n{first}\n");
    for name in ["a", "b"] {
        std::fs::write(dir.join(name), lines("1")).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    for name in ["a", "b"] {
        std::fs::write(dir.join(name), lines("changed")).unwrap();
    }
    if staged {
        git(&["add", "."]);
    }
    let hook = dir.join(".git/hooks/post-index-change");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho \"$1 $2\" >>.git/hook-log\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = f
        .cmd(bin, &dir, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let log = std::fs::read_to_string(dir.join(".git/hook-log")).unwrap_or_default();
    std::fs::remove_file(&hook).unwrap();
    [
        String::from_utf8_lossy(&out.stdout).into_owned(),
        format!("{:?} {}", out.status.code(), String::from_utf8_lossy(&out.stderr)),
        log,
        git(&["ls-files", "-s"]),
    ]
}

#[test]
fn every_applied_selection_rewrites_the_index() {
    let Some(f) = Fixture::empty() else { return };
    for (staged, args, input) in [
        (false, &["add", "-p"][..], "y\nn\ny\nn\n"),
        (false, &["add", "-p"], "n\nn\nn\nn\n"),
        (false, &["add", "-p", "a"], "a\n"),
        (false, &["checkout", "-p"], "y\nn\nn\ny\n"),
        (true, &["reset", "-p"], "y\nn\nn\ny\n"),
        (false, &["add", "-i"], "q\n"),
        (false, &["add", "-i"], "p\n1\n\ny\nn\nq\n"),
        (false, &["add", "-i"], "u\n1\n\nq\n"),
        (true, &["add", "-i"], "r\n1\n\nq\n"),
    ] {
        let stock = select(&f, f.stock, "repo", staged, args, input);
        let ours = select(&f, BIN, "repo", staged, args, input);
        assert_eq!(ours, stock, "{args:?} {input:?}");
    }
}
