//! `rerere forget` over a binary conflict, and `rerere gc` over a corrupt
//! MERGE_RR.
//!
//! `rerere_forget_one_path()` recreates the conflict with `handle_cache()`, which
//! runs `ll_merge()` over the index stages (rerere.c:990-993). A binary side
//! sends that to the binary driver, whose result is our version without conflict
//! markers, so `handle_path()` finds no hunk and the path is
//! `error: could not parse conflict hunks in '<path>'` (rerere.c:1032-1034),
//! not `no remembered resolution`.
//!
//! `rerere_gc()` starts with `setup_rerere()` (rerere.c:1285, :875-893), which
//! reads MERGE_RR, so a corrupt one is `fatal: corrupt MERGE_RR` before any
//! record is pruned.
//!
//! Expectations are stock's, measured on identical fixtures with the environment
//! isolated and dates pinned.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Side {
    root: PathBuf,
}

impl Drop for Side {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn command(bin: &str, root: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(root)
        .env("HOME", root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    cmd
}

impl Side {
    /// A merge of `side` into `main` left conflicted in a text file and a binary
    /// one, with rerere enabled.
    fn new(stock: &str, tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-rerere-fbg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let side = Side { root: root.canonicalize().unwrap() };
        let write = |text: &[u8], bin: &[u8]| {
            std::fs::write(side.root.join("a.txt"), text).unwrap();
            std::fs::write(side.root.join("bin.dat"), bin).unwrap();
        };
        side.ok(stock, &["init", "-q", "-b", "main", "."]);
        side.ok(stock, &["config", "rerere.enabled", "true"]);
        write(b"l1\nl2\nl3\n", b"bin\0base\n");
        side.ok(stock, &["add", "."]);
        side.ok(stock, &["-c", "maintenance.auto=false", "commit", "-qm", "base"]);
        side.ok(stock, &["checkout", "-qb", "side"]);
        write(b"l1\nSIDE\nl3\n", b"bin\0side\n");
        side.ok(stock, &["-c", "maintenance.auto=false", "commit", "-qam", "side"]);
        side.ok(stock, &["checkout", "-q", "main"]);
        write(b"l1\nMAIN\nl3\n", b"bin\0main\n");
        side.ok(stock, &["-c", "maintenance.auto=false", "commit", "-qam", "main"]);
        let merge = command(stock, &side.root)
            .args(["-c", "maintenance.auto=false", "merge", "side"])
            .output()
            .unwrap();
        assert_eq!(merge.status.code(), Some(1), "{}", String::from_utf8_lossy(&merge.stderr));
        side
    }

    /// Twin fixtures: the stock-built one and a copy of it. Every command that
    /// built it ran with `maintenance.auto=false`, so no detached maintenance is
    /// still writing to it while it is copied.
    fn pair(stock: &str, tag: &str) -> (Self, Self) {
        let s = Side::new(stock, &format!("{tag}-s"));
        let root = s.root.with_file_name(format!("zvcs-rerere-fbg-{tag}-z-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let copied = Command::new("cp").arg("-Rp").arg(&s.root).arg(&root).status().unwrap();
        assert!(copied.success());
        (s, Side { root })
    }

    fn ok(&self, bin: &str, args: &[&str]) {
        let out = command(bin, &self.root).args(args).output().unwrap();
        assert!(out.status.success(), "{bin} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// stdout, stderr and exit code, then the MERGE_RR left behind.
    fn run(&self, bin: &str, args: &[&str]) -> (String, String, Option<i32>, Option<Vec<u8>>) {
        let out = command(bin, &self.root).args(args).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
            std::fs::read(self.root.join(".git/MERGE_RR")).ok(),
        )
    }
}

fn compare(tag: &str, prepare: impl Fn(&Side), args: &[&str]) -> Option<(String, String, Option<i32>)> {
    let stock = stock_git()?;
    let (s, z) = Side::pair(stock, tag);
    prepare(&s);
    prepare(&z);
    let want = s.run(stock, args);
    let got = z.run(BIN, args);
    assert_eq!(got, want, "{args:?}");
    Some((want.0, want.1, want.2))
}

/// The binary path cannot be re-merged into conflict hunks; the text path has
/// no recorded resolution. Neither is fatal.
#[test]
fn forget_over_a_binary_conflict_cannot_parse_its_hunks() {
    for args in [&["rerere", "forget", "."][..]] {
        let Some((_, err, code)) = compare("forget", |_| {}, args) else {
            return;
        };
        assert!(err.contains("error: could not parse conflict hunks in 'bin.dat'\n"), "{err}");
        assert_eq!(code, Some(0));
    }
}

/// A MERGE_RR that does not parse stops `rerere gc` before anything is pruned.
#[test]
fn gc_reads_merge_rr_first() {
    for (n, junk) in [b"garbage".as_slice(), b"0123\tx\0".as_slice()].into_iter().enumerate() {
        let Some((_, err, code)) = compare(
            &format!("gc{n}"),
            |side| std::fs::write(side.root.join(".git/MERGE_RR"), junk).unwrap(),
            &["rerere", "gc"],
        ) else {
            return;
        };
        assert_eq!((err.as_str(), code), ("fatal: corrupt MERGE_RR\n", Some(128)));
    }
}

/// `rerere.autoUpdate` staged the replayed resolution, so `a.txt` is at stage 0;
/// `rerere_forget()` first puts its stages back from the resolve-undo records
/// (`unmerge_index()`, rerere.c:1114-1119) and so still forgets it.
#[test]
fn forget_after_autoupdate_restores_the_conflict_from_resolve_undo() {
    let Some(stock) = stock_git() else {
        return;
    };
    let replay = |side: &Side| {
        std::fs::write(side.root.join("a.txt"), "l1\nRES\nl3\n").unwrap();
        side.ok(stock, &["rerere"]);
        side.ok(stock, &["reset", "-q", "--hard"]);
        side.ok(stock, &["config", "rerere.autoUpdate", "true"]);
        let _ = command(stock, &side.root)
            .args(["-c", "maintenance.auto=false", "merge", "side"])
            .output()
            .unwrap();
    };
    let Some((_, err, code)) = compare("autoupdate", replay, &["rerere", "forget", "a.txt"]) else {
        return;
    };
    assert_eq!(
        (err.as_str(), code),
        ("Updated preimage for 'a.txt'\nForgot resolution for 'a.txt'\n", Some(0))
    );
}

/// Every caller of `setup_rerere()` but `status` and `diff` takes
/// `MERGE_RR.lock` with `LOCK_DIE_ON_ERROR` (rerere.c:883-890): a held one is
/// fatal, for recording and clearing alike, and the lock is not removed.
#[test]
fn a_held_merge_rr_lock_is_fatal() {
    let Some(stock) = stock_git() else {
        return;
    };
    for args in [&["rerere"][..], &["rerere", "clear"][..]] {
        let (s, z) = Side::pair(stock, "lock");
        for side in [&s, &z] {
            std::fs::write(side.root.join(".git/MERGE_RR.lock"), "").unwrap();
        }
        let norm = |side: &Side, r: (String, String, Option<i32>, Option<Vec<u8>>)| {
            let root = side.root.display().to_string();
            (r.0, r.1.replace(&root, "ROOT"), r.2, r.3, side.root.join(".git/MERGE_RR.lock").exists())
        };
        let want = norm(&s, s.run(stock, args));
        let got = norm(&z, z.run(BIN, args));
        assert_eq!(got, want, "{args:?}");
        assert!(want.1.starts_with("fatal: Unable to create 'ROOT/.git/MERGE_RR.lock': File exists."), "{}", want.1);
        assert_eq!(want.2, Some(128));
    }
}

/// `rerere diff` over a path whose work-tree file is gone: `read_mmfile()`'s
/// `error:` then the caller's die naming the record by its `git_path()`.
#[test]
fn diff_of_a_missing_work_tree_file_dies() {
    let Some((out, err, code)) =
        compare("diff", |side| std::fs::remove_file(side.root.join("a.txt")).unwrap(), &["rerere", "diff"])
    else {
        return;
    };
    assert_eq!(out, "");
    assert!(err.starts_with("error: Could not stat a.txt: No such file or directory\nfatal: unable to generate diff for '.git/rr-cache/"), "{err}");
    assert_eq!(code, Some(128));
}
