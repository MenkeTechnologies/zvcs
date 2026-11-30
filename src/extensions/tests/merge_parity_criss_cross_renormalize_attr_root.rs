//! The attributes a renormalizing criss-cross merge converts with, against stock git.
//!
//! attr.c builds a check's stack once and never rebuilds its root frame while the direction
//! merge-ort set stays `GIT_ATTR_CHECKOUT` (attr.c:682-691, 910-913, 982-1006,
//! merge-ort.c:5084-5085). With two merge bases, the merge of the bases runs first
//! (merge-ort.c:5373), so its fake attribute index (merge-ort.c:2049-2108) decides the root
//! `.gitattributes` the outer merge renormalizes with, not the outer merge's own. `-Xrenormalize`
//! is `opt->renormalize`, shared by both levels (merge-ort.c:5585-5588).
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

/// A criss-cross history over a CRLF `f`: `A1` adds `.gitattributes` as `inner`, `B1` edits `f`,
/// `main` and `B` merge each other's, then `main` sets `.gitattributes` to `outer` and edits `f`
/// while `B` rewrites `f` with LF endings. The merge of `A1` and `B1` merges `f`, which asks for
/// attributes with the virtual base's `inner` in the fake index; the outer merge would read
/// `outer`.
fn fixture(stock: &str, root: &Path, label: &str, inner: &str, outer: &str) -> PathBuf {
    let repo = root.join(format!("template-{label}"));
    std::fs::create_dir_all(&repo).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, &repo, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(repo.join(rel), body).unwrap();
    let lines = |edits: &[(usize, &str)], eol: &str| {
        (1..=9)
            .map(|n| edits.iter().find(|(at, _)| *at == n).map_or(n.to_string(), |(_, s)| s.to_string()) + eol)
            .collect::<String>()
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    run(&["config", "core.autocrlf", "false"]);
    write("f", &lines(&[], "\r\n"));
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "O"]);
    run(&["branch", "B"]);
    write(".gitattributes", inner);
    write("f", &lines(&[(1, "1a")], "\r\n"));
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "A1"]);
    run(&["tag", "A1"]);
    run(&["checkout", "-q", "B"]);
    write("f", &lines(&[(9, "9b")], "\r\n"));
    run(&["commit", "-q", "-am", "B1"]);
    run(&["tag", "B1"]);
    run(&["checkout", "-q", "main"]);
    run(&["merge", "-q", "--no-edit", "B1"]);
    run(&["checkout", "-q", "B"]);
    run(&["merge", "-q", "--no-edit", "A1"]);
    run(&["checkout", "-q", "main"]);
    write(".gitattributes", outer);
    write("f", &lines(&[(1, "1a"), (3, "3c"), (9, "9b")], "\r\n"));
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "A3"]);
    run(&["checkout", "-q", "B"]);
    write("f", &lines(&[(1, "1a"), (6, "6e"), (9, "9b")], "\n"));
    run(&["commit", "-q", "-am", "B3"]);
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
    let root = std::env::temp_dir().join(format!("zvcs-criss-cross-attr-root-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

fn compare(stock: &str, root: &Path, template: &Path, case: &str, args: &[&str]) {
    let mut states = Vec::new();
    for (name, bin) in [("stock", stock), ("zvcs", ZVCS)] {
        let repo = root.join(format!("{name}-{case}"));
        let _ = std::fs::remove_dir_all(&repo);
        assert!(Command::new("cp").arg("-R").arg(template).arg(&repo).status().unwrap().success());
        let run = git(bin, &repo, args);
        let bytes = std::fs::read(repo.join("f")).ok();
        let state = ["rev-parse HEAD^{tree}", "status --porcelain", "ls-files -s"]
            .map(|cmd| git(stock, &repo, &cmd.split(' ').collect::<Vec<_>>()).1);
        states.push((run, bytes, state));
    }
    assert_eq!(states[1], states[0], "{case}: {args:?}");
}

#[test]
fn the_merge_of_the_merge_bases_fixes_the_attributes_the_outer_merge_renormalizes_with() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("cases");
    // `text=auto` from the bases' merge makes B3's LF rewrite no change at all, so the outer merge
    // is clean though `-text` is what it would read itself; the other way round it conflicts.
    let auto = fixture(stock, &root.0, "auto", "* text=auto\n", "* -text\n");
    compare(stock, &root.0, &auto, "auto-config", &["-c", "merge.renormalize=true", "merge", "--no-edit", "B"]);
    compare(stock, &root.0, &auto, "auto-tree", &["merge-tree", "--write-tree", "-Xrenormalize", "main", "B"]);
    let binary = fixture(stock, &root.0, "binary", "* -text\n", "* text=auto\n");
    compare(stock, &root.0, &binary, "binary-x", &["merge", "--no-edit", "-Xrenormalize", "B"]);
}
