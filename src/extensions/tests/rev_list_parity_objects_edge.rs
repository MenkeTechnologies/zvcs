//! Which objects `rev-list --objects <a>..<b>` leaves out, and when an exclusion
//! cancels `--no-walk`.
//!
//! `mark_edges_uninteresting()` (list-objects.c:283-335) marks the trees of the
//! uninteresting *parents* of the listed commits. zvcs marked the trees of the whole
//! excluded ancestry, so a blob an older commit held and the range brings back, as a
//! revert does, was missing from the list. It also died on an excluded ancestor it
//! could not read, which git never reads.
//!
//! `add_pending_object_with_path()` clears `revs->no_walk` for an UNINTERESTING
//! object of any type (revision.c:303-304), and `A...B` of unrelated histories pends
//! none: `show A...B` prints the two commits.
//!
//! Skipped when no stock git is available.

#[path = "support/damaged_history.rs"]
mod damaged_history;
#[path = "support/stock_git.rs"]
mod stock_git;

use damaged_history::{assert_same, commit, differences, history, init, ok, Damage};
use stock_git::stock_git_at_least;

fn cases(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| line.to_string()).collect()
}

#[test]
fn a_blob_the_range_brings_back_is_listed() {
    let Some(git) = stock_git_at_least((2, 56, 0)) else { return };
    let repo = init(git, "brings-back");
    for (n, body) in ["a", "b", "a", "c", "a"].into_iter().enumerate() {
        commit(git, &repo.0, &[("f", body)], &format!("c{n}"), n as u32 + 1);
    }
    let listed = ok(git, &repo.0, &["rev-list", "--objects", "HEAD~3..HEAD~2"], 9);
    assert_eq!(listed.lines().count(), 3, "stock lists the commit, its tree and the blob: {listed}");
    let found = differences(
        git,
        &repo.0,
        &cases(&[
            "rev-list --objects HEAD~3..HEAD~2",
            "rev-list --objects HEAD~3..HEAD",
            "rev-list --objects HEAD~1..HEAD",
            "rev-list --objects HEAD ^HEAD~3 ^HEAD~4",
            "rev-list --objects --no-walk HEAD~3..HEAD",
            "rev-list --objects HEAD~3..HEAD --no-walk",
            "rev-list --objects-edge HEAD~3..HEAD",
            "rev-list --objects-edge-aggressive HEAD ^HEAD~3 ^HEAD~4",
            "rev-list --objects -1 HEAD~3..HEAD",
            "rev-list --objects HEAD~3..HEAD -- f",
        ]),
    );
    assert_same("brings back", found);
}

#[test]
fn an_unreadable_excluded_ancestor_is_not_read() {
    let Some(git) = stock_git_at_least((2, 56, 0)) else { return };
    let repo = history(git, Damage::Missing, "objects-missing");
    let found = differences(
        git,
        &repo.0,
        &cases(&[
            "rev-list --objects HEAD~2..HEAD",
            "rev-list --objects-edge HEAD~2..HEAD",
            "rev-list --objects-edge-aggressive HEAD~2..HEAD",
        ]),
    );
    assert_same("missing ancestor", found);
}

#[test]
fn only_a_pended_exclusion_cancels_no_walk() {
    let Some(git) = stock_git_at_least((2, 56, 0)) else { return };
    let repo = history(git, Damage::None, "no-walk");
    let dir = &repo.0;
    ok(git, dir, &["checkout", "-q", "--orphan", "other"], 11);
    commit(git, dir, &[("z", "1\n")], "o1", 11);
    commit(git, dir, &[("z", "2\n")], "o2", 12);
    let found = differences(
        git,
        dir,
        &cases(&[
            "rev-list --no-walk blob..HEAD",
            "rev-list --no-walk ^blob HEAD",
            "rev-list --no-walk main...other",
            "rev-list --no-walk main...side",
            "show -s --oneline main...other",
            "show -s --oneline main...side",
            "log --oneline --no-walk main...other",
            "log --oneline --no-walk l1^! l4",
            "show -s --oneline l1^!",
        ]),
    );
    assert_same("no-walk", found);
}
