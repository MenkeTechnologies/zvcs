//! How often, and where, a pick or a revert that leaves a broken `.gitattributes` behind reports
//! it, against stock git.
//!
//! attr.c prints `<name> is not a valid attribute name: <file>:<line>` from `parse_attr_line()`
//! each time it parses the file into a fresh stack frame, and every `static struct attr_check`
//! keeps its stack until the attribute direction changes (attr.c:682-691, 910-913). A conflicted
//! `.gitattributes`, whose marker line `>>>>>>> <id> (<subject>)` carries an invalid name, is
//! parsed by the checkout `merge_switch_to_result()` runs before it displays a message
//! (merge-ort.c:4934-4974), by the racy-entry check of the one index write `do_recursive_merge()`
//! makes after it (sequencer.c:800-801), and by rerere's `ll_merge_marker_size()` once for every
//! path (merge-ll.c:455-459). `revert -Xrenormalize` renormalizes the merge as `cherry-pick
//! -Xrenormalize` does (sequencer.c:779-780, merge-ort.c:5585-5588).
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

/// CRLF blobs at the base. `norm` adds `* text=auto` and `crlf` adds `* text eol=crlf`, each
/// renormalizing, `crlf` also changing `f`: picking one onto the other is an add/add conflict in
/// `.gitattributes` and a content conflict in `f`. `attrs` adds `* text=auto`, `attrs2` changes it
/// to `* -text` and `other`, from `attrs`, to `* text eol=crlf`: reverting `attrs2` on `other`
/// is a content conflict in `.gitattributes`.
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
    for branch in ["norm", "crlf", "attrs"] {
        run(&["branch", branch]);
    }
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
    run(&["checkout", "-q", "attrs"]);
    write(".gitattributes", "* text=auto\n");
    run(&["add", ".gitattributes"]);
    run(&["commit", "-q", "-m", "attrs"]);
    run(&["branch", "other"]);
    write(".gitattributes", "* -text\n");
    run(&["commit", "-q", "-am", "attrs2"]);
    run(&["checkout", "-q", "other"]);
    write(".gitattributes", "* text eol=crlf\n");
    run(&["commit", "-q", "-am", "other"]);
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
    let root = std::env::temp_dir().join(format!("zvcs-pick-attr-warnings-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

/// Run `args` with each binary on a copy of `template` with `checkout` checked out and every
/// tracked file's mtime set to `mtime` before the index is refreshed: a past one leaves no entry
/// racily clean, a future one makes every entry racy, so the index write hashes it.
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
        let state = ["rev-parse HEAD", "status --porcelain", "ls-files -s"]
            .map(|cmd| git(stock, &repo, &cmd.split(' ').collect::<Vec<_>>()).1);
        states.push((run, bytes, state));
    }
    assert_eq!(states[1], states[0], "{checkout}: {args:?}");
}

#[test]
fn a_conflicted_gitattributes_is_reported_by_the_checkout_the_index_write_and_rerere_once_each() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("cases");
    let template = fixture(stock, &root.0);
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let future = SystemTime::now() + Duration::from_secs(10 * 365 * 24 * 3600);
    let cases: [(&str, SystemTime, &[&str]); 5] = [
        // The checkout's line comes ahead of `Auto-merging`, and rerere's one ahead of both
        // `Recorded preimage` lines.
        ("norm", past, &["-c", "rerere.enabled=true", "cherry-pick", "crlf"]),
        // Every entry racy: the single index write reports it once more.
        ("norm", future, &["cherry-pick", "crlf"]),
        ("other", past, &["-c", "rerere.enabled=true", "revert", "--no-edit", "attrs2"]),
        ("other", future, &["revert", "--no-edit", "attrs2"]),
        // `-Xrenormalize` resolves `f` where a plain revert conflicts.
        ("norm", past, &["revert", "--no-edit", "-Xrenormalize", "crlf"]),
    ];
    for (case, (checkout, mtime, args)) in cases.iter().enumerate() {
        compare(stock, &root.0, &template, case, checkout, *mtime, args);
    }
}
