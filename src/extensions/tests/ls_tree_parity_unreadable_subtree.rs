//! `git ls-tree` over a subtree that is missing, corrupt or not a tree: `read_tree_at()` stops with -1
//! after `repo_parse_tree()`'s error and the entries before it stay printed (tree.c:29-30, :186-206).
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

const REPO: &str = "echo a >a; mkdir -p d/e; echo b >d/b; echo c >d/e/c; echo z >z; git add .; git commit -qm c
p() { o=$(git rev-parse \"$1\"); echo .git/objects/$(echo $o | cut -c1-2)/$(echo $o | cut -c3-); }
";

#[test]
fn a_missing_subtree_ends_the_listing() {
    let out = same_as_stock(
        "lstree-missing",
        &format!("{REPO} rm -f $(p HEAD:d/e); git ls-tree -r --name-only HEAD; echo $?; git ls-tree -d -r HEAD; echo $?; git ls-tree HEAD d/e/c; echo $?; git ls-tree HEAD; echo $?"),
    );
    assert!(out.contains("a\nd/b\n1\n") && out.contains("error: Could not read "), "{out}");
}

#[test]
fn a_corrupt_subtree_is_fatal() {
    let out = same_as_stock(
        "lstree-corrupt",
        &format!("{REPO} f=$(p HEAD:d); chmod 644 $f; printf junk >$f; git ls-tree -r --name-only HEAD; echo $?"),
    );
    assert!(out.contains("a\n128\n") && out.contains(" is corrupt\n"), "{out}");
}

#[test]
fn a_tree_entry_that_names_a_blob_is_an_error() {
    let out = same_as_stock(
        "lstree-blob",
        &format!("{REPO} b=$(git rev-parse HEAD:a); t=$(perl -e 'print \"100644 A\\0\", $b = pack(\"H*\", shift), \"40000 d\\0$b\"' $b | git hash-object -t tree -w --stdin); git ls-tree -r --name-only $t; echo $?"),
    );
    assert!(out.contains(" not a tree\n"), "{out}");
}
