//! A racily clean file read under the `.gitattributes` a rebase checks out, against stock git.
//!
//! `complete_action()` runs `require_clean_work_tree(r, "rebase", NULL, 1, 1)` after
//! `checkout_onto()` and gives up before `pick_commits()` when it is dirty (sequencer.c:6774-6781).
//! A file both branches record as the same CRLF blob is not rewritten by the checkout, so it stays
//! racily clean, and `ce_compare_data()` hashes it through `convert_to_git()` under the new
//! `text eol=crlf`: the LF it normalises to is not the CRLF blob, and the refusal follows.
//!
//! `do_pick_commit()` discards the index and `do_recursive_merge()` reads it again
//! (sequencer.c:2331, :763), so the `CE_UPTODATE` marks of `read_and_refresh_cache()` are gone and
//! the write after a conflicted merge compares a racily clean LF file once more, reading the
//! conflicted `.gitattributes`: its broken line is reported there, before `could not apply`.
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
        .env("GIT_PAGER", "cat")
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

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `f` holds `body` on both branches, committed without conversion; `main` adds `* text=auto` and
/// `crlf` adds `* text eol=crlf`. Each binary rebases `main` onto `crlf` from its own copy, with
/// `f` racily clean (its mtime ten years ahead) after a stock refresh; the run and the state it
/// leaves are compared.
fn rebase_over_racy(label: &str, body: &str) -> Vec<((i32, String, String), [String; 3])> {
    let stock = stock_git::stock_git().unwrap();
    let root = Root(std::env::temp_dir().join(format!("zvcs-rebase-racy-convert-{label}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&root.0);
    let template = root.0.join("template");
    std::fs::create_dir_all(&template).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, &template, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(template.join(rel), body).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    run(&["config", "core.autocrlf", "false"]);
    write("f", body);
    run(&["add", "f"]);
    run(&["commit", "-q", "-m", "base"]);
    run(&["branch", "crlf"]);
    write(".gitattributes", "* text=auto\n");
    run(&["add", ".gitattributes"]);
    run(&["commit", "-q", "-m", "norm"]);
    run(&["checkout", "-q", "crlf"]);
    write(".gitattributes", "* text eol=crlf\n");
    run(&["add", ".gitattributes"]);
    run(&["commit", "-q", "-m", "crlf"]);
    run(&["checkout", "-q", "main"]);
    let future = SystemTime::now() + Duration::from_secs(10 * 365 * 24 * 3600);
    let mut states = Vec::new();
    for (name, bin) in [("stock", stock), ("zvcs", ZVCS)] {
        let repo = root.0.join(name);
        assert!(Command::new("cp").arg("-R").arg(&template).arg(&repo).status().unwrap().success());
        std::fs::File::options().write(true).open(repo.join("f")).unwrap().set_modified(future).unwrap();
        assert_eq!(git(stock, &repo, &["update-index", "-q", "--refresh"]).0, 0);
        let run = git(bin, &repo, &["rebase", "crlf"]);
        let mut todo: Vec<String> = std::fs::read_dir(repo.join(".git/rebase-merge"))
            .map(|dir| dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        todo.sort();
        let state = [
            git(stock, &repo, &["status", "--porcelain"]).1,
            git(stock, &repo, &["ls-files", "-s"]).1,
            todo.join(" "),
        ];
        states.push((run, state));
    }
    states
}

#[test]
fn a_crlf_blob_dirtied_by_the_checked_out_attributes_stops_the_rebase_before_its_picks() {
    if stock_git::stock_git().is_none() {
        return;
    }
    let states = rebase_over_racy("crlf", "one\r\ntwo\r\n");
    assert_eq!(states[0].0 .2, "error: cannot rebase: You have unstaged changes.\n");
    assert_eq!(states[1], states[0]);
}

#[test]
fn the_write_after_a_conflicted_pick_compares_a_racily_clean_file_again() {
    if stock_git::stock_git().is_none() {
        return;
    }
    let states = rebase_over_racy("lf", "one\ntwo\n");
    assert_eq!(states[0].0 .0, 1);
    assert_eq!(states[1], states[0]);
}
