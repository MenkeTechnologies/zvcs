//! A combined diff asks the path's userdiff driver, against stock git.
//!
//! `show_patch_diff()` reads the result and every parent through the driver's textconv program when
//! textconv is allowed, and otherwise lets the driver's `binary` decide before the content does
//! (combine-diff.c:1031-1042, :1129-1146). `diff_tree_combined()` refuses `-I` before it writes
//! anything about the merge (combine-diff.c:1495-1497).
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
        let root = std::env::temp_dir().join(format!("zvcs-combined-userdiff-{}-{seq}", std::process::id()));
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

/// A merge both sides of which changed the one line of `d.conv` and of `p.plain`.
fn merged() -> Option<Fixture> {
    let f = Fixture::empty()?;
    f.write(".gitattributes", "*.conv diff=conv\n*.plain diff=plain\n");
    f.git(&["config", "diff.conv.textconv", "tr a-z A-Z <"]);
    let both = |f: &Fixture, line: &str| {
        for name in ["d.conv", "p.plain"] {
            f.write(name, &format!("alpha\nbeta\n{line}\ndelta\neps\n"));
        }
    };
    both(&f, "gamma");
    f.git(&["add", "."]);
    f.git(&["commit", "-q", "-m", "base"]);
    f.git(&["checkout", "-q", "-b", "side"]);
    both(&f, "gamma side");
    f.git(&["commit", "-q", "-a", "-m", "side"]);
    f.git(&["checkout", "-q", "main"]);
    both(&f, "gamma main");
    f.git(&["commit", "-q", "-a", "-m", "main"]);
    f.git(&["merge", "-q", "-s", "ours", "side"]);
    both(&f, "gamma merged");
    f.git(&["commit", "-q", "-a", "--amend", "-m", "merged"]);
    Some(f)
}

#[test]
fn a_combined_patch_runs_textconv_on_every_side() {
    let Some(f) = merged() else { return };
    f.compare(
        "show
         show -c
         show --cc --no-textconv
         log --cc -p -1
         diff --cc HEAD HEAD^1 HEAD^2
         diff -c --no-textconv HEAD HEAD^1 HEAD^2
         diff-tree --cc HEAD
         diff-tree --cc --textconv HEAD
         diff-tree -c -p --textconv HEAD",
    );
}

#[test]
fn the_drivers_binary_setting_decides_ahead_of_the_content() {
    let Some(f) = merged() else { return };
    f.compare(
        "-c diff.plain.binary=true show
         -c diff.conv.binary=true show --no-textconv
         -c diff.conv.binary=true show
         -c diff.plain.binary=true diff --cc HEAD HEAD^1 HEAD^2
         -c diff.plain.binary=true diff-tree --cc HEAD",
    );
}

#[test]
fn ignored_lines_are_refused_before_the_merge_is_shown() {
    let Some(f) = merged() else { return };
    f.compare(
        "show -I x
         show -c -I x HEAD^1 HEAD
         show -s -c -I x
         diff-tree --cc -I x HEAD
         diff-tree -c --raw -I x HEAD",
    );
}
