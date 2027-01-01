//! What `rebase`, `cherry-pick`, `revert`, `am`, `apply` and `merge` do when a lock they need is
//! held once they have started changing the repository. git reports it at that point, in the
//! order `reset_working_tree()` (reset.c:91-196), `do_pick_commit()` (sequencer.c:2284-2590) and
//! `finish()` (builtin/merge.c:481-540) work. zvcs queued the command for a second run that
//! started from its own half-done state: `rebase --apply` answered 0 with the branch unmoved and
//! `HEAD` detached.
#![cfg(unix)]

#[path = "support/scenario.rs"]
mod scenario;
#[path = "support/stock_git.rs"]
mod stock_git;

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// Run `script` under both gits, compare, and hand over what it left. `None` without an oracle.
fn same(script: &str) -> Option<scenario::Left> {
    Some(scenario::same(stock_git::stock_git_at_least((2, 56, 0))?, BIN, script))
}

#[test]
fn rebase_apply_whose_branch_is_locked_fails_with_the_session_kept() {
    let script = "clean; touch .git/refs/heads/topic.lock; g rebase --apply main; rm .git/refs/heads/topic.lock; g rebase --abort";
    let Some(left) = same(script) else { return };
    assert!(left["stdout"].contains("rc=1"), "{left:?}");
}

#[test]
fn rebase_merge_backend_reports_the_lock_it_meets() {
    for lock in ["HEAD", "ORIG_HEAD", "index", "refs/heads/topic"] {
        for range in ["clean", "conf"] {
            same(&format!("{range}; touch .git/{lock}.lock; g rebase main; rm -f .git/{lock}.lock; g status"));
        }
    }
}

#[test]
fn a_fast_forwarding_rebase_reports_the_locked_branch() {
    for backend in ["--merge", "--apply"] {
        same(&format!(
            "clean; \"$GIT\" checkout -q -b old main~2; touch .git/refs/heads/old.lock; g rebase {backend} main"
        ));
    }
}

#[test]
fn rebase_abort_reports_the_lock_it_meets() {
    for backend in ["--merge", "--apply"] {
        for lock in ["HEAD", "index", "refs/heads/topic"] {
            same(&format!("conf; g rebase {backend} main; touch .git/{lock}.lock; g rebase --abort"));
        }
    }
}

#[test]
fn a_pick_that_cannot_move_head_stops_the_rebase() {
    let script = "clean; g rebase --exec 'touch .git/HEAD.lock' main; rm -f .git/HEAD.lock; g rebase --continue";
    let Some(left) = same(script) else { return };
    assert!(left["stderr"].contains("Could not apply"), "{left:?}");
}

#[test]
fn a_pick_that_cannot_lock_the_index_is_rescheduled() {
    let script = "clean; g rebase --exec 'touch .git/index.lock' main; rm -f .git/index.lock; g rebase --continue";
    let Some(left) = same(script) else { return };
    assert!(left["stderr"].contains("It has been rescheduled"), "{left:?}");
}

#[test]
fn the_second_pick_reports_a_held_index_lock() {
    same("conf; \"$GIT\" checkout -q main; hook post-commit 'touch .git/index.lock'; g cherry-pick topic~1 topic");
    same("conf; hook post-commit 'touch .git/index.lock'; g revert --no-edit HEAD HEAD~1");
}

#[test]
fn am_reports_the_lock_it_meets() {
    let patches = "conf; \"$GIT\" format-patch -q -o ../p main; \"$GIT\" checkout -q main";
    same(&format!("{patches}; touch .git/refs/heads/main.lock; g am ../p/0002* ../p/0003*"));
    same(&format!("{patches}; hook post-applypatch 'touch .git/index.lock'; g am ../p/0002* ../p/0003*"));
}

#[test]
fn a_merge_that_cannot_move_head_dies_there() {
    same("clean; touch .git/refs/heads/topic.lock; g merge main");
    same("clean; \"$GIT\" checkout -q -b old main~2; touch .git/refs/heads/old.lock; g merge main");
}

/// `git apply --index` takes the lock before it writes the worktree (apply.c:4958-4968), so the
/// refused run leaves the files alone.
#[test]
fn apply_index_leaves_the_worktree_alone_when_the_index_is_locked() {
    let script = "clean; \"$GIT\" diff topic~1 topic > ../p; \"$GIT\" checkout -q main; touch .git/index.lock; \
                  \"$GIT\" apply --index ../p >/dev/null 2>&1; echo rc=$?";
    let Some(left) = same(script) else { return };
    assert!(!left.contains_key("h"), "{left:?}");
}

/// `--skip` discards the stopped commit under the same lock (builtin/rebase.c:1390-1393,
/// sequencer.c:3542-3553, builtin/am.c:2071-2107), and a refused one keeps the conflict.
#[test]
fn skip_and_abort_report_a_held_index_lock() {
    for (start, verb) in [
        ("g rebase main", "rebase"),
        ("g rebase --apply main", "rebase"),
        ("\"$GIT\" checkout -q main; g cherry-pick topic~3..topic", "cherry-pick"),
        ("\"$GIT\" format-patch -q -o ../p main; \"$GIT\" checkout -q main; g am ../p/*", "am"),
    ] {
        for action in ["--skip", "--abort"] {
            same(&format!("conf; {start}; touch .git/index.lock; g {verb} {action}"));
        }
    }
}
