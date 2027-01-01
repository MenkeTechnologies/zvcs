//! `stash create`, `stash push -k` and `stash apply --index` against stock under
//! `core.splitIndex=true`, comparing the index each leaves behind and the shared indexes in
//! `$GIT_DIR`.
//!
//! Each writes the index more than once from one in-core `index_state`, and what a split write
//! puts in the split half depends on what that state still knows:
//!
//! * `do_create_stash()` refreshes and writes the index, then `write_index_as_tree()` writes the
//!   same in-core index again (builtin/stash.c:1523-1528, :1561). A racily clean entry the
//!   refresh verified is `CE_UPTODATE`, which keeps it out of the split half
//!   (split-index.c:283-294).
//! * `stash -k` ends with a `checkout --no-overlay <i_tree> -- :/` child, whose
//!   `checkout_entry()` leaves a file `ie_match_stat()` calls clean alone (entry.c:513-539), so
//!   its entry keeps its stat data.
//! * `stash apply --index` writes the merge's index, whose write made a new shared index, and
//!   `reset_tree()` refreshes and unpacks that same in-core index: `SPLIT_INDEX_ORDERED` stays
//!   set in `cache_changed` (read-cache.c:3362-3365, unpack-trees.c:1953-1955), so the reset's
//!   write makes a new shared index too, with every entry the refresh verified in it.
//!
//! The index files are compared with only the filesystem facts masked: `ctime`, `mtime`, `dev`,
//! `ino`, `uid`, `gid`, the shared index's id in `link`, and the checksum.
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

fn run(bin: &str, dir: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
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

fn ok(bin: &str, dir: &Path, home: &Path, args: &[&str]) {
    let out = run(bin, dir, home, args);
    assert!(out.status.success(), "`{bin} {args:?}` failed: {out:?}");
}

fn set_mtime(path: &Path, secs: u64) {
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

/// The index file with every entry's filesystem facts zeroed, the `link` extension's shared
/// index id zeroed, and the checksum dropped.
fn masked_index(dir: &Path) -> Vec<u8> {
    let mut b = std::fs::read(dir.join(".git/index")).unwrap();
    assert_eq!(&b[..4], b"DIRC");
    let n = u32::from_be_bytes(b[8..12].try_into().unwrap());
    let mut pos = 12;
    for _ in 0..n {
        b[pos..pos + 24].fill(0);
        b[pos + 28..pos + 36].fill(0);
        let flags = u16::from_be_bytes([b[pos + 60], b[pos + 61]]);
        let name_at = pos + 62 + if flags & 0x4000 != 0 { 2 } else { 0 };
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

fn shared_index_count(dir: &Path) -> usize {
    std::fs::read_dir(dir.join(".git"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("sharedindex."))
        .count()
}

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// `a`..`e` committed under `core.splitIndex=true`, `a` dated 2099 so it stays racy, `b`..`e`
    /// dated 2020 and refreshed; then `d` rewritten unstaged with an old mtime and `e` changed
    /// and staged, so `e`'s entry is racy against the index `add` wrote.
    fn new(stock: &str, tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-stash-split-marks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let f = Fixture { root };
        for side in ["stock", "ours"] {
            let dir = f.root.join(side);
            std::fs::create_dir_all(&dir).unwrap();
            let git = |args: &[&str]| ok(stock, &dir, &f.root, args);
            git(&["init", "-q", "-b", "main", "."]);
            git(&["config", "core.splitIndex", "true"]);
            git(&["config", "maintenance.auto", "false"]);
            for p in ["a", "b", "c", "d", "e"] {
                std::fs::write(dir.join(p), format!("{p}\n")).unwrap();
            }
            set_mtime(&dir.join("a"), 4_070_908_800);
            git(&["add", "."]);
            git(&["commit", "-q", "-m", "one"]);
            git(&["update-index", "--split-index"]);
            for p in ["b", "c", "d", "e"] {
                set_mtime(&dir.join(p), 1_577_836_800);
            }
            git(&["update-index", "-q", "--refresh"]);
            std::fs::write(dir.join("d"), "x\n").unwrap();
            set_mtime(&dir.join("d"), 1_577_840_400);
            std::fs::write(dir.join("e"), "s\n").unwrap();
            git(&["add", "e"]);
        }
        f
    }

    fn both(&self, stock: &str, args: &[&str]) {
        let (s, o) = (self.root.join("stock"), self.root.join("ours"));
        let theirs = run(stock, &s, &self.root, args);
        let ours = run(BIN, &o, &self.root, args);
        let shape = |out: &Output, dir: &Path| {
            (out.status.code(), out.stderr.clone(), masked_index(dir), shared_index_count(dir))
        };
        assert_eq!(shape(&ours, &o), shape(&theirs, &s), "{args:?}");
    }
}

#[test]
fn stash_create_writes_the_index_its_refresh_verified() {
    let Some(stock) = stock_git() else { return };
    let f = Fixture::new(stock, "create");
    f.both(stock, &["stash", "create"]);
}

#[test]
fn stash_keep_index_leaves_clean_files_and_their_entries_alone() {
    let Some(stock) = stock_git() else { return };
    let f = Fixture::new(stock, "keep");
    f.both(stock, &["stash", "-k", "-q"]);
}

#[test]
fn stash_apply_index_resets_onto_a_new_shared_index_again() {
    let Some(stock) = stock_git() else { return };
    let f = Fixture::new(stock, "apply-index");
    for side in ["stock", "ours"] {
        ok(stock, &f.root.join(side), &f.root, &["stash", "-q"]);
    }
    f.both(stock, &["stash", "apply", "--index", "-q"]);
}
