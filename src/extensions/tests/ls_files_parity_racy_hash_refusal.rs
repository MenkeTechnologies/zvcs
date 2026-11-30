//! An unparsable `core.bigFileThreshold` meets a racily clean tracked file read by a command that
//! never writes the index, against stock git.
//!
//! `ce_compare_data()` hands the file to `index_fd()` (read-cache.c:231-245), which asks for the
//! threshold unless a required filter driver streams the path (object-file.c:952-957). `ls-files
//! -m` reaches it through `ie_modified()` for every entry it stats: all of them unless a single
//! pathspec item prefilters (builtin/ls-files.c:436-476), none when `--deduplicate` skips past a
//! `--cached` line, and only after the lines of the entries before it. `diff`, `diff-index` and
//! `diff-files` reach it through `ie_match_stat()` before anything is queued.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// `a`, `f`, `g` and `z` committed and racily clean, `g` with a `filter=up` attribute; with
    /// `modify_a`, `a` is then rewritten to a new size under an old mtime, a change `ie_modified()`
    /// settles from the stat alone.
    fn new(stock: &str, modify_a: bool) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("zvcs-ls-files-racy-refusal-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let f = Fixture { root };
        let repo = f.root.join("repo");
        let git = |args: &[&str]| assert!(f.cmd(stock, args).status().unwrap().success(), "{args:?}");
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".git/info/attributes"), "g filter=up\n").unwrap();
        for name in ["a", "f", "g", "z"] {
            std::fs::write(repo.join(name), format!("{name}\n")).unwrap();
        }
        git(&["-c", "filter.up.clean=cat", "add", "a", "f", "g", "z"]);
        git(&["-c", "maintenance.auto=false", "commit", "-q", "-m", "i"]);
        if modify_a {
            std::fs::write(repo.join("a"), "aa\n").unwrap();
            f.touch("201001010000", "a");
        }
        // Every entry's mtime is not older than the index's own.
        f.touch("202001010000", ".git/index");
        f
    }

    fn touch(&self, stamp: &str, path: &str) {
        let status = Command::new("touch").args(["-t", stamp, path]).current_dir(self.root.join("repo")).status();
        assert!(status.unwrap().success());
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

    fn run(&self, bin: &str, args: &[&str]) -> (String, String, i32) {
        let out = self.cmd(bin, args).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap(),
        )
    }
}

const BAD: &str = "fatal: bad numeric config value 'warn' for 'core.bigfilethreshold': invalid unit\n";

/// Run `args`, after the threshold and filter driver settings, through stock git and zvcs, each on
/// a fixture of its own, and compare.
fn same(stock: &str, modify_a: bool, args: &[&str]) -> (String, String, i32) {
    let mut argv = vec!["-c", "core.bigFileThreshold=warn", "-c", "filter.up.clean=cat", "-c", "filter.up.required=true"];
    argv.extend_from_slice(args);
    let want = Fixture::new(stock, modify_a).run(stock, &argv);
    let got = Fixture::new(stock, modify_a).run(BIN, &argv);
    assert_eq!(got, want, "git {args:?}");
    want
}

#[test]
fn ls_files_modified_dies_at_the_first_racy_file_it_hashes() {
    let Some(stock) = stock_git::stock_git() else { return };
    // `a` is listed, then `f` dies.
    let (out, err, code) = same(stock, true, &["ls-files", "-m"]);
    assert_eq!((out.as_str(), err.as_str(), code), ("a\n", BAD, 128));
    // A lone item keeps `f` from being stat()ed; `g` is streamed through its driver.
    let (_, _, code) = same(stock, true, &["ls-files", "-m", "g"]);
    assert_eq!(code, 0);
    // Two items, or an exclusion, and every entry is asked.
    let (_, err, _) = same(stock, true, &["ls-files", "-m", "a", "g"]);
    assert_eq!(err, BAD);
    same(stock, true, &["ls-files", "-m", "--", ":!f"]);
    // `--deduplicate` moves to the next name right after each `--cached` line.
    let (_, _, code) = same(stock, true, &["ls-files", "--deduplicate", "-c", "-m"]);
    assert_eq!(code, 0);
}

#[test]
fn a_diff_of_the_worktree_dies_before_it_queues_anything() {
    let Some(stock) = stock_git::stock_git() else { return };
    let (_, err, code) = same(stock, false, &["diff", "--stat"]);
    assert_eq!((err.as_str(), code), (BAD, 128));
    let (_, _, code) = same(stock, false, &["diff", "--", "g"]);
    assert_eq!(code, 0);
    same(stock, false, &["diff", "HEAD"]);
    same(stock, false, &["diff-index", "HEAD"]);
    let (_, _, code) = same(stock, false, &["diff", "--cached"]);
    assert_eq!(code, 0);
}
