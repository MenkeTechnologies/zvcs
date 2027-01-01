//! `checkout [<tree-ish>] -- <paths>` and `restore` leave a file that already matches its index entry alone,
//! checked against stock on twin fixtures.
//!
//! `update_some()` keeps the index entry the tree agrees with in place, stat data and all
//! (builtin/checkout.c:214-229), and `checkout_entry()` returns before writing when
//! `ie_match_stat()` finds that entry's file unchanged (entry.c:513-539), a racily clean one
//! after comparing its content. Only a path whose blob or mode the tree changes, or whose file
//! changed, is rewritten. `stash push -k` reaches this through its `checkout --no-overlay
//! <i_tree> -- :/` child, and `restore` runs the same `checkout_paths()`.
//!
//! `ie_match_stat()` compares a filtered file through its clean filter, so a CRLF file under
//! `core.autocrlf` is unchanged too. `check_path()` calls a file seen through a symlinked parent
//! missing (entry.c:429-440): the link is replaced by a directory and every file written.
//!
//! Skipped when no stock git is available.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn run(bin: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap()
}

fn set_mtime(path: &Path, secs: u64) {
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

fn mtime(path: &Path) -> u64 {
    let m = std::fs::metadata(path).unwrap().modified().unwrap();
    m.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()
}

const OLD: u64 = 1_577_836_800;
const FUTURE: u64 = 4_070_908_800;

/// `a` racy (dated 2099), `b`, `c` clean and dated 2020, `c` then edited in the worktree with
/// its old date kept so only its size gives it away; `side` changes `b`.
fn fixture(stock: &str, root: &Path) -> PathBuf {
    let dir = root.join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    let ok = |args: &[&str]| {
        let out = run(stock, &dir, &[&["-c", "maintenance.auto=false"], args].concat());
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    ok(&["init", "-q", "-b", "main"]);
    for p in ["a", "b", "c"] {
        std::fs::write(dir.join(p), format!("{p}\n")).unwrap();
    }
    ok(&["add", "."]);
    ok(&["commit", "-q", "-m", "one"]);
    ok(&["branch", "side"]);
    ok(&["checkout", "-q", "side"]);
    std::fs::write(dir.join("b"), "side\n").unwrap();
    ok(&["commit", "-q", "-a", "-m", "side"]);
    ok(&["checkout", "-q", "main"]);
    set_mtime(&dir.join("a"), FUTURE);
    for p in ["b", "c"] {
        set_mtime(&dir.join(p), OLD);
    }
    ok(&["update-index", "-q", "--refresh"]);
    std::fs::write(dir.join("c"), "changed\n").unwrap();
    set_mtime(&dir.join("c"), OLD);
    dir
}

/// Exchanges the worktree side of the fixture for the named variant.
type Prepare = fn(&str, &Path);

fn plain(_: &str, _: &Path) {}

/// `c` a CRLF file normalized to LF by `core.autocrlf`, clean and dated 2020.
fn crlf(stock: &str, dir: &Path) {
    std::fs::write(dir.join("c"), "one\r\ntwo\r\n").unwrap();
    for args in [
        &["config", "core.autocrlf", "true"][..],
        &["add", "c"],
        &["commit", "-q", "-m", "crlf"],
    ] {
        assert!(run(stock, dir, args).status.success(), "{args:?}");
    }
    set_mtime(&dir.join("c"), OLD);
    assert!(run(stock, dir, &["update-index", "-q", "--refresh"]).status.success());
}

/// Exit code, stderr, and which of `a`, `b`, `c` kept the date the fixture gave it.
fn outcome(bin: &str, stock: &str, tag: &str, prepare: Prepare, args: &[&str]) -> (Option<i32>, Vec<u8>, Vec<(String, bool)>) {
    let root = std::env::temp_dir().join(format!("zvcs-checkout-skip-clean-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = fixture(stock, &root);
    prepare(stock, &dir);
    let out = run(bin, &dir, args);
    let kept = [("a", FUTURE), ("b", OLD), ("c", OLD)]
        .iter()
        .map(|(p, when)| (p.to_string(), mtime(&dir.join(p)) == *when))
        .collect();
    let _ = std::fs::remove_dir_all(&root);
    (out.status.code(), out.stderr, kept)
}

fn same_over(tag: &str, prepare: Prepare, args: &[&str]) {
    let Some(stock) = stock_git() else { return };
    let theirs = outcome(stock, stock, &format!("{tag}-stock"), prepare, args);
    let ours = outcome(BIN, stock, &format!("{tag}-ours"), prepare, args);
    assert_eq!(ours, theirs, "{args:?}");
}

fn same(tag: &str, args: &[&str]) {
    same_over(tag, plain, args);
}

#[test]
fn head_paths_rewrite_only_the_changed_file() {
    same("head", &["checkout", "HEAD", "--", ":/"]);
}

#[test]
fn no_overlay_paths_rewrite_only_the_changed_file() {
    same("no-overlay", &["checkout", "--no-overlay", "HEAD", "--", ":/"]);
}

#[test]
fn another_tree_rewrites_what_it_changes_and_the_changed_file() {
    same("side", &["checkout", "side", "--", "a", "b", "c"]);
}

#[test]
fn restore_from_a_tree_rewrites_only_the_changed_file() {
    same("restore-head", &["restore", "-s", "HEAD", "."]);
    same("restore-side", &["restore", "-s", "side", "."]);
    same("restore-both", &["restore", "-SW", "-s", "HEAD", "."]);
}

#[test]
fn a_clean_file_behind_autocrlf_is_left_alone() {
    same_over("crlf-head", crlf, &["checkout", "HEAD", "--", "."]);
    same_over("crlf-index", crlf, &["checkout", "--", "."]);
    same_over("crlf-restore", crlf, &["restore", "."]);
}

#[test]
fn files_behind_a_symlinked_parent_are_all_written() {
    let Some(stock) = stock_git() else { return };
    for (n, args) in [&["checkout", "--", "."][..], &["restore", "."], &["checkout", "HEAD", "--", "."]]
        .into_iter()
        .enumerate()
    {
        let outcome = |bin: &str, tag: &str| {
            let root = std::env::temp_dir().join(format!("zvcs-checkout-symlinked-{tag}-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let dir = fixture(stock, &root);
            std::fs::create_dir(dir.join("s")).unwrap();
            for p in ["s/x", "s/y"] {
                std::fs::write(dir.join(p), p).unwrap();
                set_mtime(&dir.join(p), OLD);
            }
            assert!(run(stock, &dir, &["add", "s"]).status.success());
            assert!(run(stock, &dir, &["commit", "-q", "-m", "s"]).status.success());
            std::fs::write(dir.join("s/y"), "edited\n").unwrap();
            std::fs::rename(dir.join("s"), dir.join("t")).unwrap();
            std::os::unix::fs::symlink("t", dir.join("s")).unwrap();
            let out = run(bin, &dir, args);
            let left: Vec<_> = ["s/x", "s/y", "t/x", "t/y"]
                .iter()
                .map(|p| std::fs::read(dir.join(p)).ok())
                .collect();
            let is_dir = std::fs::symlink_metadata(dir.join("s")).unwrap().is_dir();
            let _ = std::fs::remove_dir_all(&root);
            (out.status.code(), out.stderr, is_dir, left)
        };
        assert_eq!(outcome(BIN, "ours"), outcome(stock, "stock"), "{args:?}");
    }
}
