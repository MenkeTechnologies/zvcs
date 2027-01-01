//! When `core.packedRefsTimeout`, `core.filesRefLockTimeout` and `core.logAllRefUpdates` are
//! refused. The files ref backend reads each at its first use — the packed-refs lock of a
//! deletion (refs/files-backend.c:3085, refs/packed-backend.c:1242-1247), the first loose lock
//! (:731), the finish of a transaction (:3327) — so a bad value ends a command after whatever it
//! had already done: the worktree and index of a pick, or nothing at all when it touches no ref.
#![cfg(unix)]

#[path = "support/scenario.rs"]
mod scenario;
#[path = "support/stock_git.rs"]
mod stock_git;

const BIN: &str = env!("CARGO_BIN_EXE_git");

const BAD: [&str; 3] = ["core.packedRefsTimeout=on", "core.filesRefLockTimeout=x", "core.logAllRefUpdates=="];

/// Compare `script` under both gits with `$BAD` expanded to each refused setting.
fn same_for_each(script: &str) {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for bad in BAD {
        scenario::same(stock, BIN, &script.replace("$BAD", bad));
    }
}

#[test]
fn rebase_dies_where_the_ref_store_first_reads_it() {
    same_for_each("clean; g -c $BAD rebase main");
    same_for_each("clean; g -c $BAD rebase --apply main");
    same_for_each("clean; g -c $BAD rebase -i --exec false HEAD~2");
}

#[test]
fn rebase_resume_dies_where_the_ref_store_first_reads_it() {
    same_for_each("conf; g rebase main; g -c $BAD rebase --abort");
    same_for_each("conf; g rebase main; g -c $BAD rebase --skip");
    same_for_each("conf; g rebase main; echo r > f; \"$GIT\" add f; g -c $BAD rebase --continue");
}

#[test]
fn a_pick_leaves_its_merge_behind() {
    same_for_each("conf; \"$GIT\" checkout -q main; g -c $BAD cherry-pick topic~2");
    same_for_each("conf; \"$GIT\" checkout -q main; g -c $BAD cherry-pick topic");
    same_for_each("conf; g -c $BAD revert --no-edit HEAD~1");
}

/// `reset_merge()` is a child `git reset --merge`; its failure is the sequencer's, which keeps
/// the sequence (sequencer.c:3618-3625).
#[test]
fn abort_and_skip_fail_with_the_sequence_kept() {
    same_for_each("conf; \"$GIT\" checkout -q main; g cherry-pick topic~3..topic; g -c $BAD cherry-pick --abort");
    same_for_each("conf; \"$GIT\" checkout -q main; g cherry-pick topic~3..topic; g -c $BAD cherry-pick --skip");
}

/// `rollback_index_files()`: the staging of `-a` does not outlive a commit that dies.
#[test]
fn commit_a_puts_the_index_back() {
    same_for_each("clean; echo x >> f; g -c $BAD commit -am x; g status -s");
}
