//! The options `git replay` leaves to `setup_revisions()` (builtin/replay.c:119-200): the order it
//! forces back with a warning, the count limits, and the ones nothing knows.
#![cfg(unix)]

#[path = "support/script_parity.rs"]
mod script_parity;
#[path = "support/stock_git.rs"]
#[allow(dead_code)]
mod stock_git;

use script_parity::same_as_stock;

const REPO: &str = "c() { echo $1 >$1; git add $1; git commit -qm $1; }
c base; git checkout -q -b side; c s1; c s2; c s3; git checkout -q main; c m1
n() { echo \"[$*]\"; echo \"[$*]\" >&2; git replay --ref-action=print \"$@\"; echo $?; }
";

#[test]
fn count_limits_take_the_newest_commits() {
    let out = same_as_stock(
        "replay-count",
        &format!(
            "{REPO} n --onto main main..side -n1; n --onto main main..side -2; n --onto main main..side --skip=1
             n --onto main main..side --skip=1 --max-count=1; n --onto main main..side -n0; n --revert side main..side -n 2
             n --onto main main..side -n; n --onto main main..side --max-count=x"
        ),
    );
    assert!(out.contains("update refs/heads/side "), "{out}");
}

#[test]
fn a_changed_order_is_forced_back_with_a_warning() {
    let out = same_as_stock(
        "replay-order",
        &format!(
            "{REPO} n --onto main main..side --reverse; n --onto main main..side --reverse --reverse
             n --onto main main..side --date-order; n --onto main main..side --author-date-order --reverse
             n --onto main main..side --date-order --topo-order; n --onto main main..side --full-history"
        ),
    );
    assert!(out.contains("'reverse' bit in 'struct rev_info' will be forced"), "{out}");
}

#[test]
fn an_unknown_option_is_reported_after_the_revisions() {
    let out = same_as_stock(
        "replay-unknown",
        &format!("{REPO} n --onto main main..side --zz --yy; n --onto main nope --zz; n --onto main main..side -Z; n --zz"),
    );
    assert!(out.contains("error: unrecognized argument: --zz\n"), "{out}");
}

#[test]
fn three_modes_and_a_blob_base_are_refused_in_stock_words() {
    same_as_stock(
        "replay-modes",
        &format!("{REPO} n --onto side --advance main --revert main main; n --onto HEAD:m1 main..side"),
    );
}
