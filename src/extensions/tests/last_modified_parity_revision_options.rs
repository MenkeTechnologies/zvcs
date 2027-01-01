//! The revision options `git last-modified` accepts and has no use for, an unborn branch and a blob
//! operand (builtin/last-modified.c:125-168, :345-371, :478-518).
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn inert_options_change_nothing() {
    let out = same_as_stock(
        "lm-inert",
        "echo a >a; git add a; git commit -qm one; echo b >b; git add b; git commit -qm two
         for o in --reverse -p --stat --first-parent --no-merges --author=zz --topo-order --grep=x --oneline --zz; do echo $o; echo $o >&2; git last-modified $o; echo $?; done",
    );
    assert!(out.contains("--reverse\n") && !out.contains("argument: --reverse"), "{out}");
}

#[test]
fn an_unborn_branch_and_a_blob_are_named() {
    let out = same_as_stock(
        "lm-unborn",
        "git last-modified; echo $?; echo a >a; git add a; git commit -qm one; git last-modified HEAD:a; echo $?; git last-modified $(git rev-parse HEAD:a); echo $?",
    );
    assert!(out.contains("fatal: your current branch 'main' does not have any commits yet\n"), "{out}");
}
