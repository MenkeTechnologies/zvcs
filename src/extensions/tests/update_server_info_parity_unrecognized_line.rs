//! `read_pack_info_file()` (server-info.c:223-260) over an old
//! `objects/info/packs` with a line it does not know: an `error:`, and the rest
//! of the file still counts.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

#[test]
fn an_unknown_line_is_reported_and_the_order_kept() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "info-packs", "");
    let listed = "(cd .git/objects/pack && ls *.pack | sort -r | awk '{ print \"P \" $0 }')";
    let out = w.same(&format!(
        "(echo 'X junk'; {listed}) > .git/objects/info/packs; \"$GIT\" update-server-info; cat .git/objects/info/packs"
    ));
    assert_eq!((out.0, out.2.as_str()), (0, "error: unrecognized: X junk\n"));
}
