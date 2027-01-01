//! `diff-files`, `diff-index` and `diff-tree` take a path's word regex from its userdiff driver and
//! honour `-W`, against stock git.
//!
//! `init_diff_words_data()` asks the pre-image's driver, then the post-image's (diff.c:2347-2348),
//! whatever command queued the pair, and a pattern that does not compile dies at the pair that needs
//! it. `-W` sets `XDL_EMIT_FUNCCONTEXT` for the same pairs. A submodule that is only dirty has equal
//! ids on both sides, so `builtin_diffstat()` counts nothing for it (diff.c:4188-4211).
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
        let root = std::env::temp_dir().join(format!("zvcs-plumbing-words-{}-{seq}", std::process::id()));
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

/// `a.c`, `b.w` with a configured driver and a `sm` repository, one commit, then an edit of each.
fn edited() -> Option<Fixture> {
    let f = Fixture::empty()?;
    f.write(".gitattributes", "*.c diff=cpp\n*.w diff=ww\n");
    f.git(&["config", "diff.ww.wordRegex", "[a-z]+|[0-9]"]);
    let function = |n: u32, call: &str| {
        format!("int f{n}(int a_b)\n{{\n\tint x = a_b + {n};\n\n\tx++;\n\tx++;\n\tx++;\n\treturn {call}(x);\n}}\n\n")
    };
    f.write("a.c", &(1..6).map(|n| function(n, "foo")).collect::<String>());
    f.write("b.w", "foo bar-baz 12\nend\n");
    f.git(&["init", "-q", "-b", "main", "sm"]);
    f.write("sm/f", "1\n");
    f.git(&["-C", "sm", "add", "f"]);
    f.git(&["-C", "sm", "commit", "-q", "-m", "sm"]);
    f.git(&["-c", "advice.addEmbeddedRepo=false", "add", "."]);
    f.git(&["commit", "-q", "-m", "one"]);
    f.write("a.c", &(1..6).map(|n| function(n, if n == 3 { "bar" } else { "foo" })).collect::<String>());
    f.write("b.w", "foo bar+baz 13\nend\n");
    f.write("sm/f", "1\n2\n");
    Some(f)
}

#[test]
fn word_diffs_split_by_the_drivers_regex() {
    let Some(f) = edited() else { return };
    f.compare(
        "diff-files -p --word-diff
         diff-files -p --color-words
         diff-files -p --word-diff --word-diff-regex=[a-z]
         diff-index -p --word-diff HEAD
         diff-index -p --word-diff=porcelain HEAD
         -c diff.ww.wordRegex=[ diff-files -p --word-diff
         -c diff.ww.wordRegex=[ diff-index -p --word-diff HEAD
         -c diff.ww.wordRegex=[ diff-files -p",
    );
    f.git(&["commit", "-q", "-a", "-m", "two"]);
    f.compare(
        "diff-tree -p --word-diff HEAD
         diff-tree -p --color-words HEAD
         -c diff.ww.wordRegex=[ diff-tree -p --word-diff HEAD",
    );
}

#[test]
fn hunks_grow_to_the_whole_function() {
    let Some(f) = edited() else { return };
    f.compare(
        "diff-files -p -W
         diff-files -p --function-context -U0
         diff-files -p -W --no-function-context
         diff-index -p -W HEAD
         diff-index -p -W --no-function-context HEAD",
    );
}

#[test]
fn a_dirty_submodule_counts_no_lines() {
    let Some(f) = edited() else { return };
    f.compare(
        "diff-files --stat
         diff-files --numstat
         diff-files --shortstat -- sm",
    );
}
