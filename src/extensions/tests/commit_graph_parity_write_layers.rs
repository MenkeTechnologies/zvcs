//! `commit-graph write` over layers, locks, alternates and damage.
//!
//! `write_commit_graph()` (commit-graph.c:2558-2743) takes the graph of the first
//! object source that has one, holds `commit-graph.lock` or
//! `commit-graph-chain.lock` before it writes, dies on a commit or tree it cannot
//! read, and unlinks a dropped layer only once it is older than `--expire-time`.
//! zvcs ignored a held lock, an alternate's chain and `--expire-time`, and exited 0
//! with filters for commits whose tree was missing.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

/// Three layers, the newest commit in none of them.
const CHAIN: &str = "for r in HEAD~5 HEAD~3 HEAD~1; do \"$GIT\" rev-parse $r | \
    \"$GIT\" commit-graph write --stdin-commits --split=no-merge $ARGS || exit 1; done; ";

#[test]
fn a_held_lock_refuses_the_write() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "graph-lock", "");
    let single = w.same("mkdir -p .git/objects/info; : > .git/objects/info/commit-graph.lock; \"$GIT\" commit-graph write --reachable");
    assert_eq!(single.0, 128);
    let split = w.same(
        "mkdir -p .git/objects/info/commit-graphs; : > .git/objects/info/commit-graphs/commit-graph-chain.lock; \
         \"$GIT\" commit-graph write --reachable --split",
    );
    assert_eq!(split.0, 128);
}

#[test]
fn layers_merge_expire_and_keep_their_generation_data() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "graph-layers", "");
    // Merged layers dropped at once, and kept by an expiry they are not older than.
    let gone = w.same(&format!("{CHAIN} \"$GIT\" commit-graph write --reachable --split --size-multiple=90"));
    let kept = w.same(&format!(
        "{CHAIN} \"$GIT\" commit-graph write --reachable --split --size-multiple=90 --expire-time=2001-01-01"
    ));
    assert!(object_store::count(&kept, ".graph") > object_store::count(&gone, ".graph"));
    w.same(&format!("ARGS=--changed-paths; {CHAIN} \"$GIT\" commit-graph write --reachable --split --max-commits=1"));
    w.same(&format!("{CHAIN} \"$GIT\" commit-graph write --reachable --split=replace; \"$GIT\" commit-graph verify"));
    // A base without corrected dates keeps them out of the layers above it.
    w.same(
        "\"$GIT\" rev-parse HEAD~3 | \"$GIT\" -c commitGraph.generationVersion=1 commit-graph write --stdin-commits --split; \
         \"$GIT\" commit-graph write --reachable --split=no-merge; \"$GIT\" commit-graph verify",
    );
}

#[test]
fn an_alternates_graph_is_the_base() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "graph-alternate", "");
    // The borrower is the directory below `.git/objects`, so its store is compared too.
    let borrow = "export GIT_COMMITTER_DATE='1700009000 +0000'; o=$PWD/.git/objects; \"$GIT\" init -q -b main .git/objects/borrower; h=$(\"$GIT\" rev-parse HEAD); \
         cd .git/objects/borrower; echo \"$o\" > .git/objects/info/alternates; \"$GIT\" update-ref refs/heads/main $h; \
         GIT_AUTHOR_DATE='1700009000 +0000' \"$GIT\" commit -q --allow-empty -m own; ";
    let chain = w.same(&format!("{CHAIN} {borrow} \"$GIT\" commit-graph write --reachable --split; cat .git/objects/info/commit-graphs/commit-graph-chain"));
    assert_eq!(chain.1.lines().count(), 4, "{}", chain.1);
    w.same(&format!("\"$GIT\" commit-graph write --reachable; {borrow} \"$GIT\" commit-graph write --reachable --split; \"$GIT\" commit-graph verify"));
}

#[test]
fn a_bounded_run_computes_the_filters_an_earlier_one_left_out() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "graph-filters", "");
    w.same(
        "for n in 2 0 1 3; do \"$GIT\" commit-graph write --reachable --changed-paths --max-new-filters=$n; \
         cp .git/objects/info/commit-graph .git/objects/info/after-$n; done",
    );
    w.same(
        "for v in 1 2; do \"$GIT\" -c commitGraph.changedPathsVersion=$v commit-graph write --reachable --changed-paths; \
         cp .git/objects/info/commit-graph .git/objects/info/version-$v; done",
    );
}

#[test]
fn an_object_that_cannot_be_read_stops_the_write() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    // Every object loose, so that one can be taken away.
    let w = World::new(
        stock,
        "graph-missing",
        "mkdir packs; mv .git/objects/pack/* packs; for p in packs/*.pack; do \"$GIT\" unpack-objects -q < $p; done; rm -rf packs",
    );
    let path = "path() { echo \".git/objects/$(echo $1 | cut -c1-2)/$(echo $1 | cut -c3-)\"; }; ";
    for (args, spec) in [("--changed-paths", "HEAD~2^{tree}"), ("", "HEAD~2"), ("--split", "HEAD~2"), ("--changed-paths", "HEAD~2:src")] {
        let out = w.same(&format!(
            "{path} f=$(path $(\"$GIT\" rev-parse '{spec}')); rm -f $f; \"$GIT\" commit-graph write --reachable {args}"
        ));
        assert_eq!(out.0, 128, "{spec}");
    }
    // The graph knows the commit, the object database does not.
    let out = w.same(&format!(
        "{path} \"$GIT\" commit-graph write --reachable; f=$(path $(\"$GIT\" rev-parse HEAD~2)); rm -f $f; \"$GIT\" commit-graph write --reachable"
    ));
    assert_eq!(out.0, 128);
    w.same(&format!(
        "{path} f=$(path $(\"$GIT\" rev-parse HEAD~2)); chmod u+w $f; : > $f; \"$GIT\" commit-graph write --reachable"
    ));
}
