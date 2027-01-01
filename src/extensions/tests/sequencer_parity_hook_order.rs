//! The order hooks see a replay in: the worktree, `AUTO_MERGE`, the index, `CHERRY_PICK_HEAD`,
//! `HEAD`, `post-commit`, the clean-up (merge-ort.c:4934-4974, sequencer.c:800-801, :1693-1745),
//! and a `reference-transaction` for every deletion git asks for, present or not.
//!
//! `post-index-change 0 0` is left out of the log: git also writes a refreshed index when the
//! clock makes an entry racily clean.
#![cfg(unix)]

#[path = "support/scenario.rs"]
mod scenario;
#[path = "support/stock_git.rs"]
mod stock_git;

const BIN: &str = env!("CARGO_BIN_EXE_git");

const LOG: &str = "hooklog post-commit post-checkout post-merge post-rewrite reference-transaction; \
                   hook post-index-change '[ \"$1 $2\" = \"0 0\" ] || echo \"index $*\" >> ../hooks.log'";

/// Compare `script` with the hooks of [`LOG`] installed where it says `$LOG`.
fn same(script: &str) {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let left = scenario::same(stock, BIN, &script.replace("$LOG", LOG));
    assert!(!left["hooks.log"].is_empty(), "{left:?}");
}

#[test]
fn rebase_picks() {
    same("clean; $LOG; g rebase main");
    same("clean; $LOG; g rebase --no-ff main~2");
}

#[test]
fn rebase_stops_and_resumes() {
    same("conf; $LOG; g rebase main; echo r > f; \"$GIT\" add f; g rebase --continue");
    same("conf; $LOG; g rebase main; g rebase --skip");
    same("conf; $LOG; g rebase main; g rebase --abort");
}

/// `checkout_up_to_date()` (builtin/rebase.c:857-877) is a whole `reset_working_tree()`: branch,
/// `HEAD`, `post-checkout`.
#[test]
fn rebase_up_to_date_with_a_branch_argument() {
    same("clean; \"$GIT\" checkout -q main; $LOG; g rebase main~2 topic");
    same("clean; $LOG; g rebase main~2 topic");
    same("clean; \"$GIT\" checkout -q main; $LOG; g rebase main~2 topic^0");
}

#[test]
fn am_deletes_rebase_head_after_every_patch() {
    same("clean; \"$GIT\" format-patch -q -o ../p main; \"$GIT\" checkout -q main; $LOG; g am ../p/*");
}

#[test]
fn merge_records_auto_merge_before_the_index() {
    same("clean; $LOG; g merge main");
    same("clean; \"$GIT\" checkout -q -b old main~2; $LOG; g merge --no-ff main");
    same("clean; \"$GIT\" checkout -q -b old main~2; $LOG; g merge --squash main");
}

/// Every index write of an interactive selection (add-patch.c:1577-1581, :2083-2089,
/// builtin/commit.c:400-431, cache-tree.c): none of them depends on the clock.
#[test]
fn a_patch_selection_writes_the_index_as_often() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    // Files and index older than the run, so that nothing in it is racily clean.
    let aged = "clean; echo x >> f; echo y >> g; touch -t 202001010000 f g h m; \"$GIT\" update-index -q --refresh; \
                hook post-index-change 'echo \"index $*\" >> ../hooks.log'";
    for (answers, command) in [
        ("y\\nn\\n", "commit -p -m z"),
        ("a\\na\\n", "commit -p -m z"),
        ("y\\nn\\n", "stash -p"),
        ("a\\na\\n", "stash push -p -k"),
    ] {
        let script = format!("{aged}; printf '{answers}' | g {command}; \"$GIT\" diff-files --name-only");
        let left = scenario::same(stock, BIN, &script);
        assert!(!left["hooks.log"].is_empty(), "{left:?}");
    }
}
