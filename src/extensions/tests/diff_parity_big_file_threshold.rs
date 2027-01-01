//! An unparsable `core.bigFileThreshold` meets a changed file that is not racily clean, against stock
//! git.
//!
//! `diff_populate_filespec()` asks for the threshold when `diff_filespec_is_binary()` checks the size
//! of a side whose content is not loaded yet and whose driver does not settle the question
//! (diff.c:3691-3713, :4551-4556, :4605-4609), so the formats that never look at content list the
//! queue, and the others die at the first pair that asks, after what came before it. A parsable
//! threshold makes the larger side binary.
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
        let root = std::env::temp_dir().join(format!("zvcs-diff-threshold-{}-{seq}", std::process::id()));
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

/// Two commits over a text file, one the `diff` attribute calls text, one `-diff` calls binary, an
/// empty file and a symlink, with every entry clean and older than the index; then an edit of each.
fn changed() -> Option<Fixture> {
    let f = Fixture::empty()?;
    f.write(".gitattributes", "*.t diff\n*.x -diff\n");
    for name in ["a", "attr.t", "empty", "nodiff.x", "same"] {
        f.write(name, if name == "empty" { "" } else { "one\ntwo\n" });
    }
    std::os::unix::fs::symlink("a", f.repo().join("lnk")).unwrap();
    f.git(&["add", "."]);
    f.git(&["commit", "-q", "-m", "one"]);
    for name in ["a", "attr.t", "nodiff.x"] {
        f.write(name, "one\ntwo and a half\n");
    }
    f.git(&["mv", "same", "moved"]);
    f.git(&["add", "."]);
    f.git(&["commit", "-q", "-m", "two"]);
    f.touch("202001010000", &[".gitattributes", "a", "attr.t", "empty", "nodiff.x", "moved"]);
    f.git(&["update-index", "-q", "--refresh"]);
    for name in ["a", "attr.t", "empty", "nodiff.x"] {
        f.write(name, "one\nthree and more\n");
    }
    f.touch("202101010000", &["a", "attr.t", "empty", "nodiff.x"]);
    Some(f)
}

#[test]
fn the_threshold_is_asked_for_by_the_first_unjudged_side() {
    let Some(f) = changed() else { return };
    f.compare(
        "-c core.bigFileThreshold=warn diff
         -c core.bigFileThreshold=warn diff --stat
         -c core.bigFileThreshold=warn diff --raw
         -c core.bigFileThreshold=warn diff --raw -p
         -c core.bigFileThreshold=warn diff --name-only
         -c core.bigFileThreshold=warn diff --text
         -c core.bigFileThreshold=warn diff -- attr.t
         -c core.bigFileThreshold=warn diff --stat -- nodiff.x
         -c core.bigFileThreshold=warn diff -- empty
         -c core.bigFileThreshold=warn diff HEAD
         -c core.bigFileThreshold=warn diff --cached HEAD~1
         -c core.bigFileThreshold=warn diff HEAD~1 HEAD --stat
         -c core.bigFileThreshold=warn diff HEAD:a a
         -c core.bigFileThreshold=warn diff --no-index a attr.t
         -c core.bigFileThreshold=warn diff --no-index a moved
         -c core.bigFileThreshold=warn diff-files
         -c core.bigFileThreshold=warn diff-files -p
         -c core.bigFileThreshold=warn diff-files --stat
         -c core.bigFileThreshold=warn diff-index -p HEAD
         -c core.bigFileThreshold=warn diff-index --cached --stat HEAD~1
         -c core.bigFileThreshold=warn diff-tree -p HEAD
         -c core.bigFileThreshold=warn diff-tree -r HEAD
         -c core.bigFileThreshold=warn show
         -c core.bigFileThreshold=warn show --stat
         -c core.bigFileThreshold=warn show --raw
         -c core.bigFileThreshold=warn log --stat
         -c core.bigFileThreshold=warn format-patch --stdout -1
         -c core.bigFileThreshold=warn range-diff HEAD~1..HEAD HEAD~1..HEAD",
    );
}

#[test]
fn a_side_over_the_threshold_is_binary() {
    let Some(f) = changed() else { return };
    f.compare(
        "-c core.bigFileThreshold=1 diff
         -c core.bigFileThreshold=1 diff --stat
         -c core.bigFileThreshold=1 diff --text
         -c core.bigFileThreshold=1 diff --binary
         -c core.bigFileThreshold=1 diff-files -p
         -c core.bigFileThreshold=1 diff-index --cached --stat HEAD~1
         -c core.bigFileThreshold=1 diff-tree -p HEAD
         -c core.bigFileThreshold=1 show --stat
         -c core.bigFileThreshold=1 log -p --stat
         -c core.bigFileThreshold=1 format-patch --stdout -1
         -c core.bigFileThreshold=1 diff --no-index a moved",
    );
}
