//! The index `git worktree add` leaves in the new worktree is written by a `reset --hard` there
//! (builtin/worktree.c:393-407), so the `post-index-change` hook runs and the repository's
//! split-index setting applies.
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const PLAIN: &str = r#"
git init -q -b main; mkdir d; echo a >a; echo f >d/f; git add .; git commit -qm one; log_hooks
"#;

#[test]
fn the_index_write_runs_the_hook() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "worktree-hook");
    for script in [
        "git worktree add -q ../nw; git -C ../nw status -sb",
        "git worktree add -q --no-checkout ../nw",
        "git worktree add -q --detach ../nw HEAD; git worktree remove ../nw",
        "git worktree add -q --orphan ../nw; git -C ../nw status -sb",
        "git clone -q --bare . ../b.git; git -C ../b.git worktree add -q ../nw main; cat ../b.git/worktrees/nw/logs/HEAD; rm -rf ../b.git ../nw",
        "git clone -q --bare . ../b.git; git -C ../b.git worktree add -q --no-checkout ../nw main; ls ../b.git/worktrees/nw; rm -rf ../b.git ../nw",
    ] {
        cases.same(PLAIN, script);
    }
}

#[test]
fn a_split_index_repository_gets_a_split_index() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "worktree-split");
    cases.same(
        PLAIN,
        "git config core.splitIndex true; git worktree add -q ../nw; ls .git/worktrees/nw | grep -c '^sharedindex'; git -C ../nw ls-files -s",
    );
}
