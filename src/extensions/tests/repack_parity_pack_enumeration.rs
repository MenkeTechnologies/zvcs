//! The packs `repack` writes through `pack-objects --stdin-packs` and `--cruft`
//! children, byte for byte: `--geometric` (builtin/repack.c:532-588),
//! `--cruft` with `--combine-cruft-below-size` and `--expire-to`
//! (repack-cruft.c:7-98), `--filter` (repack-filtered.c:12-58) and the promisor
//! packs' own geometry (repack-promisor.c:112-140).
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::{count, World};

#[test]
fn geometric_rolls_packs_up_in_pack_order() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "geometric", "");
    for args in ["--geometric=2", "--geometric=5 --write-midx", "--geometric=2 --write-midx -b"] {
        let out = w.same(&format!("\"$GIT\" repack -q -d {args}"));
        assert_eq!(out.0, 0, "{}", out.2);
        assert!(count(&out, ".pack") < 8, "nothing was rolled up");
    }
    w.same("\"$GIT\" -c repack.midxMustContainCruft=false repack -q -d --geometric=3 --write-midx");
    w.same("p=$(ls .git/objects/pack/*.pack | head -1); touch ${p%.pack}.keep; \"$GIT\" repack -q -d --geometric=4");
}

#[test]
fn promisor_packs_have_a_geometry_of_their_own() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let extra = "\"$GIT\" config remote.origin.url /nonexistent; \"$GIT\" config remote.origin.promisor true\n\
                 for p in $(ls .git/objects/pack/*.pack | head -4); do : > ${p%.pack}.promisor; done";
    let w = World::new(stock, "promisor", extra);
    let out = w.same("\"$GIT\" repack -q -d --geometric=3");
    assert_eq!(out.0, 0, "{}", out.2);
    assert!(count(&out, ".promisor") < 4, "no promisor pack was rolled up");
}

#[test]
fn cruft_packs_are_written_combined_and_expired_alike() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(
        stock,
        "cruft",
        "\"$GIT\" repack -q --cruft -d\necho lost | \"$GIT\" hash-object -w --stdin >/dev/null\n\
         find .git/objects/?? -type f -exec touch -t 202007010000 {} +",
    );
    for args in [
        "",
        "--combine-cruft-below-size=10",
        "--combine-cruft-below-size=1g",
        "--cruft-expiration=2020-06-15",
        "--cruft-expiration=2020-06-15 --expire-to=.git/objects/limbo",
        "--write-midx -b",
    ] {
        let out = w.same(&format!("\"$GIT\" repack -q --cruft -d {args}"));
        assert_eq!(out.0, 0, "{args}: {}", out.2);
    }
}

#[test]
fn filtered_objects_go_to_a_pack_of_their_own() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "filter", "");
    for args in ["--filter=blob:none", "--filter=blob:limit=100 --write-midx", "--filter=tree:1"] {
        let out = w.same(&format!("\"$GIT\" repack -q -a -d {args}"));
        assert_eq!((out.0, count(&out, ".pack")), (0, 2), "{args}: {}", out.2);
    }
}
