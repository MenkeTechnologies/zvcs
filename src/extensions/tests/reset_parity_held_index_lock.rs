//! `git reset` with `index.lock` held takes the lock before the worktree, the index or `HEAD`
//! change (builtin/reset.c:489-492). zvcs moved the branch first and was then queued for a
//! second run, so `git reset HEAD~1` went back two commits; `reset --hard` and `merge --abort`
//! rewrote the worktree.
#![cfg(unix)]

#[path = "support/scenario.rs"]
mod scenario;
#[path = "support/stock_git.rs"]
mod stock_git;

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// The repository after a refused `command`: everything but the two output streams, where a
/// queued command also says that it was queued.
fn left_by(bin: &str, fixture: &str, command: &str) -> scenario::Left {
    let mut left = scenario::run(bin, &format!("{fixture}; touch .git/index.lock; \"$GIT\" {command}"));
    left.remove("stdout");
    left.remove("stderr");
    left
}

#[test]
fn a_refused_reset_changes_nothing() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for mode in ["--mixed", "--hard", "--merge", "--keep"] {
        let command = format!("reset {mode} HEAD~1");
        let want = left_by(stock, "clean", &command);
        assert_eq!(want["status"], "Some(128)");
        assert_eq!(left_by(BIN, "clean", &command), want, "{command}");
    }
}

#[test]
fn a_refused_merge_abort_changes_nothing() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let fixture = "conf; \"$GIT\" merge main";
    let want = left_by(stock, fixture, "merge --abort");
    assert_eq!(want["status"], "Some(128)");
    assert_eq!(left_by(BIN, fixture, "merge --abort"), want);
}

/// The index is written before `reset_refs()` (builtin/reset.c:493-536), as the hooks see.
#[test]
fn a_mixed_reset_writes_the_index_before_the_refs() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let log = "hooklog post-index-change reference-transaction";
    scenario::same(stock, BIN, &format!("clean; {log}; g reset -q main"));
}
