//! merge-ort's rename limit, against stock git.
//!
//! `detect_regular_renames()` runs `diffcore_rename_extended()` with `merge.renameLimit`,
//! else `diff.renameLimit`, a value `<= 0` meaning 7000 (merge-ort.c:3451-3453, 5458-5459).
//! Exact renames and same-basename renames are always found; only the sources left after
//! them, culled to the ones the merge needs (`relevant_sources`), count against the limit
//! (diffcore-rename.c:1463-1580). When `sources * destinations` exceeds its square the
//! inexact pass is skipped, the merge sees deletions and additions instead, and the display
//! ends in `diff_warn_rename_limit("merge.renamelimit", ...)` (merge-ort.c:4890-4891).
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

fn git(bin: &str, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        // Outside the repository: zvcs keeps state under $HOME.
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

fn body(tag: &str) -> String {
    (1..=10).map(|l| format!("{tag} line {l} unique content {tag}{l}\n")).collect()
}

/// `main` renames `src/f1..f4.txt` into `dst/g1..g4.txt` with an edit each, renames
/// `src/exact.txt` unchanged and moves `src/same.c` to `other/same.c` with an edit;
/// `side` changes the first line of every one of them at its old path. After the exact
/// and basename passes, four sources and four destinations are left for the inexact one.
fn fixture(stock: &str, root: &Path) -> PathBuf {
    let repo = root.join("template");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, &repo, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(repo.join(rel), body).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    for i in 1..=4 {
        write(&format!("src/f{i}.txt"), &body(&format!("file{i}")));
    }
    write("src/exact.txt", &body("exact"));
    write("src/same.c", &body("same"));
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "base"]);
    run(&["branch", "side"]);

    std::fs::create_dir_all(repo.join("dst")).unwrap();
    std::fs::create_dir_all(repo.join("other")).unwrap();
    for i in 1..=4 {
        run(&["mv", &format!("src/f{i}.txt"), &format!("dst/g{i}.txt")]);
        write(&format!("dst/g{i}.txt"), &format!("{}renamed edit {i}\n", body(&format!("file{i}"))));
    }
    run(&["mv", "src/exact.txt", "dst/exact2.txt"]);
    run(&["mv", "src/same.c", "other/same.c"]);
    write("other/same.c", &format!("{}same edit\n", body("same")));
    run(&["commit", "-q", "-am", "renames"]);

    run(&["checkout", "-q", "side"]);
    for path in ["src/f1.txt", "src/f2.txt", "src/f3.txt", "src/f4.txt", "src/exact.txt", "src/same.c"] {
        let old = std::fs::read_to_string(repo.join(path)).unwrap();
        write(path, &format!("S {old}"));
    }
    run(&["commit", "-q", "-am", "modify"]);
    run(&["checkout", "-q", "main"]);
    repo
}

fn copy(from: &Path, to: &Path) {
    let ok = Command::new("cp").arg("-R").arg(from).arg(to).status().unwrap();
    assert!(ok.success());
}

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root(label: &str) -> Root {
    let root = std::env::temp_dir().join(format!("zvcs-merge-rename-limit-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

#[test]
fn merge_tree_skips_inexact_renames_past_the_limit_and_warns() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("merge-tree");
    let repo = fixture(stock, &root.0);
    for args in [
        // 4 sources x 4 destinations: a limit of 3 is too small, 4 is enough.
        &["-c", "merge.renameLimit=3", "merge-tree", "main", "side"][..],
        &["-c", "merge.renameLimit=4", "merge-tree", "main", "side"],
        &["-c", "merge.renameLimit=1", "merge-tree", "side", "main"],
        &["-c", "merge.renameLimit=1", "merge-tree", "-z", "main", "side"],
        // `diff.renameLimit` applies when `merge.renameLimit` is unset, which overrides it,
        // and `<= 0` is 7000.
        &["-c", "diff.renameLimit=2", "merge-tree", "main", "side"],
        &["-c", "diff.renameLimit=2", "-c", "merge.renameLimit=0", "merge-tree", "main", "side"],
        &["-c", "merge.renameLimit=-1", "merge-tree", "main", "side"],
        // The warning closes the messages, so it follows them, and not their absence.
        &["-c", "merge.renameLimit=1", "merge-tree", "--no-messages", "main", "side"],
        &["-c", "merge.renameLimit=1", "merge-tree", "--name-only", "main", "side"],
        // A higher threshold leaves the basename pair to the inexact pass.
        &["-c", "merge.renameLimit=1", "merge-tree", "-Xfind-renames=96", "main", "side"],
    ] {
        assert_eq!(git(ZVCS, &repo, args), git(stock, &repo, args), "{args:?}");
    }
}

#[test]
fn merge_cherry_pick_and_rebase_warn_after_the_messages() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("verbs");
    let template = fixture(stock, &root.0);
    let state = |dir: &Path| {
        let mut out = String::new();
        for args in [&["rev-parse", "HEAD^{tree}"][..], &["status", "--porcelain"], &["ls-files", "-s"]] {
            out.push_str(&git(stock, dir, args).1);
        }
        out
    };
    for (n, (checkout, args)) in [
        ("main", &["-c", "merge.renameLimit=1", "merge", "side"][..]),
        ("main", &["-c", "merge.renameLimit=1", "cherry-pick", "side"]),
        ("side", &["-c", "merge.renameLimit=1", "rebase", "main"]),
        ("main", &["-c", "merge.renameLimit=4", "cherry-pick", "side"]),
    ]
    .into_iter()
    .enumerate()
    {
        let [ours, theirs] = ["zvcs", "stock"].map(|who| root.0.join(format!("{n}-{who}")));
        copy(&template, &ours);
        copy(&template, &theirs);
        for dir in [&ours, &theirs] {
            assert_eq!(git(stock, dir, &["checkout", "-q", checkout]).0, 0);
        }
        assert_eq!(git(ZVCS, &ours, args), git(stock, &theirs, args), "{args:?}");
        assert_eq!(state(&ours), state(&theirs), "{args:?}");
    }
}
