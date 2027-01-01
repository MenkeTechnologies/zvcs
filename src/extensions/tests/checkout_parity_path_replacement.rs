//! `git checkout <tree> -- <path>` and `git restore` over an index or a work tree that holds
//! something of another kind: a file where the tree has a directory, and a submodule under
//! `--recurse-submodules`.
#![cfg(unix)]

#[path = "support/shell_cases.rs"]
mod shell_cases;
#[path = "support/stock_git.rs"]
mod stock_git;

use shell_cases::Cases;

const KINDS: &str = r#"
git init -q -b main
echo file >b; mkdir c; echo in >c/in; echo k >k; git add .; git commit -qm one; git tag v1
git rm -q -r b c; mkdir b; echo i >b/i; echo c >c; git add .; git commit -qm two; age
"#;

/// `update_some()` adds with `ADD_CACHE_OK_TO_REPLACE` (builtin/checkout.c:231-232).
#[test]
fn a_restored_path_replaces_the_entries_it_collides_with() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "checkout-df");
    for script in [
        "git checkout -q v1 -- .; git write-tree",
        "git checkout -q v1 -- b; git write-tree",
        "git checkout -q v1 -- c; git write-tree",
        "git restore -s v1 --staged b; git write-tree",
        "git restore -s v1 --overlay -SW .; git write-tree",
    ] {
        cases.same(KINDS, script);
    }
}

const SUBMODULES: &str = r#"
git init -q -b main ../up; echo s >../up/s; git -C ../up add .; git -C ../up commit -qm s
git init -q -b main; echo a >a; git add a; git commit -qm one; git tag v1
git submodule --quiet add ../up sm 2>/dev/null; git submodule --quiet add ../up dir/sm2 2>/dev/null
git commit -qam two; git tag v2
echo s2 >sm/s; git -C sm commit -qam s2; git commit -qam three
"#;

/// `checkout_entry_ca()` and `unlink_entry()` move the submodule (entry.c:517-535, :595-608).
#[test]
fn recursing_moves_adds_and_removes_submodules() {
    let Some(stock) = stock_git::stock_git() else { return };
    let cases = Cases::new(stock, "checkout-recurse");
    for script in [
        "git restore --recurse-submodules -s v1 -SW .",
        "git restore --recurse-submodules -s v2 -SW .; git -C sm rev-parse HEAD; git -C sm status -sb",
        "git checkout -q --recurse-submodules v2 -- sm; git -C sm rev-parse HEAD; git -C sm status -sb",
        "git checkout -q --recurse-submodules v1; git checkout -q --recurse-submodules main; git -C dir/sm2 status -sb",
        "git restore -s v2 -SW .; git -C sm rev-parse HEAD",
    ] {
        cases.same(SUBMODULES, script);
    }
}
