//! `rev-list` and `log` over a history whose walk dies partway.
//!
//! The streaming walk is lazy: `get_revision_1()` pops a commit, has
//! `process_parents()` parse its parents, and only then hands it out
//! (revision.c:4466-4471, :1189-1194). So a parent whose read dies - a
//! replacement cycle's `replace depth too high` (replace-object.c:82), a loose
//! object that will not inflate - or whose parse fails (`bogus commit object`,
//! commit.c:539-541) stops the walk after the commits ahead of it were shown.
//! `--topo-order` and `--children` make `prepare_revision_walk()` run
//! `limit_list()` first, so they die before showing anything, and `--boundary`
//! never gets its boundary list. A commit-graph is not used while replace refs
//! exist (commit-graph.c:228-232), so the cycle is met with one present too.
//! zvcs collected the whole walk first and printed only the `fatal:` line, or
//! parsed the bogus commit leniently and went on.
//!
//! History: c1 .. c6, one commit a minute; the damage is at c1/c2 or c3.
//! Skipped when no stock git is available.

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn run(bin: &str, dir: &Path, args: &[&str]) -> Output {
    let mut c = Command::new(bin);
    for (k, _) in std::env::vars() {
        if k.starts_with("GIT_") {
            c.env_remove(k);
        }
    }
    c.args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("XDG_CONFIG_HOME")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("spawn git")
}

fn ok(bin: &str, dir: &Path, args: &[&str]) -> String {
    let out = run(bin, dir, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The damage done to the six-commit history.
#[derive(Clone, Copy)]
enum Damage {
    /// c1 and c2 replace each other.
    Cycle,
    /// The same, over a commit-graph written before the replace refs.
    CycleOverGraph,
    /// c3's loose file holds a commit whose `tree` line is not one.
    Bogus,
    /// c3's loose file does not inflate.
    Corrupt,
}

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(git: &str, damage: Damage, tag: &str) -> Repo {
    let dir = std::env::temp_dir().join(format!("zvcs-rl-lazy-death-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let repo = Repo(dir.clone());
    ok(git, &dir, &["init", "-q", "-b", "main"]);
    for i in 1..=6u32 {
        std::fs::write(dir.join("f"), format!("{i}\n")).unwrap();
        ok(git, &dir, &["add", "f"]);
        let date = format!("{} +0000", 1_700_000_000 + 60 * i);
        let mut c = Command::new(git);
        let out = c
            .args(["-c", "maintenance.auto=false", "commit", "-q", "-m"])
            .arg(format!("c{i}"))
            .current_dir(&dir)
            .env("HOME", &dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let loose = |rev: &str| {
        let hex = ok(git, &dir, &["rev-parse", rev]);
        dir.join(".git/objects").join(&hex[..2]).join(&hex[2..])
    };
    match damage {
        Damage::Cycle | Damage::CycleOverGraph => {
            if matches!(damage, Damage::CycleOverGraph) {
                ok(git, &dir, &["commit-graph", "write", "--reachable"]);
            }
            ok(git, &dir, &["replace", "-f", "HEAD~5", "HEAD~4"]);
            ok(git, &dir, &["replace", "-f", "HEAD~4", "HEAD~5"]);
        }
        Damage::Bogus => {
            let bogus = dir.join("bogus");
            std::fs::write(&bogus, "tree 1234\nparent zz\n\nbad\n").unwrap();
            let bogus = bogus.to_str().unwrap().to_owned();
            let id = ok(git, &dir, &["hash-object", "-t", "commit", "--literally", "-w", &bogus]);
            let from = dir.join(".git/objects").join(&id[..2]).join(&id[2..]);
            let to = loose("HEAD~3");
            std::fs::remove_file(&to).unwrap();
            std::fs::copy(from, to).unwrap();
        }
        Damage::Corrupt => {
            let to = loose("HEAD~3");
            std::fs::remove_file(&to).unwrap();
            std::fs::write(to, "garbage").unwrap();
        }
    }
    repo
}

fn check(damage: Damage, tag: &str, cases: &[&[&str]]) {
    let Some(stock) = stock_git::stock_git() else {
        eprintln!("skipping: no stock git");
        return;
    };
    let repo = fixture(stock, damage, tag);
    for args in cases {
        let want = run(stock, &repo.0, args);
        let got = run(BIN, &repo.0, args);
        assert_eq!(
            (String::from_utf8_lossy(&got.stdout), String::from_utf8_lossy(&got.stderr), got.status.code()),
            (String::from_utf8_lossy(&want.stdout), String::from_utf8_lossy(&want.stderr), want.status.code()),
            "{tag}: {args:?}"
        );
    }
}

#[test]
fn replacement_cycle_dies_after_the_streamed_prefix() {
    check(
        Damage::Cycle,
        "cycle",
        &[
            &["rev-list", "HEAD"],
            &["rev-list", "--max-count=1", "HEAD"],
            &["rev-list", "--topo-order", "HEAD"],
            &["rev-list", "--boundary", "HEAD"],
            &["log", "--oneline"],
            &["log", "--oneline", "--children"],
        ],
    );
}

#[test]
fn replacement_cycle_is_met_with_a_commit_graph_present() {
    check(Damage::CycleOverGraph, "graph", &[&["rev-list", "HEAD"], &["log", "--oneline"]]);
}

#[test]
fn bogus_commit_parent_is_reported_by_parse_commit_buffer() {
    check(
        Damage::Bogus,
        "bogus",
        &[
            &["rev-list", "HEAD"],
            &["rev-list", "--date-order", "HEAD"],
            &["log", "--oneline"],
            &["log", "--oneline", "--graph"],
        ],
    );
}

#[test]
fn corrupt_loose_parent_dies_after_the_streamed_prefix() {
    check(
        Damage::Corrupt,
        "corrupt",
        &[&["rev-list", "HEAD"], &["rev-list", "--topo-order", "HEAD"], &["log", "--oneline"]],
    );
}
