//! `--receive-pack=<dir>/git-receive-pack` where that is a symbolic link to zvcs.
//!
//! `receive-pack` runs its connectivity check and its maintenance as `git`
//! children. On macOS the running executable is known by the link's path, so
//! zvcs started the link again, each child ran `receive-pack` on `rev-list`'s
//! arguments, and every push was refused with `missing necessary objects`.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

#[test]
fn the_children_of_a_linked_receive_pack_are_git() {
    let Some(p) = Pair::new("receive-pack-link") else { return };
    p.setup("", &["init", "-q", "src"]);
    p.commit("src", "f", "one\n");
    p.setup("", &["init", "-q", "--bare", "dst"]);
    p.make_dir("bin");
    p.link_git("bin/git-receive-pack");
    let ran = p.same("src", &["push", "--receive-pack=ROOT/bin/git-receive-pack", "../dst", "main"]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    p.same_repository("dst");
}
