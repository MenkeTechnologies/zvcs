//! The hooks git runs around commit, merge, rebase, revert, worktree and
//! `git hook run`, compared against stock git on twin fixtures.
//!
//! * `run_hooks_opt()` runs `list_hooks()`: every `hook.<friendly-name>.command`
//!   configured for the event, then the hookdir script (hook.c:536-553), so a
//!   configured `pre-commit` vetoes `git commit` and a configured `post-checkout`
//!   fires for `git worktree add` (builtin/worktree.c:609-620). zvcs ran only the
//!   hookdir script outside `git hook run`.
//! * The sequencer's `prepare-commit-msg` and `post-commit` go through
//!   `run_commit_hook(0, r->index_file, …)` (sequencer.c:1367, :1699), so the hook
//!   sees `GIT_INDEX_FILE=.git/index` and `GIT_EDITOR=:` (commit.c:1994-2016).
//! * `rebase <upstream> <branch>` hands `post-checkout` the `HEAD` it read before
//!   detaching (reset.c:80-83, :126-128), not `<branch>`.
//! * `merge --squash` reports `Automatic merge went well` after `finish()` ran
//!   `post-merge` (builtin/merge.c:537, :1863-1872).
//! * `git hook run` hands the hookdir script `find_hook()`'s spelling as `$0` and
//!   exports `GIT_PREFIX` (setup.c:2069-2076).
//! * A reword's `git commit` is a child process with its own `advise_given` list
//!   (hook.c:50-53), so the `advice.ignoredHook` hints repeat inside it.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/stock_git.rs"]
mod stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// A hook that reports its name, `$0`, its arguments and the environment git
/// gives it on stderr, and one line on stdout (which git points at stderr).
const LOGGER: &str = "#!/bin/sh\n\
    echo \"$(basename \"$0\") out\"\n\
    echo \"== $(basename \"$0\") $0 [$*] idx=${GIT_INDEX_FILE-unset} ed=${GIT_EDITOR-unset} pfx=${GIT_PREFIX-unset} dir=${GIT_DIR-unset}\" >&2\n";

struct Twin {
    root: PathBuf,
}

impl Drop for Twin {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn git(bin: &str, dir: &Path, root: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> (String, String, i32) {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
        .env_remove("VISUAL")
        .env("HOME", root)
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
        .env("TZ", "UTC");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let scrub = |b: &[u8]| String::from_utf8_lossy(b).replace(root.to_str().unwrap(), "ROOT");
    (scrub(&out.stdout), scrub(&out.stderr), out.status.code().unwrap_or(-1))
}

impl Twin {
    /// `main` (c1, c2), `topic` off c1 with one commit, built by stock git; the
    /// hooks named in `hooks` installed with `mode`.
    fn new(tag: &str, side: &str, stock: &str, hooks: &[&str], mode: u32) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-hooks-cfg-{tag}-{side}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo/sub")).unwrap();
        let t = Twin { root };
        let repo = t.repo();
        let g = |args: &[&str]| {
            let mut full = vec!["-c", "maintenance.auto=false"];
            full.extend_from_slice(args);
            git(stock, &repo, &t.root, &full, &[])
        };
        g(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "a\n").unwrap();
        std::fs::write(repo.join("sub/s"), "s\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "c1"]);
        g(&["branch", "topic"]);
        std::fs::write(repo.join("a"), "a\nb\n").unwrap();
        g(&["commit", "-q", "-am", "c2"]);
        g(&["checkout", "-q", "topic"]);
        std::fs::write(repo.join("t"), "t\n").unwrap();
        g(&["add", "t"]);
        g(&["commit", "-q", "-m", "t1"]);
        g(&["checkout", "-q", "main"]);
        for name in hooks {
            let path = repo.join(".git/hooks").join(name);
            std::fs::write(&path, LOGGER).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        t
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }
}

/// Run `steps` (each a git invocation, in `sub` of the repository) under both
/// binaries on twin fixtures and compare everything they print.
fn compare(tag: &str, hooks: &[&str], mode: u32, sub: &str, steps: &[&[&str]], env: &[(&str, &str)]) {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else {
        return;
    };
    let run = |side: &str, bin: &str| {
        let t = Twin::new(tag, side, stock, hooks, mode);
        let dir = t.repo().join(sub);
        let mut all = Vec::new();
        for step in steps {
            all.push(git(bin, &dir, &t.root, step, env));
        }
        all
    };
    let want = run("stock", stock);
    let got = run("zvcs", ZVCS);
    for (i, (w, g)) in want.iter().zip(&got).enumerate() {
        assert_eq!(g, w, "{tag}: step {i} {:?}", steps[i]);
    }
}

const COMMIT_HOOKS: &[&str] = &["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit"];

#[test]
fn configured_hooks_run_before_the_hookdir_script_and_can_veto() {
    let cfg: &[&str] = &[
        "-c",
        "hook.lint.event=pre-commit",
        "-c",
        "hook.lint.event=commit-msg",
        "-c",
        "hook.lint.event=post-commit",
        "-c",
        "hook.lint.command=echo lint idx=${GIT_INDEX_FILE##*/} ed=$GIT_EDITOR >&2",
    ];
    let commit = [cfg, &["commit", "--allow-empty", "-m", "e"]].concat();
    let veto = [
        &["-c", "hook.no.event=pre-commit", "-c", "hook.no.command=echo refusing; exit 3"][..],
        &["commit", "--allow-empty", "-m", "v"],
    ]
    .concat();
    let disabled = [cfg, &["-c", "hook.lint.enabled=false", "commit", "--allow-empty", "-m", "d"]].concat();
    let merge = [
        &["-c", "hook.m.event=pre-merge-commit", "-c", "hook.m.command=exit 1"][..],
        &["merge", "-m", "mm", "topic"],
    ]
    .concat();
    compare(
        "commit",
        COMMIT_HOOKS,
        0o755,
        ".",
        &[&commit, &veto, &disabled, &merge, &["log", "--format=%s", "-3"]],
        &[],
    );
}

#[test]
fn worktree_add_runs_a_configured_post_checkout_hook() {
    compare(
        "worktree",
        &[],
        0o755,
        ".",
        &[&[
            "-c",
            "hook.pc.event=post-checkout",
            "-c",
            "hook.pc.command=echo pc",
            "worktree",
            "add",
            "-q",
            "../wt",
            "topic",
        ]],
        &[],
    );
}

#[test]
fn sequencer_commit_hooks_see_the_index_and_no_editor() {
    compare(
        "sequencer",
        COMMIT_HOOKS,
        0o755,
        ".",
        &[&["revert", "--no-edit", "HEAD"], &["checkout", "-q", "topic"], &["cherry-pick", "main~1"]],
        &[],
    );
}

#[test]
fn rebase_onto_a_named_branch_reports_the_head_it_detached_from() {
    compare("rebase", &["post-checkout", "pre-rebase"], 0o755, ".", &[&["rebase", "main", "topic"]], &[]);
}

#[test]
fn squash_merge_reports_success_after_post_merge() {
    compare("squash", &["post-merge"], 0o755, ".", &[&["merge", "--squash", "topic"]], &[]);
}

#[test]
fn hook_run_names_the_script_as_git_spells_it_and_exports_the_prefix() {
    compare("hookrun", &["pre-commit"], 0o755, "sub", &[&["hook", "run", "pre-commit", "--", "x"]], &[]);
}

#[test]
fn a_reword_child_commit_repeats_the_ignored_hook_hints() {
    compare(
        "reword",
        &["post-checkout", "pre-commit", "prepare-commit-msg", "commit-msg", "post-commit", "post-rewrite"],
        0o644,
        ".",
        &[&["checkout", "-q", "topic"], &["rebase", "-i", "main"]],
        &[("GIT_SEQUENCE_EDITOR", "perl -i -pe s/^pick/reword/"), ("GIT_EDITOR", "true")],
    );
}
