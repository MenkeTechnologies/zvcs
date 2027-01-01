//! Three small input and output paths: a directory as `fmt-merge-msg -F`, a NUL in the text of
//! `name-rev --annotate-stdin`, and `repo info --format=table`.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn a_directory_cannot_be_opened() {
    let out = same_as_stock("fmm-dir", "mkdir d; git fmt-merge-msg -F d; echo $?; git fmt-merge-msg -F nope; echo $?");
    assert!(out.contains("fatal: cannot open 'd': Is a directory\n"), "{out}");
}

#[test]
fn a_nul_ends_an_annotated_line() {
    same_as_stock(
        "namerev-nul",
        "git commit -q --allow-empty -m one; h=$(git rev-parse HEAD); printf \"$h x\\0y\\n$h\\n\" | git name-rev --annotate-stdin",
    );
}

#[test]
fn table_is_a_known_format_that_info_does_not_support() {
    let out = same_as_stock(
        "repo-table",
        "git repo info --format=table layout.bare; echo $?; git repo info --format=table --all; echo $?
         git repo info --keys --format=table; echo $?; git repo info --format=zz; echo $?; git repo info --keys --format=table x; echo $?",
    );
    assert!(out.contains("fatal: unsupported output format\n"), "{out}");
}
