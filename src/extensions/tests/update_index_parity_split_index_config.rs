//! `core.splitIndex` acts on the index `update-index` reads, checked against stock on twin
//! fixtures.
//!
//! `repo_read_index()` (builtin/update-index.c:1110) ends in `post_read_index_from()`'s
//! `tweak_split_index()` (read-cache.c:1946-1960, :2382-2385), even when there is no index file
//! to read: `true` calls `add_split_index()` on an index that is not split, which sets
//! `SPLIT_INDEX_ORDERED` (split-index.c:452-457), and `false` calls `remove_split_index()` on
//! one that is, which sets `SOMETHING_CHANGED`. Either makes `cache_changed` non-zero, so the
//! index is written (builtin/update-index.c:1309) split or whole. `stash push` hands its
//! unsplit temporary index to such an `update-index` child, whose new shared index is left
//! behind in `$GIT_DIR`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

fn git(bin: &str, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    (
        out.status.code().expect("no signal"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[derive(Clone, Copy)]
enum Index {
    Missing,
    Whole,
    Split,
}

/// `a` committed with an old mtime and refreshed, so no entry is racy; the index then removed,
/// kept whole, or split by stock.
fn fixture(stock: &str, label: &str, index: Index) -> PathBuf {
    let root = std::env::temp_dir().join(format!("zvcs-split-config-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let ok = |args: &[&str]| {
        let args = [&["-c", "maintenance.auto=false"], args].concat();
        assert_eq!(git(stock, &dir, &args).0, 0, "{args:?}");
    };
    ok(&["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a"), "a\n").unwrap();
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
    std::fs::File::options().write(true).open(dir.join("a")).unwrap().set_modified(past).unwrap();
    ok(&["add", "a"]);
    ok(&["commit", "-q", "-m", "one"]);
    match index {
        Index::Missing => std::fs::remove_file(dir.join(".git/index")).unwrap(),
        Index::Whole => {}
        Index::Split => ok(&["update-index", "--split-index"]),
    }
    dir
}

/// Exit code, stdout, stderr, whether the index exists and carries a `link` extension, and
/// how many shared indexes `$GIT_DIR` holds.
fn run(bin: &str, stock: &str, label: &str, index: Index, args: &[&str]) -> ((i32, String, String), Option<bool>, usize) {
    let dir = fixture(stock, label, index);
    let out = git(bin, &dir, args);
    let link = std::fs::read(dir.join(".git/index")).ok().map(|b| b.windows(4).any(|w| w == b"link"));
    let shared = std::fs::read_dir(dir.join(".git"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("sharedindex."))
        .count();
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    (out, link, shared)
}

fn same(label: &str, index: Index, args: &[&str]) {
    let Some(stock) = stock_git() else { return };
    let theirs = run(stock, stock, &format!("{label}-stock"), index, args);
    let ours = run(ZVCS, stock, &format!("{label}-zvcs"), index, args);
    assert_eq!(ours, theirs, "{args:?}");
}

#[test]
fn true_splits_a_whole_index_a_refresh_leaves_unchanged() {
    same("refresh", Index::Whole, &["-c", "core.splitIndex=true", "update-index", "-q", "--refresh"]);
}

#[test]
fn true_splits_the_empty_index_a_missing_file_reads_as() {
    same("missing", Index::Missing, &["-c", "core.splitIndex=true", "update-index"]);
}

#[test]
fn no_split_index_unsplits_what_true_split_on_the_read() {
    same(
        "missing-no-split",
        Index::Missing,
        &["-c", "core.splitIndex=true", "update-index", "--no-split-index"],
    );
}

#[test]
fn false_writes_a_split_index_whole_even_under_split_index() {
    same("unsplit", Index::Split, &["-c", "core.splitIndex=false", "update-index"]);
    same(
        "unsplit-split",
        Index::Split,
        &["-c", "core.splitIndex=false", "update-index", "--split-index"],
    );
}
