//! `rev-list` and `log` over damaged history in the walks that do not stream.
//!
//! * `limit_list()` parses the parents of an uninteresting commit gently and goes
//!   on (revision.c:1155-1159): `bogus commit object` is still printed, a missing
//!   object is not, and a corrupt loose object still dies in the read
//!   (commit.c:617-618). A parent of an interesting commit it cannot parse makes
//!   it return -1, so the setup fails before anything is listed (`revision walk
//!   setup failed`, or `cannot simplify commit` with a pathspec).
//! * `A...B` whose merge-base paint cannot parse a commit fails the operand:
//!   `could not parse commit` (commit-reach.c:252-266), then `ambiguous argument`.
//! * `try_to_simplify_commit()` cuts a merge TREESAME to its first parent down to
//!   that parent before the walk reads the others (revision.c:1014-1054), so a
//!   damaged side branch is never read; `--first-parent` paints only the first
//!   parent of an interesting commit (revision.c:1215-1216).
//! * `sort_in_topological_order()` drops what a replacement made cyclic
//!   (commit.c:1011-1038).
//!
//! zvcs died or printed gix's own errors in each. Skipped when no stock git is
//! available.

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn run(bin: &str, dir: &Path, args: &[&str], date: Option<&str>) -> Output {
    let mut c = Command::new(bin);
    for (k, _) in std::env::vars() {
        if k.starts_with("GIT_") {
            c.env_remove(k);
        }
    }
    if let Some(date) = date {
        c.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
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
    let out = run(bin, dir, args, None);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn init(git: &str, tag: &str) -> Repo {
    let dir = std::env::temp_dir().join(format!("zvcs-rl-limited-damage-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    ok(git, &dir, &["init", "-q", "-b", "main"]);
    Repo(dir)
}

fn commit(git: &str, dir: &Path, file: &str, body: &str, msg: &str, minute: u32) {
    std::fs::write(dir.join(file), body).unwrap();
    ok(git, dir, &["add", file]);
    let date = format!("{} +0000", 1_700_000_000 + 60 * minute);
    let out = run(git, dir, &["-c", "maintenance.auto=false", "commit", "-q", "-m", msg], Some(&date));
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// The damage done to c3 of the history c1 .. c6.
#[derive(Clone, Copy)]
enum Damage {
    /// c3's loose file holds a commit whose `tree` line is not one.
    Bogus,
    /// c3's loose file does not inflate.
    Corrupt,
    /// c3's loose file is gone.
    Missing,
    /// c3 is replaced by c4, whose parent is c3: a cycle no read dies on.
    ReplacedByChild,
}

/// c1 .. c6, one commit a minute, and the id c1 had before the damage.
fn linear(git: &str, damage: Damage, tag: &str) -> (Repo, String) {
    let repo = init(git, tag);
    let dir = repo.0.clone();
    for i in 1..=6u32 {
        commit(git, &dir, "f", &format!("{i}\n"), &format!("c{i}"), i);
    }
    let c1 = ok(git, &dir, &["rev-parse", "HEAD~5"]);
    let loose = || {
        let hex = ok(git, &dir, &["rev-parse", "HEAD~3"]);
        dir.join(".git/objects").join(&hex[..2]).join(&hex[2..])
    };
    match damage {
        Damage::Bogus => {
            let bogus = dir.join("bogus");
            std::fs::write(&bogus, "tree 1234\nparent zz\n\nbad\n").unwrap();
            let id = ok(git, &dir, &["hash-object", "-t", "commit", "--literally", "-w", bogus.to_str().unwrap()]);
            let to = loose();
            std::fs::remove_file(&to).unwrap();
            std::fs::copy(dir.join(".git/objects").join(&id[..2]).join(&id[2..]), to).unwrap();
        }
        Damage::Corrupt => {
            let to = loose();
            std::fs::remove_file(&to).unwrap();
            std::fs::write(to, "garbage").unwrap();
        }
        Damage::Missing => std::fs::remove_file(loose()).unwrap(),
        Damage::ReplacedByChild => {
            ok(git, &dir, &["replace", "-f", "HEAD~3", "HEAD~2"]);
        }
    }
    (repo, c1)
}

/// m1, then m2 on main and s3, s4 on side, merged: f changes on main only, so the
/// merge is TREESAME to m2 over `f`. s3 replaces itself, so reading it dies.
fn side_merge(git: &str, tag: &str) -> Repo {
    let repo = init(git, tag);
    let dir = repo.0.clone();
    commit(git, &dir, "f", "1\n", "m1", 1);
    ok(git, &dir, &["branch", "side"]);
    commit(git, &dir, "f", "2\n", "m2", 2);
    ok(git, &dir, &["checkout", "-q", "side"]);
    commit(git, &dir, "g", "3\n", "s3", 3);
    let s3 = ok(git, &dir, &["rev-parse", "HEAD"]);
    commit(git, &dir, "g", "4\n", "s4", 4);
    ok(git, &dir, &["checkout", "-q", "main"]);
    let date = format!("{} +0000", 1_700_000_000 + 60 * 5);
    let out = run(git, &dir, &["-c", "maintenance.auto=false", "merge", "-q", "--no-ff", "-m", "merge", "side"], Some(&date));
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    ok(git, &dir, &["update-ref", &format!("refs/replace/{s3}"), &s3]);
    repo
}

fn check(repo: &Repo, stock: &str, tag: &str, cases: &[&[&str]]) {
    for args in cases {
        let want = run(stock, &repo.0, args, None);
        let got = run(BIN, &repo.0, args, None);
        assert_eq!(
            (String::from_utf8_lossy(&got.stdout), String::from_utf8_lossy(&got.stderr), got.status.code()),
            (String::from_utf8_lossy(&want.stdout), String::from_utf8_lossy(&want.stderr), want.status.code()),
            "{tag}: {args:?}"
        );
    }
}

#[test]
fn bogus_commit_is_parsed_gently_on_the_uninteresting_side() {
    let Some(stock) = stock_git::stock_git() else {
        eprintln!("skipping: no stock git");
        return;
    };
    let (repo, c1) = linear(stock, Damage::Bogus, "bogus");
    let not_c1 = format!("^{c1}");
    check(
        &repo,
        stock,
        "bogus",
        &[
            &["rev-list", "HEAD~2..HEAD"],
            &["rev-list", "--boundary", "--first-parent", "HEAD~2..HEAD"],
            &["log", "--oneline", "--ancestry-path", "HEAD~2..HEAD"],
            &["rev-list", "HEAD", &not_c1],
            &["log", "--oneline", "HEAD", &not_c1, "--", "f"],
            &["rev-list", "--left-right", "HEAD...HEAD~2"],
            &["log", "--oneline", "HEAD...HEAD~2"],
        ],
    );
}

#[test]
fn corrupt_and_missing_commits_on_the_uninteresting_side() {
    let Some(stock) = stock_git::stock_git() else {
        eprintln!("skipping: no stock git");
        return;
    };
    let (corrupt, _) = linear(stock, Damage::Corrupt, "corrupt");
    check(
        &corrupt,
        stock,
        "corrupt",
        &[&["rev-list", "HEAD~2..HEAD"], &["log", "--oneline", "HEAD~2..HEAD"], &["rev-list", "HEAD...HEAD~2"]],
    );
    let (missing, c1) = linear(stock, Damage::Missing, "missing");
    let not_c1 = format!("^{c1}");
    check(
        &missing,
        stock,
        "missing",
        &[
            &["log", "--oneline", "HEAD", &not_c1],
            &["rev-list", "--topo-order", "HEAD", "--", "f"],
            &["log", "--oneline", "--cherry-pick", "HEAD...HEAD~2"],
        ],
    );
}

#[test]
fn treesame_merge_never_reads_its_side_branch() {
    let Some(stock) = stock_git::stock_git() else {
        eprintln!("skipping: no stock git");
        return;
    };
    let repo = side_merge(stock, "side");
    check(
        &repo,
        stock,
        "side",
        &[
            &["rev-list", "HEAD", "--", "f"],
            &["rev-list", "--topo-order", "HEAD", "--", "f"],
            &["rev-list", "HEAD~2..HEAD", "--", "f"],
            &["rev-list", "--first-parent", "HEAD~2..HEAD"],
            &["log", "--oneline", "--", "f"],
            &["log", "--oneline", "HEAD~2..HEAD", "--", "f"],
        ],
    );
}

#[test]
fn topological_sort_drops_a_replacement_cycle() {
    let Some(stock) = stock_git::stock_git() else {
        eprintln!("skipping: no stock git");
        return;
    };
    let (repo, _) = linear(stock, Damage::ReplacedByChild, "cycle");
    check(
        &repo,
        stock,
        "cycle",
        &[&["log", "--oneline", "--topo-order"], &["log", "--oneline", "--graph"], &["log", "--oneline", "--date-order"]],
    );
}
