//! `git checkout-index` paths go through `prefix_path()` (setup.c:147-157): an outside path is reported
//! against the work tree, and a trailing slash or an empty argument survives.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn paths_from_a_subdirectory() {
    let out = same_as_stock(
        "coidx-paths",
        "mkdir d; echo b >d/b; git add .; git commit -qm c; cd d; rm b; git checkout-index /etc/passwd; echo $?; git checkout-index ../../x; echo $?
         git checkout-index ''; echo $?; git checkout-index ../d/; echo $?; git checkout-index \"$PWD/b\"; echo $?; cat b
         echo ../../q | git checkout-index --stdin; echo $?",
    );
    assert!(out.contains("/r/work'\n") && out.contains("git checkout-index: d/ is not in the cache\n"), "{out}");
}
