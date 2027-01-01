//! How often, and in which order, a `.gitattributes` holding an invalid attribute name is reported by
//! the diff family, against stock git.
//!
//! Each `static struct attr_check` keeps its own stack (attr.c:910-918, :1186): `convert_attrs()`,
//! `userdiff_find_by_path()` and `whitespace_rule()` each read a directory's file once, and read it
//! again after the lookups left the directory and came back. So the reports follow the order of the
//! lookups a command makes: the index walk, then each `diff_flush()` pass over the queue
//! (diff.c:7190-7300), with range-diff's two `git log` children reading theirs afresh.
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
        let root = std::env::temp_dir().join(format!("zvcs-diff-attr-order-{}-{seq}", std::process::id()));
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

impl Fixture {
    fn touch(&self, stamp: &str, paths: &[&str]) {
        let status = Command::new("touch").args(["-t", stamp]).args(paths).current_dir(self.repo()).status();
        assert!(status.unwrap().success());
    }
}

/// Three commits over files at the root and in `sub`, both with a broken `.gitattributes`; then
/// edits in both, and a stat-dirty clean `a3.t`. `racy` puts every entry's mtime after the index's.
fn broken(racy: bool) -> Option<Fixture> {
    let f = Fixture::empty()?;
    f.write(".gitattributes", "*.zz @root\n*.t text\n");
    f.write("sub/.gitattributes", "*.zz @sub\n");
    let files = ["a1.t", "a2.t", "a3.t", "sub/b1.t", "sub/b2.t", "sub/b3.t"];
    for name in files {
        f.write(name, "one\n");
    }
    f.git(&["add", "."]);
    f.git(&["commit", "-q", "-m", "one"]);
    for (n, pair) in [["a1.t", "sub/b1.t"], ["a2.t", "sub/b2.t"]].iter().enumerate() {
        for name in pair {
            f.write(name, &format!("one\ntwo {n}\n"));
        }
        f.git(&["commit", "-q", "-a", "-m", "more"]);
    }
    f.touch("202001010000", &files);
    f.touch("202001010000", &[".gitattributes", "sub/.gitattributes"]);
    f.git(&["update-index", "-q", "--refresh"]);
    for name in ["a1.t", "a2.t", "sub/b1.t"] {
        f.write(name, "one\nthree\n");
    }
    f.touch("202101010000", &["a1.t", "a2.t", "a3.t", "sub/b1.t"]);
    if racy {
        f.touch("201901010000", &[".git/index"]);
    }
    Some(f)
}

const WORKTREE: &str = "diff
    diff --stat
    diff --stat -p
    diff --raw
    diff --name-only
    diff --check
    diff HEAD
    diff --cached HEAD~1
    diff-files
    diff-files -p
    diff-files --stat
    diff-files --stat -p
    diff-files --check
    diff-files -p -- a3.t
    diff-files -p -- sub
    diff-index -p HEAD
    diff-index --stat HEAD
    diff-index --check HEAD";

#[test]
fn a_stat_dirty_work_tree_reports_in_lookup_order() {
    let Some(f) = broken(false) else { return };
    f.compare(WORKTREE);
}

#[test]
fn a_racily_clean_work_tree_reports_in_lookup_order() {
    let Some(f) = broken(true) else { return };
    f.compare(WORKTREE);
}

#[test]
fn commits_report_in_lookup_order() {
    let Some(f) = broken(false) else { return };
    f.compare(
        "diff HEAD~1 HEAD
         diff-tree -p HEAD
         diff-tree --stat -p HEAD
         show
         show HEAD HEAD~1
         show -p --stat HEAD HEAD~1
         log -p
         log --stat
         log -p --stat
         format-patch --stdout -1
         format-patch --stdout -2
         range-diff HEAD~2..HEAD HEAD~2..HEAD",
    );
}

#[test]
fn no_index_operands_are_converted_like_tracked_paths() {
    let Some(f) = broken(false) else { return };
    f.write("crlf.t", "one\r\nthree\r\n");
    f.compare(
        "diff --no-index a1.t a3.t
         diff --no-index --stat a1.t a3.t
         diff --no-index a1.t sub/b1.t
         diff --no-index --check a1.t sub/b3.t
         diff --no-index a1.t crlf.t
         diff --no-index --stat a3.t crlf.t",
    );
}
