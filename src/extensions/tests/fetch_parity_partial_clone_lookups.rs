//! A partial clone that looks at what it has must not fetch what it lacks.
//!
//! `prefetch_cache_entries()` surveys the checkout with
//! `OBJECT_INFO_FOR_PREFETCH` and asks for everything missing at once
//! (read-cache.c:3735-3756); `find_non_local_tags()` uses `odb_has_object(…, 0)`
//! (builtin/fetch.c:385-422). zvcs' lookups went to the promisor remote, so a
//! clone fetched its blobs one pack at a time, and a deepening fetch brought in
//! tags whose history it does not have.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

fn fixture(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    p.setup("src", &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    p.commit("src", "a", "one\n");
    p.setup("src", &["tag", "-a", "-m", "old", "old"]);
    for (file, content) in [("b", "two\n"), ("c", "three\n"), ("d", "four\n")] {
        p.commit("src", file, content);
    }
    Some(p)
}

#[test]
fn a_checkout_fetches_its_blobs_in_one_pack() {
    let Some(p) = fixture("partial-prefetch") else { return };
    let ran = p.same("", &["clone", "-q", "--filter=blob:none", "file://ROOT/src", "work"]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert_eq!(p.packs("work/.git/objects"), [2, 2]);
    p.same_repository("work");
}

#[test]
fn deepening_does_not_fetch_a_tag_below_the_boundary() {
    let Some(p) = fixture("partial-deepen") else { return };
    let clone = ["clone", "-q", "--filter=blob:none", "--depth", "1", "file://ROOT/src", "work"];
    p.same("", &clone);
    let ran = p.same("work", &["fetch", "--deepen", "1"]);
    assert!(!ran.err.contains("old"), "{}", ran.err);
    assert_eq!(p.same("work", &["tag"]).out, "");
    let ran = p.same("work", &["fetch", "--unshallow"]);
    assert!(ran.err.contains("old"), "{}", ran.err);
    assert_eq!(p.same("work", &["tag"]).out, "old\n");
}
