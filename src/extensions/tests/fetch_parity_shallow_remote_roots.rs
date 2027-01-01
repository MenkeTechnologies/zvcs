//! Fetching from a shallow repository into one that is not.
//!
//! The refs that need a shallow root are refused, but the pack that came with
//! them stays, so the next fetch finds every wanted object present and none of
//! them reachable. `check_exist_and_connected()` (builtin/fetch.c:1389-1426)
//! then still asks for a transfer, `find_common()` leaves out only what is
//! COMPLETE (fetch-pack.c:396-399), and a followed tag that was refused is
//! proposed and refused again by `backfill_tags()` (builtin/fetch.c:2075-2089).
//! zvcs took presence for reachability and failed the fetch with
//! `did not send all necessary objects`.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

/// `up` is a shallow clone whose annotated tag names the boundary commit itself; `work` is empty.
fn fixture(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    for n in ["one\n", "two\n", "three\n"] {
        p.commit("src", "f", n);
    }
    p.setup("src", &["tag", "-a", "-m", "v", "v", "HEAD~1"]);
    p.setup("", &["clone", "-q", "--depth", "2", "file://ROOT/src", "up"]);
    p.setup("", &["init", "-q", "work"]);
    Some(p)
}

#[test]
fn a_refused_fetch_is_refused_again_and_can_then_be_accepted() {
    let Some(p) = fixture("fetch-shallow-again") else { return };
    let ran = p.same("work", &["fetch", "../up"]);
    assert!(ran.err.contains("rejected HEAD because shallow roots"), "{}", ran.err);
    let ran = p.same("work", &["fetch", "../up", "main:x"]);
    assert_eq!(ran.code, 0);
    assert_eq!(ran.err.matches("rejected refs/tags/v because").count(), 2, "{}", ran.err);
    assert_eq!(p.exists("work/.git/shallow"), [false, false]);
    let ran = p.same("work", &["fetch", "--update-shallow", "../up", "main:x"]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert_eq!(p.exists("work/.git/shallow"), [true, true]);
    p.same_repository("work");
}

#[test]
fn a_complete_remote_supplies_the_history_a_refused_fetch_lacks() {
    let Some(p) = fixture("fetch-shallow-complete") else { return };
    p.same("work", &["fetch", "../up", "main:x"]);
    let ran = p.same("work", &["fetch", "../src", "main:y"]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    p.same_repository("work");
}
