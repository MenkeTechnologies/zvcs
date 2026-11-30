//! A forced tag update is queued without an old value, against stock git.
//!
//! `update_local_ref()` updates a tag that exists locally with
//! `s_update_ref("updating tag", ref, transaction, 0)` (builtin/fetch.c:1002-1006),
//! and a `check_old` of 0 hands `ref_transaction_update()` no old value
//! (:676-678). So a tag `--prune` deleted in the same fetch is written afresh,
//! `t [tag update]`, where a branch, whose updates pass `check_old`, fails with
//! `cannot lock ref`; and the reference-transaction hook sees the null id on the
//! left of every tag update. The `--porcelain` and summary rows still carry the
//! value `get_ref_map()` read before the prune (:630-652).
//!
//! zvcs expected the tag to hold its old value, so a pruned tag failed to lock
//! and exited 1, and the hook was shown the old value.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn run(bin: &str, dir: &Path, hooks: Option<&Path>, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(bin)
        .args(["-c", "maintenance.auto=false", "-c", "core.logAllRefUpdates=always"])
        .args(hooks.into_iter().flat_map(|h| ["-c".to_string(), format!("core.hooksPath={}", h.display())]))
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

/// `up` has `one` (tagged `t1`) and `two` on `main`, with `side` at `two`;
/// `work` clones it and adds the tags `t2` and annotated `lt` and the branch
/// `lb`, all at `one`.
fn fixture(stock: &str, root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    let up = root.join("up");
    let work = root.join("work");
    let git = |dir: &Path, args: &[&str]| assert_eq!(run(stock, dir, None, args).2, Some(0), "{args:?}");
    git(root, &["init", "-q", "-b", "main", "up"]);
    git(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&up, &["tag", "t1"]);
    git(&up, &["commit", "-q", "--allow-empty", "-m", "two"]);
    git(&up, &["branch", "side"]);
    git(root, &["clone", "-q", "up", "work"]);
    git(&work, &["tag", "t2", "HEAD~1"]);
    git(&work, &["tag", "-a", "-m", "lt", "lt", "HEAD~1"]);
    git(&work, &["branch", "lb", "HEAD~1"]);
}

/// Copy the pristine fixture to `run_dir`, the same path for both sides, run
/// `args` in `work` there with `bin`, and return the output with the refs,
/// `FETCH_HEAD`, the reflogs and the reference-transaction hook's log it left.
fn outcome(bin: &str, stock: &str, pristine: &Path, run_dir: &Path, hooks: &Path, args: &[&str]) -> String {
    let _ = std::fs::remove_dir_all(run_dir);
    let ok = Command::new("cp").arg("-Rp").arg(pristine).arg(run_dir).status().unwrap();
    assert!(ok.success());
    let repo = run_dir.join("work");
    let got = run(bin, &repo, Some(hooks), args);
    let refs = run(stock, &repo, None, &["for-each-ref"]).0;
    let read = |p: &str| std::fs::read_to_string(repo.join(".git").join(p)).unwrap_or_default();
    format!(
        "{got:?}\n{refs}{}--\n{}{}{}--\n{}",
        read("FETCH_HEAD"),
        read("logs/refs/tags/t1"),
        read("logs/refs/tags/t2"),
        read("logs/refs/heads/lb"),
        read("hooklog"),
    )
}

#[test]
fn a_tag_update_checks_no_old_value() {
    let Some(stock) = stock_git::stock_git() else { return };
    let base = std::env::temp_dir().join(format!("zvcs-fetch-tag-check-old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let hooks = base.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("reference-transaction");
    std::fs::write(&hook, "#!/bin/sh\necho \"$1\" >>\"$PWD/.git/hooklog\"\ncat >>\"$PWD/.git/hooklog\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pristine = base.join("pristine");
    fixture(stock, &pristine);
    let run_dir = base.join("run");

    let cases: &[&[&str]] = &[
        // `t1` is pruned, then written afresh.
        &["fetch", "--prune", "-f", "origin", "main:refs/tags/t1"],
        &["fetch", "--prune", "--porcelain", "origin", "+side:refs/tags/t1"],
        // The deletion and the update share one transaction, which refuses both.
        &["fetch", "--prune", "--atomic", "origin", "+side:refs/tags/t1"],
        // A branch passes `check_old` and fails to lock once pruned.
        &["fetch", "--prune", "origin", "+side:refs/heads/lb"],
        // A tag left in place: the hook sees no old value, and an unwritten
        // update still reports as a tag update.
        &["fetch", "origin", "+side:refs/tags/t2"],
        &["fetch", "--atomic", "origin", "+side:refs/tags/t2", "main:refs/tags/lt"],
    ];
    for args in cases {
        assert_eq!(
            outcome(BIN, stock, &pristine, &run_dir, &hooks, args),
            outcome(stock, stock, &pristine, &run_dir, &hooks, args),
            "{args:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}
