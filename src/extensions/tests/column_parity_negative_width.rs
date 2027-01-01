//! A `git column` width below the indent: `layout()` divides in `size_t` (column.c:47-51), so a negative
//! width is a huge one.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

#[test]
fn a_negative_width_lays_out_one_row() {
    let out = same_as_stock(
        "column-width",
        "for w in -5 -1 1 2; do for m in column row; do echo \"$w $m\"; printf 'a\\nbb\\ncccc\\n' | git column --mode=$m --width=$w; printf 'a\\nbb\\ncccc\\n' | git column --mode=$m --width=$w --indent='  '; done; done",
    );
    assert!(out.contains("-5 row\na    bb   cccc\n"), "{out}");
}
