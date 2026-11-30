//! The `post-index-change` hook, compared against stock git on twin fixtures.
//!
//! `do_write_locked_index()` runs it after every index write that reaches it
//! (read-cache.c:3166-3170), with `istate->updated_workdir` and
//! `istate->updated_skipworktree` as its two arguments: the first is set by a
//! successful `unpack_trees()` (unpack-trees.c:2096) — a branch switch, a hard
//! or keep reset, `read-tree`, a cherry-pick or revert — the second by
//! `update-index` (builtin/update-index.c:1114) and a mixed `reset`
//! (builtin/reset.c:499). A conflicted pick writes its index once
//! (sequencer.c:800), and a switch between identical trees still unpacks and so
//! still says `1 0` (builtin/checkout.c:916, :927). zvcs ran no such hook.
//!
//! Every file is dated 2001 before the fixture's last index write, so no entry
//! is racily clean and no write depends on how fast either binary runs.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/stock_git.rs"]
mod stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// Appends its arguments, `GIT_INDEX_FILE` and the directory it runs in to `../hook.log`.
const LOGGER: &str = "#!/bin/sh\n\
    echo \"[$*] idx=${GIT_INDEX_FILE-unset} pwd=$(basename \"$PWD\")\" >> \"$HOOK_LOG\"\n";

fn git(bin: &str, dir: &Path, root: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_EDITOR", ":")
        .env("HOME", root)
        .env("HOOK_LOG", root.join("hook.log"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("TERM", "dumb")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let scrub = |b: &[u8]| String::from_utf8_lossy(b).replace(root.to_str().unwrap(), "ROOT");
    (scrub(&out.stdout), scrub(&out.stderr), out.status.code().unwrap_or(-1))
}

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `main` (c1, c2 editing `a`), `side` off c1 editing `b`, `conf` off c1 editing
/// `a`; `main` checked out, the hook installed, every file dated 2001 and the
/// index refreshed over them. With `dirty`, `a` is modified in the worktree.
fn template(stock: &str, root: &Path, dirty: bool) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    let g = |args: &[&str]| {
        let mut full = vec!["-c", "maintenance.auto=false"];
        full.extend_from_slice(args);
        let (_, err, rc) = git(stock, &repo, root, &full);
        assert_eq!(rc, 0, "fixture {args:?}: {err}");
    };
    g(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a"), "a\n").unwrap();
    std::fs::write(repo.join("b"), "b\n").unwrap();
    std::fs::write(repo.join("sub/s"), "s\n").unwrap();
    g(&["add", "."]);
    g(&["commit", "-q", "-m", "c1"]);
    g(&["checkout", "-q", "-b", "side"]);
    std::fs::write(repo.join("b"), "side\n").unwrap();
    g(&["commit", "-q", "-am", "side"]);
    g(&["checkout", "-q", "-b", "conf", "main"]);
    std::fs::write(repo.join("a"), "conf\n").unwrap();
    g(&["commit", "-q", "-am", "conf"]);
    g(&["checkout", "-q", "main"]);
    std::fs::write(repo.join("a"), "a2\n").unwrap();
    g(&["commit", "-q", "-am", "c2"]);
    if dirty {
        std::fs::write(repo.join("a"), "dirty worktree\n").unwrap();
    }
    let touched = Command::new("touch")
        .args(["-t", "200101010000", "a", "b", "sub/s"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(touched.success());
    // Refreshed over the old dates, the index is newer than every entry it records.
    git(stock, &repo, root, &["update-index", "-q", "--refresh"]);
    let hook = repo.join(".git/hooks/post-index-change");
    std::fs::write(&hook, LOGGER).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo
}

/// Run `args` in a copy of the template under `bin`: what it prints, its exit code, and
/// the hook's log.
fn run(bin: &str, template: &Path, scratch: &Path, sub: &str, args: &[&str]) -> (String, String, i32, String) {
    let _ = std::fs::remove_dir_all(scratch);
    std::fs::create_dir_all(scratch).unwrap();
    let copied = Command::new("cp").arg("-Rp").arg(template).arg(scratch.join("repo")).status().unwrap();
    assert!(copied.success());
    let (out, err, rc) = git(bin, &scratch.join("repo").join(sub), scratch, args);
    let log = std::fs::read_to_string(scratch.join("hook.log")).unwrap_or_default();
    (out, err, rc, log)
}

fn compare(tag: &str, dirty: bool, cases: &[(&str, &[&str])]) {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else {
        return;
    };
    let base = std::env::temp_dir().join(format!("zvcs-post-index-change-{tag}-{}", std::process::id()));
    let _guard = Scratch(base.clone());
    let template = template(stock, &base.join("template"), dirty);
    let scratch = base.join("case");
    for (sub, args) in cases {
        let want = run(stock, &template, &scratch, sub, args);
        let got = run(ZVCS, &template, &scratch, sub, args);
        assert_eq!(got, want, "{args:?}");
    }
}

#[test]
fn unpack_trees_and_skip_worktree_flags() {
    compare(
        "unpack",
        false,
        &[
            ("", &["checkout", "-q", "side"]),
            ("", &["checkout", "-q", "-b", "nb"]),
            ("", &["switch", "-q", "-c", "nb"]),
            ("", &["reset", "-q", "--hard", "HEAD~1"]),
            ("", &["reset", "-q", "HEAD~1"]),
            ("", &["update-index", "--skip-worktree", "b"]),
        ],
    );
}

#[test]
fn a_pick_writes_its_index_once() {
    compare(
        "pick",
        false,
        &[
            ("", &["cherry-pick", "conf"]),
            ("", &["revert", "--no-edit", "HEAD"]),
        ],
    );
}

#[test]
fn staging_commands_run_it_with_neither_flag() {
    compare(
        "staging",
        true,
        &[
            ("", &["add", "a"]),
            ("", &["commit", "-q", "-am", "x"]),
            ("sub", &["rm", "-q", "--cached", "s"]),
            ("", &["update-index", "--refresh"]),
        ],
    );
}
