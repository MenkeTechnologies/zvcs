//! A push from a shallow repository tells the other side where its history ends.
//!
//! `send_pack()` writes one `shallow <oid>` line per boundary ahead of the
//! commands (send-pack.c:261-274, :647-648), and `receive-pack` takes the roots
//! the new refs need into its own `shallow` file. zvcs sent none, so the
//! receiver found the pack incomplete and refused it.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

#[test]
fn a_push_from_a_shallow_clone_moves_the_boundary() {
    let Some(p) = Pair::new("push-shallow-client") else { return };
    p.setup("", &["init", "-q", "src"]);
    for n in ["one\n", "two\n", "three\n"] {
        p.commit("src", "f", n);
    }
    p.setup("", &["clone", "-q", "--depth", "2", "file://ROOT/src", "shallow"]);
    p.setup("", &["init", "-q", "--bare", "dst"]);
    p.setup("dst", &["config", "receive.shallowUpdate", "true"]);
    let ran = p.same("shallow", &["push", "../dst", "main"]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    let [stock, zvcs] = p.files("dst/shallow");
    assert!(stock.is_some());
    assert_eq!(zvcs, stock);
    p.same_repository("dst");
    // Without `receive.shallowUpdate` the same push is refused by name.
    p.setup("", &["init", "-q", "--bare", "strict"]);
    let ran = p.same("shallow", &["push", "../strict", "main"]);
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("shallow update not allowed"), "{}", ran.err);
}
