//! Commands that rebuild the index keep it split the way stock does, checked on twin fixtures:
//! the index each leaves (filesystem facts masked), the number of shared indexes in `$GIT_DIR`,
//! and the arguments of every `post-index-change` hook run.
//!
//! * `unpack_trees()` hands the source index's `split_index` and `SPLIT_INDEX_ORDERED` to its
//!   result (unpack-trees.c:1944-1957), so `checkout -f` and a rebase's `checkout_onto()` write
//!   a split index again.
//! * `git apply --index` removes an entry before it adds the patched one (apply.c:4718-4725), so
//!   the new entry has no place in the shared half: the split half deletes the old one and
//!   carries the new one whole. `stash push -- <path>` and `stash apply --index` run it.
//! * `core.splitIndex=true` splits an unsplit index as it is read (`tweak_split_index()`,
//!   read-cache.c:1946-1960), whatever command then writes it.
//! * `save_state()` refreshes in the merge process and its `stash create` child refreshes and
//!   writes once more (builtin/merge.c:350-366, builtin/stash.c:1523-1528), while
//!   `try_merge_strategy()` writes only under `cache_changed` (read-cache.c:3333).
//!
//! `a` is dated 2099, so every `has_racy_timestamp()` question has one answer whatever the clock
//! says. Skipped when no stock git is available.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

const BIN: &str = env!("CARGO_BIN_EXE_git");
const OLD: u64 = 1_577_836_800;
const FUTURE: u64 = 4_070_908_800;

fn run(bin: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin)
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
        .unwrap()
}

fn set_mtime(path: &Path, secs: u64) {
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

/// How the repository comes to `core.splitIndex=true`.
#[derive(Clone, Copy)]
enum Split {
    /// Set from the start: the index is split.
    Already,
    /// Set once the index has been written whole.
    OnRead,
    /// Never set.
    Unset,
}

/// Ten files on `main`, `side` changing `b`; then `d` edited in the worktree and, when `staged`,
/// `e` edited and staged, each with an old date.
fn fixture(stock: &str, root: &Path, split: Split, staged: bool) -> PathBuf {
    let dir = root.join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = run(stock, &dir, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    let write = |p: &str, text: &str, when: u64| {
        std::fs::write(dir.join(p), text).unwrap();
        set_mtime(&dir.join(p), when);
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "maintenance.auto", "false"]);
    if let Split::Already = split {
        git(&["config", "core.splitIndex", "true"]);
    }
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    for p in names {
        write(p, &format!("{p}\n"), OLD);
    }
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["checkout", "-q", "-b", "side"]);
    write("b", "side\n", OLD);
    git(&["commit", "-q", "-a", "-m", "side"]);
    git(&["checkout", "-q", "main"]);
    for p in names {
        set_mtime(&dir.join(p), if p == "a" { FUTURE } else { OLD });
    }
    git(&["update-index", "-q", "--refresh"]);
    match split {
        Split::Already => git(&["update-index", "--split-index"]),
        Split::OnRead => git(&["config", "core.splitIndex", "true"]),
        Split::Unset => {}
    }
    write("d", "edited\n", OLD);
    if staged {
        write("e", "staged\n", OLD);
        git(&["add", "e"]);
    }
    let hook = dir.join(".git/hooks/post-index-change");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho \"$1 $2\" >>\"$HOME/hooks\"\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// The index with every entry's filesystem facts and size zeroed, the `link` extension's shared
/// index id zeroed, and the checksum dropped.
fn masked_index(dir: &Path) -> Vec<u8> {
    let mut b = std::fs::read(dir.join(".git/index")).unwrap();
    let n = u32::from_be_bytes(b[8..12].try_into().unwrap());
    let mut pos = 12;
    for _ in 0..n {
        b[pos..pos + 24].fill(0);
        b[pos + 28..pos + 40].fill(0);
        let name_at = pos + 62;
        let nul = b[name_at..].iter().position(|c| *c == 0).unwrap();
        pos += (name_at + nul + 1 - pos).div_ceil(8) * 8;
    }
    let end = b.len() - 20;
    while pos < end {
        let len = u32::from_be_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &b[pos..pos + 4] == b"link" {
            b[pos + 8..pos + 28].fill(0);
        }
        pos += 8 + len;
    }
    b.truncate(end);
    b
}

#[derive(Debug, PartialEq)]
struct Outcome {
    code: Option<i32>,
    stderr: String,
    index: Vec<u8>,
    shared: usize,
    hooks: String,
    status: String,
    staged: String,
}

fn outcome(bin: &str, stock: &str, tag: &str, split: Split, staged: bool, args: &[&str]) -> Outcome {
    let root = std::env::temp_dir().join(format!("zvcs-split-rewrites-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = fixture(stock, &root, split, staged);
    let out = run(bin, &dir, args);
    let index = masked_index(&dir);
    let shared = std::fs::read_dir(dir.join(".git"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("sharedindex."))
        .count();
    let hooks = std::fs::read_to_string(root.join("hooks")).unwrap_or_default();
    let text = |args: &[&str]| String::from_utf8(run(stock, &dir, args).stdout).unwrap();
    let outcome = Outcome {
        code: out.status.code(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        index,
        shared,
        hooks,
        staged: text(&["ls-files", "-s"]),
        status: text(&["status", "--porcelain"]),
    };
    let _ = std::fs::remove_dir_all(&root);
    outcome
}

fn same(tag: &str, split: Split, staged: bool, args: &[&str]) {
    let Some(stock) = stock_git() else { return };
    let theirs = outcome(stock, stock, &format!("{tag}-stock"), split, staged, args);
    let ours = outcome(BIN, stock, &format!("{tag}-ours"), split, staged, args);
    assert_eq!(ours, theirs, "{args:?}");
}

#[test]
fn a_forced_checkout_stays_split() {
    same("checkout-f", Split::Already, true, &["checkout", "-q", "-f", "side"]);
}

#[test]
fn a_rebase_checkout_stays_split() {
    same("rebase", Split::Already, false, &["rebase", "-q", "--autostash", "side"]);
}

#[test]
fn a_pathspec_stash_appends_the_entry_it_reversed() {
    same("stash-path", Split::Already, true, &["stash", "push", "-q", "--", "d"]);
}

#[test]
fn split_index_config_splits_whatever_writes_the_index() {
    same("on-read-reset", Split::OnRead, true, &["reset", "-q"]);
    same("on-read-rm", Split::OnRead, false, &["rm", "-q", "--cached", "c"]);
    same("on-read-restore", Split::OnRead, true, &["restore", "-S", "."]);
}

#[test]
fn a_strategy_merge_writes_the_index_as_often_as_stock() {
    same("merge", Split::Unset, false, &["merge", "-q", "-s", "ort", "--no-ff", "--no-edit", "side"]);
}

/// `create_autostash_internal()` rereads the index after its reset (sequencer.c:4780-4782), so
/// the fast-forward starts from `HEAD`'s entries and the staged edit comes back unstaged.
#[test]
fn a_fast_forward_autostash_does_not_keep_the_staged_entries() {
    same("merge-ff", Split::Unset, true, &["merge", "-q", "--autostash", "side"]);
}

/// `apply_save_autostash_oid()` has no quiet mode (sequencer.c:4841-4861): under `rebase -q` the
/// result is still announced, and an autostash that conflicts is still stored in `refs/stash`.
#[test]
fn a_quiet_rebase_reports_and_keeps_a_conflicting_autostash() {
    let Some(stock) = stock_git() else { return };
    let outcome = |bin: &str, tag: &str| {
        let root = std::env::temp_dir().join(format!("zvcs-split-rewrites-quiet-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = fixture(stock, &root, Split::Unset, false);
        std::fs::write(dir.join("b"), "conflicting\n").unwrap();
        let out = run(bin, &dir, &["rebase", "-q", "--autostash", "side"]);
        let stashes = run(stock, &dir, &["stash", "list"]).stdout;
        let status = run(stock, &dir, &["status", "--porcelain"]).stdout;
        let _ = std::fs::remove_dir_all(&root);
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned(), stashes, status)
    };
    assert_eq!(outcome(BIN, "ours"), outcome(stock, "stock"));
}
