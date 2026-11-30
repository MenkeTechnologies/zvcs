//! `ref_remove_duplicates()` over the ref map `get_ref_map()` builds, against
//! stock git.
//!
//! The list git folds by destination is the refspec matches, then the tags,
//! then the opportunistic `FETCH_HEAD_IGNORE` entries (builtin/fetch.c:523-629),
//! and automatic tag following contributes only the tags the first
//! `find_non_local_tags()` call yields: never one the repository already has
//! (:407-410). So `git fetch origin main:refs/tags/t1` over a local `t1` fetches
//! into the tag and is refused as clobbering it, and under `--prune` deletes it
//! first; only without a local `t1` is it `Cannot fetch both`. Two
//! opportunistic entries from different refs onto one tracking ref are
//! `tracks both`, and one a refspec match displaced is dropped with
//! `usually tracks` (remote.c:887-913).
//!
//! zvcs checked the whole map, the tags the repository has included, and died
//! `Cannot fetch both` for every one of these.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn run(bin: &str, dir: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(bin)
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (text(&out.stdout), text(&out.stderr), out.status.code())
}

/// `up` has `one` (tagged `t1`) and `two` on `main`, with `other` at `one`;
/// `work` clones it, and `bare` is `work` without its tags.
fn fixture(stock: &str, root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    let up = root.join("up");
    let git = |dir: &Path, args: &[&str]| assert_eq!(run(stock, dir, args).2, Some(0), "{args:?}");
    git(root, &["init", "-q", "-b", "main", "up"]);
    git(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&up, &["tag", "t1"]);
    git(&up, &["commit", "-q", "--allow-empty", "-m", "two"]);
    git(&up, &["branch", "other", "HEAD~1"]);
    git(root, &["clone", "-q", "up", "work"]);
    git(root, &["clone", "-q", "up", "bare"]);
    git(&root.join("bare"), &["tag", "-d", "t1"]);
}

/// Copy the pristine fixture to `run_dir`, the same path for both sides, run
/// `args` in `repo` there with `bin`, and return the output with the refs and
/// `FETCH_HEAD` it left.
fn outcome(bin: &str, stock: &str, pristine: &Path, run_dir: &Path, repo: &str, args: &[&str]) -> String {
    let _ = std::fs::remove_dir_all(run_dir);
    let ok = Command::new("cp").arg("-Rp").arg(pristine).arg(run_dir).status().unwrap();
    assert!(ok.success());
    let repo = run_dir.join(repo);
    let got = run(bin, &repo, args);
    let refs = run(stock, &repo, &["for-each-ref"]).0;
    let fetch_head = std::fs::read_to_string(repo.join(".git/FETCH_HEAD")).unwrap_or_default();
    format!("{got:?}\n{refs}{fetch_head}")
}

#[test]
fn followed_tags_the_repository_has_claim_no_destination() {
    let Some(stock) = stock_git::stock_git() else { return };
    let base = std::env::temp_dir().join(format!("zvcs-fetch-followed-tag-dst-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let pristine = base.join("pristine");
    fixture(stock, &pristine);
    let run_dir = base.join("run");

    let cases: &[(&str, &[&str])] = &[
        // A local `t1`: deleted first under `--prune`, then refused as clobbering it.
        ("work", &["fetch", "--prune", "origin", "main:refs/tags/t1"]),
        ("work", &["fetch", "--prune", "--porcelain", "origin", "main:refs/tags/t1"]),
        // No local `t1`: the followed tag collides.
        ("bare", &["fetch", "origin", "main:refs/tags/t1"]),
        // Opportunistic entries: a displaced one warns, two that differ die.
        ("work", &["fetch", "origin", "other:refs/remotes/origin/main", "main"]),
        (
            "work",
            &[
                "fetch",
                "--refmap=refs/heads/main:refs/remotes/origin/x",
                "--refmap=refs/heads/other:refs/remotes/origin/x",
                "origin",
                "main",
                "other",
            ],
        ),
    ];
    for (repo, args) in cases {
        assert_eq!(
            outcome(BIN, stock, &pristine, &run_dir, repo, args),
            outcome(stock, stock, &pristine, &run_dir, repo, args),
            "{repo}: {args:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}
