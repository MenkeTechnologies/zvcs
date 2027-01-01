//! Which objects go into a pack for a history that reverts itself.
//!
//! git marks only the trees at the edge of what the other side has
//! (list-objects.c:`mark_edges_uninteresting()`), so an object an older commit already had is
//! sent again when it comes back. zvcs left out everything the whole excluded history holds.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

fn reverting(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    p.make_dir("src/d");
    for (n, content) in ["one\n", "two\n", "three\n", "one\n", "two\n", "four\n"].iter().enumerate() {
        p.commit("src", "d/f", content);
        p.setup("src", &["tag", &format!("c{}", n + 1)]);
    }
    Some(p)
}

#[test]
fn a_bundle_sends_what_came_back_again() {
    let Some(p) = reverting("bundle-revert") else { return };
    for (n, revs) in [["main", "^c3"], ["main", "^c4"], ["c5", "^c2"], ["c4", "^c3"]].iter().enumerate() {
        let file = format!("../{n}.bundle");
        p.same("src", &["bundle", "create", "-q", &file, revs[0], revs[1]]);
        let sum = format!("alias.sum=!cksum {file}");
        p.same("src", &["-c", &sum, "sum"]);
    }
}

#[test]
fn a_fetch_receives_what_came_back_again() {
    let Some(p) = reverting("fetch-revert") else { return };
    p.setup("", &["init", "-q", "dst"]);
    p.setup("dst", &["fetch", "-q", "../src", "c3:refs/heads/x"]);
    p.same_unordered("dst", &["-c", "fetch.unpackLimit=1", "fetch", "-q", "../src", "main:refs/heads/y"]);
    p.same_repository("dst");
    p.same("dst", &["count-objects", "-v"]);
}

#[test]
fn a_push_sends_what_came_back_again() {
    let Some(p) = reverting("push-revert") else { return };
    p.setup("", &["init", "-q", "--bare", "dst.git"]);
    p.setup("dst.git", &["config", "receive.unpackLimit", "1"]);
    p.setup("src", &["push", "-q", "../dst.git", "c3:refs/heads/main"]);
    p.same_unordered("src", &["push", "-q", "../dst.git", "main:main"]);
    p.same_repository("dst.git");
    p.same("dst.git", &["-c", "alias.names=!ls objects/pack", "names"]);
}

/// `append_negative_object()` (send-pack.c:45-57): a tip only the remote has excludes nothing.
#[test]
fn a_push_passes_over_tips_it_does_not_have() {
    let Some(p) = reverting("push-unknown-tip") else { return };
    p.setup("", &["clone", "-q", "--bare", "--branch=c3", "src", "dst.git"]);
    p.setup("", &["clone", "-q", "src", "other"]);
    p.commit("other", "elsewhere", "elsewhere\n");
    p.setup("other", &["push", "-q", "../dst.git", "HEAD:refs/heads/elsewhere"]);
    p.commit("src", "here", "here\n");
    assert_eq!(p.same_unordered("src", &["push", "../dst.git", "main:refs/heads/new"]).code, 0);
    // And from a history with nothing in common.
    p.setup("", &["init", "-q", "apart"]);
    p.commit("apart", "a", "a\n");
    assert_eq!(p.same_unordered("apart", &["push", "../dst.git", "main:refs/heads/apart"]).code, 0);
    p.same_repository("dst.git");
}
