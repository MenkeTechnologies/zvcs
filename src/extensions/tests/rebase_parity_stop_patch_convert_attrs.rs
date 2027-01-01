//! How often a stopped rebase reports a broken `.gitattributes`, and where, against stock.
//!
//! `convert_attrs()` keeps one attribute check for the process (convert.c:1319-1326), so the
//! broken file is reported through it once, by whoever asks first. After a conflicted merge that
//! is the index write, when an entry is racily clean: `ce_compare_data()` converts its file
//! (read-cache.c:2916-2917, :231-245), ahead of `could not apply`. When none is, it is the stop's
//! patch: `diff_populate_filespec()` asks `would_convert_to_git()` in `reuse_worktree_file()`
//! (diff.c:4409, :4505-4506), after it.
//!
//! `f` is the same on both branches, so the rebase never rewrites it and its mtime decides which
//! of the two happens: 2099 is racy against any index, 2020 against none. Nothing depends on
//! where in a second the commands run. Skipped when no stock git is available.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const ZVCS: &str = env!("CARGO_BIN_EXE_git");
const OLD: u64 = 1_577_836_800;
const FUTURE: u64 = 4_070_908_800;
const REPORT: &str = "is not a valid attribute name: .gitattributes:";

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(bin: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn set_mtime(path: &Path, secs: u64) {
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

/// `main` and `onto` each replace the last line of `.gitattributes`, `base` above it (absent when
/// `base` is empty), so the pick stops on it with conflict markers inside. They share `f`, dated
/// `mtime`, and the index is refreshed.
fn fixture(stock: &str, root: &Path, mtime: u64, base: &str) -> PathBuf {
    let dir = root.join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        let out = git(stock, &dir, args);
        assert_eq!(out.0, Some(0), "{args:?}: {out:?}");
    };
    let commit = |file: &str, body: &str, message: &str| {
        std::fs::write(dir.join(file), body).unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", message]);
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    if !base.is_empty() {
        commit(".gitattributes", &format!("{base}*.y text\n"), "attributes");
    }
    commit("f", "one\n", "base");
    run(&["checkout", "-q", "-b", "onto"]);
    commit(".gitattributes", &format!("{base}*.x text\n"), "onto");
    run(&["checkout", "-q", "main"]);
    commit(".gitattributes", &format!("{base}* text=auto\n"), "norm");
    set_mtime(&dir.join("f"), mtime);
    set_mtime(&dir.join(".gitattributes"), OLD);
    run(&["update-index", "-q", "--refresh"]);
    dir
}

type Outcome = ((Option<i32>, String, String), String, String, Option<Vec<u8>>);

fn outcome(bin: &str, stock: &str, tag: &str, mtime: u64, base: &str) -> Outcome {
    let root = Root(std::env::temp_dir().join(format!("zvcs-rebase-stop-attrs-{tag}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&root.0);
    let dir = fixture(stock, &root.0, mtime, base);
    let out = git(bin, &dir, &["rebase", "onto"]);
    let patch = std::fs::read(dir.join(".git/rebase-merge/patch")).ok();
    (out, git(stock, &dir, &["ls-files", "-s"]).1, git(stock, &dir, &["status", "--porcelain"]).1, patch)
}

/// Runs `rebase onto` with both on twin fixtures; answers how many reports stock printed before
/// and after its `could not apply` line.
fn compare(tag: &str, mtime: u64, base: &str) -> Option<(usize, usize)> {
    let stock = stock_git()?;
    let theirs = outcome(stock, stock, &format!("{tag}-stock"), mtime, base);
    let ours = outcome(ZVCS, stock, &format!("{tag}-ours"), mtime, base);
    assert_eq!(ours, theirs);
    let (before, after) = theirs.0.2.split_once("could not apply").expect("the pick conflicts");
    Some((before.matches(REPORT).count(), after.matches(REPORT).count()))
}

#[test]
fn without_a_racy_entry_the_stop_patch_reads_the_conversion_attributes() {
    let Some((before, after)) = compare("old", OLD, "") else { return };
    // The patch's `diff`, `whitespace` and conversion checks each read the file.
    assert_eq!((before, after), (1, 3));
}

#[test]
fn with_a_racy_entry_the_index_write_has_read_them_already() {
    let Some((before, after)) = compare("racy", FUTURE, "") else { return };
    assert_eq!((before, after), (2, 2));
}

/// Two regular files whose `diff` attribute says binary are reported as differing without being
/// read (diff.c:3700-3701, :3947-3949), and ask no whitespace rule either.
#[test]
fn a_pair_its_driver_calls_binary_is_not_read_for_the_patch() {
    let Some((before, after)) = compare("binary", OLD, ".gitattributes -diff\n") else { return };
    assert_eq!((before, after), (1, 1));
}
