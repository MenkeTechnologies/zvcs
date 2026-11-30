//! The attributes the checkout after a merge converts with, against stock git.
//!
//! `check_updates()` reads them with `GIT_ATTR_CHECKOUT` from the whole index it checks out,
//! `o->result` (unpack-trees.c:438, :456), so an unchanged `.gitattributes` still applies to the
//! files a merge, a pick or a revert writes. Under `merge.renormalize` the direction merge-ort set
//! is still in force (merge-ort.c:5084-5085), and attr.c keeps the root frame it built during the
//! merge (attr.c:682-691, 950-1006): the checkout writes with the fake index's `.gitattributes`, or
//! the worktree's when that index has none, and `verify_uptodate()` hashes a racily clean file with
//! it, which can refuse the checkout.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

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
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
}

/// CRLF blobs at the base; `edit` changes `f`, `norm` adds `* text=auto` and renormalizes, `crlf`
/// adds `* text eol=crlf`, renormalizes and changes `f`.
fn fixture(stock: &str, root: &Path) -> PathBuf {
    let repo = root.join("template");
    std::fs::create_dir_all(&repo).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, &repo, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(repo.join(rel), body).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    run(&["config", "core.autocrlf", "false"]);
    write("f", "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
    write("d", "gone\r\nline\r\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "base"]);
    for branch in ["edit", "norm", "crlf"] {
        run(&["branch", branch]);
    }
    run(&["checkout", "-q", "edit"]);
    write("f", "ONE\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
    run(&["commit", "-q", "-am", "edit"]);
    for (branch, attrs) in [("norm", "* text=auto\n"), ("crlf", "* text eol=crlf\n")] {
        run(&["checkout", "-q", branch]);
        write(".gitattributes", attrs);
        run(&["add", ".gitattributes"]);
        run(&["add", "--renormalize", "."]);
        if branch == "crlf" {
            write("f", "one\r\ntwo\r\nthree\r\nfour\r\nFIVE\r\n");
            run(&["add", "f"]);
        }
        run(&["commit", "-q", "-m", branch]);
    }
    run(&["checkout", "-q", "main"]);
    repo
}

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root(label: &str) -> Root {
    let root = std::env::temp_dir().join(format!("zvcs-merge-checkout-attrs-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

/// Run `args` with each binary on a copy of `template` with `checkout` checked out and every
/// tracked file's mtime set to `mtime` before the index is refreshed: a past one leaves no entry
/// racily clean, a future one makes every entry racy, so `ie_match_stat()` hashes it.
fn compare(stock: &str, root: &Path, template: &Path, case: usize, checkout: &str, mtime: SystemTime, args: &[&str]) {
    let mut states = Vec::new();
    for (name, bin) in [("stock", stock), ("zvcs", ZVCS)] {
        let repo = root.join(format!("{name}-{case}"));
        let _ = std::fs::remove_dir_all(&repo);
        assert!(Command::new("cp").arg("-R").arg(template).arg(&repo).status().unwrap().success());
        let (code, _, err) = git(stock, &repo, &["checkout", "-q", checkout]);
        assert_eq!(code, 0, "{err}");
        for file in git(stock, &repo, &["ls-files"]).1.lines() {
            std::fs::File::options().write(true).open(repo.join(file)).unwrap().set_modified(mtime).unwrap();
        }
        let (code, _, err) = git(stock, &repo, &["update-index", "-q", "--refresh"]);
        assert_eq!(code, 0, "{err}");
        let run = git(bin, &repo, args);
        let bytes: Vec<Option<Vec<u8>>> =
            ["f", "d", ".gitattributes"].iter().map(|file| std::fs::read(repo.join(file)).ok()).collect();
        let state = ["rev-parse HEAD", "status --porcelain", "ls-files --eol", "ls-files -s"]
            .map(|cmd| git(stock, &repo, &cmd.split(' ').collect::<Vec<_>>()).1);
        states.push((run, bytes, state));
    }
    assert_eq!(states[1], states[0], "{checkout}: {args:?}");
}

#[test]
fn checkout_after_a_merge_converts_with_the_merged_index_or_the_renormalizing_merge_stack() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("cases");
    let template = fixture(stock, &root.0);
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let future = SystemTime::now() + Duration::from_secs(10 * 365 * 24 * 3600);
    let renormalize = ["-c", "merge.renormalize=true"];
    let with = |args: &[&'static str]| renormalize.iter().chain(args).copied().collect::<Vec<_>>();
    let cases: [(&str, SystemTime, Vec<&str>); 7] = [
        // `crlf`'s `.gitattributes` is unchanged by the merge, and the conflicted `f` is still
        // written with its `eol=crlf`.
        ("crlf", past, vec!["merge", "-q", "edit"]),
        ("crlf", past, vec!["cherry-pick", "edit"]),
        ("crlf", past, vec!["revert", "--no-edit", "edit"]),
        // A rebase pick writes with the attributes of the tree it lands on.
        ("edit", past, vec!["rebase", "-q", "crlf"]),
        // An add/add `.gitattributes` leaves the fake index without one, so the root frame is the
        // worktree's `text=auto` and the checkout writes LF where `eol=crlf` would write CRLF.
        ("norm", past, with(&["merge", "-q", "--no-edit", "crlf"])),
        // The fake index holds `crlf`'s `eol=crlf`, which hashes the racily clean CRLF files to
        // other blobs: the checkout refuses.
        ("edit", future, vec!["cherry-pick", "-Xrenormalize", "crlf"]),
        ("edit", future, with(&["revert", "--no-edit", "crlf"])),
    ];
    for (case, (checkout, mtime, args)) in cases.iter().enumerate() {
        compare(stock, &root.0, &template, case, checkout, *mtime, args);
    }
}
