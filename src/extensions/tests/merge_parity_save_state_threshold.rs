//! `merge` over a dirty tree under an unparsable `core.bigFileThreshold`: which
//! process dies first decides what stderr carries.
//!
//! `save_state()` refreshes the index in the merge process before it runs its
//! `stash create` child (builtin/merge.c:350-356), and `create_autostash_internal()`
//! does the same ahead of its own child (sequencer.c:4736-4758). A racily clean
//! entry is hashed by that refresh, so the merge itself dies with the threshold's
//! `fatal:` and nothing else. A file whose size changed is not hashed there; the
//! child hashes it while building `W`, dies, reports `Cannot save the current
//! worktree state`, and the merge follows with `stash failed` or `Cannot autostash`.
//! Both binaries run on identical fixtures and are compared on stderr, exit code
//! and the resulting status.

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(bin: &str, root: &Path, args: &[&str]) -> (String, i32) {
    let out = Command::new(bin)
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .current_dir(root.join("repo"))
        .env("HOME", root.join("home"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    (String::from_utf8_lossy(&out.stderr).into_owned(), out.status.code().expect("no signal"))
}

/// `main` with `a` and `c`, `side` with `a` and `b`, then `a` rewritten. `racy`
/// keeps it the committed size with every mtime in the index's second; otherwise
/// the committed files are dated long before the index and `a` grows.
fn fixture(stock: &str, tag: &str, racy: bool) -> Dir {
    let root = std::env::temp_dir().join(format!("zvcs-merge-save-state-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = Dir(root);
    let repo = dir.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(dir.0.join("home")).unwrap();
    git(stock, &dir.0, &["init", "-q", "-b", "main", "."]);
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for (file, branch) in [("a", "main"), ("b", "side"), ("c", "main")] {
        if branch == "side" {
            git(stock, &dir.0, &["checkout", "-q", "-b", "side"]);
        } else if file == "c" {
            git(stock, &dir.0, &["checkout", "-q", "main"]);
        }
        std::fs::write(repo.join(file), format!("{file}\n")).unwrap();
        if !racy {
            std::fs::File::options().write(true).open(repo.join(file)).unwrap().set_modified(old).unwrap();
        }
        git(stock, &dir.0, &["add", file]);
        git(stock, &dir.0, &["commit", "-q", "-m", file]);
    }
    std::fs::write(repo.join("a"), if racy { "x\n" } else { "xyz\n" }).unwrap();
    dir
}

#[test]
fn the_refresh_or_the_stash_child_dies_first_as_stock_orders_them() {
    let Some(stock) = stock_git::stock_git() else {
        return;
    };
    for (i, (racy, args)) in [
        (true, vec!["merge", "-s", "ort", "-s", "resolve", "side"]),
        (true, vec!["merge", "--autostash", "side"]),
        (false, vec!["merge", "side"]),
        (false, vec!["merge", "--autostash", "side"]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = args;
        args.splice(0..0, ["-c", "core.bigFileThreshold=input"]);
        let mut seen = Vec::new();
        for (j, bin) in [stock, ZVCS].into_iter().enumerate() {
            let dir = fixture(stock, &format!("{i}-{j}"), racy);
            let (stderr, code) = git(bin, &dir.0, &args);
            let status = Command::new(stock)
                .args(["status", "--porcelain"])
                .current_dir(dir.0.join("repo"))
                .env("HOME", dir.0.join("home"))
                .output()
                .unwrap()
                .stdout;
            seen.push((stderr, code, String::from_utf8_lossy(&status).into_owned()));
        }
        assert_eq!(seen[1], seen[0], "racy={racy} {args:?}");
    }
}
