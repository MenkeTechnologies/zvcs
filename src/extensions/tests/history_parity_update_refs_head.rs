//! `git history --update-refs=head` on the commit `HEAD` names, and a name that is no commit.
//! `compute_pending_ref_updates()` queues `HEAD` itself (builtin/history.c:378-403), whose update moves
//! the branch it is on, or `HEAD` alone when detached.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

const REPO: &str = "git commit -q --allow-empty -m one; echo a >a; git add a; git commit -qm two; git branch other;
";

#[test]
fn rewording_head_moves_the_branch_it_is_on() {
    let out = same_as_stock(
        "history-head",
        &format!(
            "{REPO} GIT_EDITOR='printf new >' git history reword --dry-run --update-refs=head HEAD
             GIT_EDITOR='printf new >' git history reword --update-refs=head HEAD; echo $?
             git symbolic-ref HEAD; git log --format='%s' main; git log --format=%s other; git reflog main; git reflog"
        ),
    );
    assert!(out.contains("0\nrefs/heads/main\nnew\none\ntwo\none\n"), "{out}");
}

#[test]
fn a_detached_head_moves_alone() {
    let out = same_as_stock(
        "history-detached",
        &format!(
            "{REPO} git checkout -q --detach; GIT_EDITOR='printf new >' git history reword --update-refs=head HEAD; echo $?
             git log -1 --format=%s; git log -1 --format=%s main; git reflog"
        ),
    );
    assert!(out.contains("0\nnew\ntwo\n"), "{out}");
}

#[test]
fn a_staged_fixup_of_head_moves_the_branch() {
    same_as_stock(
        "history-fixup",
        &format!("{REPO} echo b >>a; git add a; git history fixup --update-refs=head HEAD; echo $?; git for-each-ref; git status -s"),
    );
}

#[test]
fn a_name_of_another_type_says_what_it_is() {
    let out = same_as_stock(
        "history-type",
        &format!("{REPO} git history reword HEAD:a; echo $?; git history drop 'HEAD^{{tree}}'; echo $?"),
    );
    assert!(out.contains("is a blob, not a commit\nerror: commit cannot be found: HEAD:a\n"), "{out}");
}
