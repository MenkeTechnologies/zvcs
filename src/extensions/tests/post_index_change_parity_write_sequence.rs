//! Which index writes `commit <paths>`, `am` and `rebase` make, and in what order, as
//! the `post-index-change` hook sees them, compared against stock git on twin fixtures.
//!
//! * `commit <paths>`: `prepare_index()` writes the real index into `index.lock` without
//!   committing it (`0 0`), then the false index (`1 0`, an `unpack_trees()` of HEAD)
//!   (builtin/commit.c:534-551); `--dry-run -a` writes the lock it then rolls back.
//! * `am`: `am_run()`'s `repo_refresh_and_write_index()` (builtin/am.c:1819) writes before
//!   the patch is applied, and `-3`'s `--build-fake-ancestor` child, `write_index_as_tree()`
//!   and in-process apply write the scratch index without exporting it as `GIT_INDEX_FILE`
//!   (builtin/am.c:1562-1624).
//! * `rebase`: `checkout_onto()` is an `unpack_trees()` (`1 0`), and the in-core index it
//!   leaves keeps `cache_changed`, so `complete_action()`'s `require_clean_work_tree()`
//!   and `pick_commits()`'s `read_and_refresh_cache()` both write it (sequencer.c:6774-6778,
//!   :5134); `--skip` and `--continue` carry the flag into `sequencer_continue()`.
//!
//! Every file is dated 2001 before the fixture's last index write, so no entry is racily
//! clean and no write depends on how fast either binary runs.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/stock_git.rs"]
mod stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// Appends its arguments and `GIT_INDEX_FILE` to `$HOOK_LOG`.
const LOGGER: &str = "#!/bin/sh\necho \"[$*] idx=${GIT_INDEX_FILE-unset}\" >> \"$HOOK_LOG\"\n";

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

/// `main` (c1, c2 editing `a`) and `side` off c1 editing `b`, with `side`'s and `main`'s
/// last commits as `.git/side.patch` and `.git/c2.patch`; `main` checked out, then the
/// shell line `extra` run with `git` naming stock, every file dated 2001 and the index
/// refreshed over them, and the hook installed.
fn template(stock: &str, root: &Path, extra: &str) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let script = format!(
        "git() {{ \"$STOCK\" -c maintenance.auto=false \"$@\"; }}
         git init -q -b main && echo a > a && echo b > b && git add . && git commit -q -m c1 &&
         git checkout -q -b side && echo side > b && git commit -q -am side &&
         git format-patch -1 --stdout > .git/side.patch && git checkout -q main &&
         echo a2 > a && git commit -q -am c2 && git format-patch -1 --stdout > .git/c2.patch &&
         {{ {extra}; }} >/dev/null 2>&1; touch -t 200101010000 a b && git update-index -q --refresh >/dev/null; true"
    );
    shell(stock, &repo, root, &script);
    let hook = repo.join(".git/hooks/post-index-change");
    std::fs::write(&hook, LOGGER).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo
}

/// `script` through `sh` in `dir`, with `$STOCK` naming stock git and the fixture's
/// environment.
fn shell(stock: &str, dir: &Path, root: &Path, script: &str) {
    let ok = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .env("STOCK", stock)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_EDITOR", ":")
        .env("HOME", root)
        .env("HOOK_LOG", root.join("prep.log"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .status()
        .unwrap()
        .success();
    assert!(ok, "{script}");
}

/// Run `args` in a copy of the template under `bin`, the shell line `prep` (stock as `git`)
/// first: what it prints, its exit code, and the hook's log of `args` alone.
fn run(stock: &str, bin: &str, template: &Path, scratch: &Path, prep: &str, args: &[&str]) -> (String, String, i32, String) {
    let _ = std::fs::remove_dir_all(scratch);
    std::fs::create_dir_all(scratch).unwrap();
    let copied = Command::new("cp").arg("-Rp").arg(template).arg(scratch.join("repo")).status().unwrap();
    assert!(copied.success());
    let repo = scratch.join("repo");
    shell(stock, &repo, scratch, &format!("git() {{ \"$STOCK\" \"$@\"; }}; {prep}"));
    let (out, err, rc) = git(bin, &repo, scratch, args);
    // `.git/index.stash.<pid>` names each binary's own process.
    let log = std::fs::read_to_string(scratch.join("hook.log")).unwrap_or_default();
    let log = log
        .split_inclusive('\n')
        .map(|line| match line.find("index.stash.") {
            Some(at) => format!("{}index.stash.PID\n", &line[..at]),
            None => line.to_string(),
        })
        .collect();
    (out, err, rc, log)
}

fn compare(tag: &str, extra: &str, cases: &[(&str, &[&str])]) {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else {
        return;
    };
    let base = std::env::temp_dir().join(format!("zvcs-index-write-sequence-{tag}-{}", std::process::id()));
    let _guard = Scratch(base.clone());
    let template = template(stock, &base.join("template"), extra);
    let scratch = base.join("case");
    for (prep, args) in cases {
        let want = run(stock, stock, &template, &scratch, prep, args);
        assert!(!want.3.is_empty(), "stock wrote no index for {args:?}");
        let got = run(stock, ZVCS, &template, &scratch, prep, args);
        assert_eq!(got, want, "{prep} / {args:?}");
    }
}

#[test]
fn commit_with_paths_writes_the_real_index_into_its_lock_first() {
    compare(
        "commit",
        ":",
        &[
            ("echo x >> a; echo y >> b", &["commit", "-q", "-m", "p", "a"]),
            ("echo x >> a", &["commit", "--dry-run", "-a"]),
        ],
    );
}

#[test]
fn am_refreshes_and_three_way_keeps_its_scratch_index_unexported() {
    compare("am", ":", &[(":", &["am", ".git/side.patch"])]);
    compare(
        "am3",
        "git reset -q --hard HEAD~1 && echo conf > a && git commit -q -am conf",
        &[(":", &["am", "-3", ".git/c2.patch"])],
    );
}

#[test]
fn rebase_writes_after_checkout_onto_and_before_the_picks() {
    compare("rebase", ":", &[(":", &["rebase", "side"]), ("touch -t 200201010000 b", &["rebase", "side"])]);
}

#[test]
fn rebase_skip_and_continue_carry_the_changed_index() {
    compare(
        "resume",
        "git checkout -q -b conf main~1 && echo conf > a && git commit -q -am conf &&
         echo b2 > b && git commit -q -am b2 && git rebase -q main",
        &[(":", &["rebase", "--skip"]), ("echo r > a; git add a", &["rebase", "--continue"])],
    );
}

#[test]
fn stash_builds_w_in_its_own_index_and_resets_through_children() {
    compare(
        "stash",
        ":",
        &[
            ("echo x >> a", &["stash", "push"]),
            ("echo x >> a; echo y >> b; git add b", &["stash", "push", "-k"]),
            ("echo x >> a; echo u > u", &["stash", "push", "-u"]),
            ("echo x >> a; echo y >> b; git add a b", &["stash", "push", "--staged", "--", "a"]),
        ],
    );
}

#[test]
fn stash_apply_index_and_autostash_reapply_run_stock_children() {
    compare(
        "apply",
        "git config rerere.enabled true && echo y >> b && git add b && echo x >> a && git stash -q &&
         echo z >> a && git commit -q -am z",
        &[(":", &["stash", "apply", "--index"]), (":", &["stash", "apply"])],
    );
    compare(
        "autostash",
        "git branch other && echo s >> a && git commit -q -am s && git checkout -q other",
        &[("echo x >> a", &["checkout", "-m", "main"])],
    );
}
