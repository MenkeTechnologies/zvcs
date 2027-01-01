//! `gc` whose `repack` child prints its own `fatal:` and exits 128. The `gc`
//! stops there with `error: failed to run (null)` and 128
//! (odb/source-files.c, builtin/gc.c:725-726): the `prune` and the commit-graph
//! after it do not run, so the objects the failed repack left loose stay.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

#[test]
fn a_repack_that_exits_nonzero_stops_gc_before_prune() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "gc-repack", "");
    // The child leaves its randomly named temporary files behind; take them away.
    let out = w.same(
        "\"$GIT\" -c gc.repackFilter=blob:none -c gc.repackFilterTo=missing/pack gc -q --prune=now 2>err; code=$?; \
         tail -1 err; find .git/objects/pack -name 'tmp_*' -exec rm -f {} +; \
         find .git/objects/?? -type f | wc -l; ls .git/objects/info; exit $code",
    );
    assert_eq!(out.0, 128);
    assert!(out.1.starts_with("error: failed to run (null)"), "{}", out.1);
}
