//! An unparsable `core.bigFileThreshold` meets a racily clean tracked file, against stock git.
//!
//! `ce_compare_data()` hands the file to `index_fd()` (read-cache.c:231-245), which asks for
//! the threshold unless a required filter driver streams the path (object-file.c:952-957).
//! The refresh `status` runs reaches it for every racy entry its pathspec matches, and the
//! racy smudge of `do_write_index()` for every racy entry of the index (read-cache.c:2902-2903),
//! so `status <symlink>` and `add <symlink>` die on a racy regular file they never named.
//! `add --refresh` writes only what its refresh replaced (`SKIP_IF_UNCHANGED`,
//! builtin/add.c:690-691), so a refresh that changed nothing never smudges and never dies.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// Stamped on `.git/index`, so every entry's mtime is not older than the index's own.
const PAST: &str = "202001010000";

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// A repository whose `a`, `b` and symlink `l` are all racily clean, with `attributes` as
    /// its `.git/info/attributes`.
    fn new(stock: &str, attributes: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("zvcs-status-racy-bft-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let f = Fixture { root };
        let repo = f.root.join("repo");
        let git = |args: &[&str]| {
            assert!(f.cmd(stock, args).status().unwrap().success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".git/info/attributes"), attributes).unwrap();
        std::fs::write(repo.join("a"), "hello\n").unwrap();
        std::fs::write(repo.join("b"), "b\n").unwrap();
        std::os::unix::fs::symlink("a", repo.join("l")).unwrap();
        git(&["-c", "filter.up.clean=cat", "add", "a", "b", "l"]);
        git(&["-c", "maintenance.auto=false", "commit", "-q", "-m", "i"]);
        assert!(Command::new("touch").args(["-t", PAST, ".git/index"]).current_dir(&repo).status().unwrap().success());
        f
    }

    fn cmd(&self, bin: &str, args: &[&str]) -> Command {
        let mut c = Command::new(bin);
        c.args(args)
            .current_dir(self.root.join("repo"))
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE");
        c
    }

    fn run(&self, bin: &str, args: &[&str]) -> (String, String, i32, bool) {
        let out = self.cmd(bin, args).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap(),
            self.root.join("repo/.git/index.lock").exists(),
        )
    }
}

/// Run `args` through stock git and zvcs, each on a fixture of its own, and compare.
fn same(stock: &str, attributes: &str, args: &[&str]) -> (String, String, i32, bool) {
    let want = Fixture::new(stock, attributes).run(stock, args);
    let got = Fixture::new(stock, attributes).run(BIN, args);
    assert_eq!(got, want, "git {args:?}");
    want
}

const BAD: &str = "fatal: bad numeric config value 'warn' for 'core.bigfilethreshold': invalid unit\n";

#[test]
fn a_racy_regular_file_reads_the_threshold_where_stock_does() {
    let Some(stock) = stock_git::stock_git() else { return };
    let (_, err, code, lock) = same(stock, "", &["-c", "core.bigFileThreshold=warn", "status", "--porcelain", "l"]);
    assert_eq!((err.as_str(), code, lock), (BAD, 128, false));
    let (_, err, code, _) = same(stock, "", &["-c", "core.bigFileThreshold=warn", "add", "l"]);
    assert_eq!((err.as_str(), code), (BAD, 128));
    // `chmod_pathspec()` reports before the write dies.
    same(stock, "", &["-c", "core.bigFileThreshold=warn", "add", "--chmod=+x", "l"]);
    let (_, _, code, _) = same(stock, "", &["-c", "core.bigFileThreshold=warn", "add", "--refresh", "l"]);
    assert_eq!(code, 0);
}

#[test]
fn a_required_filter_driver_streams_without_reading_the_threshold() {
    let Some(stock) = stock_git::stock_git() else { return };
    let driver = ["-c", "filter.up.clean=cat", "-c", "filter.up.required=true", "-c", "core.bigFileThreshold=warn"];
    let with = |rest: &[&'static str]| -> Vec<&'static str> { driver.iter().chain(rest).copied().collect() };
    // Every regular file is streamed, so neither the refresh nor the smudge asks.
    let (_, _, code, _) = same(stock, "* filter=up\n", &with(&["status", "--porcelain"]));
    assert_eq!(code, 0);
    // The refresh streams `a`; the write's smudge then reaches `b`, which has no driver.
    let (_, err, code, _) = same(stock, "a filter=up\n", &with(&["status", "--porcelain", "a"]));
    assert_eq!((err.as_str(), code), (BAD, 128));
    let (_, _, code, _) = same(stock, "a filter=up\n", &with(&["add", "--refresh", "a"]));
    assert_eq!(code, 0);
}
