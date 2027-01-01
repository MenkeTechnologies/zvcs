//! Argument bytes that are not UTF-8 reach the output as they are, in `--trailer` of
//! `interpret-trailers` and `commit`, the contact of `check-mailmap` and the path of `checkout-index`.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn argument_bytes_are_passed_through() {
    let out = same_as_stock(
        "raw-bytes",
        "t=$(printf 'X: a\\376b'); git interpret-trailers --trailer \"$t\" </dev/null
         git -c trailer.x.cmd=echo interpret-trailers --trailer \"$t\" </dev/null
         git commit -q --allow-empty -m s --trailer \"$t\"; git cat-file commit HEAD | tail -1
         git check-mailmap \"$(printf 'N\\377 <n@example.com>')\"; git checkout-index \"$(printf 'p\\377')\"; echo $?",
    );
    assert!(out.contains("X: a\\xfeb\n") && out.contains("N\\xff <n@example.com>\n"), "{out}");
}
