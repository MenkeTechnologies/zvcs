//! What an existing multi-pack-index does to `write`, `expire` and `repack`.
//!
//! `write_midx_internal()` (midx-write.c:1254-1849) loads it first, with every
//! complaint the loader has, carries its packs and entries forward when its
//! checksum holds, and takes the new one through `multi-pack-index.lock`.
//! `midx_repack()` (:2089-2181) hands the objects to a `pack-objects` child.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

const MIDX: &str = ".git/objects/pack/multi-pack-index";
const WRITTEN: &str = "\"$GIT\" multi-pack-index write";

#[test]
fn a_damaged_midx_is_diagnosed_before_it_is_replaced() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "midx-damage", WRITTEN);
    // Offset and byte: signature, version, hash version, pack count, chunk id,
    // and the last byte of the trailer.
    let size = format!("$(($(wc -c < {MIDX}) - 1))");
    let code = |at: &str, octal: &str, verb: &str| {
        let out = w.same(&format!(
            "chmod u+w {MIDX}; printf '\\{octal}' | dd of={MIDX} bs=1 seek={at} conv=notrunc 2>/dev/null; \"$GIT\" multi-pack-index {verb}"
        ));
        assert!(!out.2.is_empty(), "{at} {octal} {verb}: nothing was said");
        out.0
    };
    for verb in ["write", "repack", "expire"] {
        assert_eq!(code("0", "001", verb), 128);
        assert_eq!(code("4", "007", verb), 128);
        assert_eq!(code("5", "002", verb), 0);
        assert_eq!(code("8", "001", verb), 128);
        assert_eq!(code("12", "000", verb) & 127, 0);
    }
    assert_eq!(code(&size, "377", "write"), 0);
    for bytes in [8, 100] {
        w.same(&format!("head -c {bytes} {MIDX} > m; chmod u+w {MIDX}; cat m > {MIDX}; \"$GIT\" multi-pack-index write"));
    }
}

#[test]
fn packs_the_midx_names_need_their_pack_but_not_their_index() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "midx-missing", WRITTEN);
    let first = "$(ls .git/objects/pack/*.EXT | head -1)";
    let out = w.same(&format!("rm -f {}; \"$GIT\" multi-pack-index write", first.replace("EXT", "idx")));
    assert_eq!(out.0, 0, "{}", out.2);
    let out = w.same(&format!("rm -f {}; \"$GIT\" multi-pack-index write", first.replace("EXT", "pack")));
    assert_eq!(out.0, 255);
}

#[test]
fn a_held_lock_stops_the_write() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "midx-lock", "");
    let out = w.same(&format!(": > {MIDX}.lock; \"$GIT\" multi-pack-index write"));
    assert_eq!(out.0, 128);
    assert!(out.2.contains("Another git process"), "{}", out.2);
}

#[test]
fn the_preferred_pack_wins_a_duplicate_without_a_bitmap() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "midx-preferred", "");
    // An unknown name is only worth a warning when there is something to write.
    w.same("\"$GIT\" multi-pack-index write --preferred-pack=nope; \"$GIT\" multi-pack-index write --preferred-pack=nope");
    for n in 1..=8 {
        let pick = format!("$(cd .git/objects/pack && ls *.pack | head -{n} | tail -1)");
        let out = w.same(&format!("\"$GIT\" multi-pack-index write --preferred-pack={pick}"));
        assert_eq!(out.0, 0, "{}", out.2);
        // Entries of the first MIDX outlive a later write that adds a pack.
        w.same(&format!(
            "\"$GIT\" multi-pack-index write --preferred-pack={pick}; \
             \"$GIT\" rev-parse HEAD~2 HEAD | \"$GIT\" pack-objects -q .git/objects/pack/pack; \
             touch -t 202201010000 $(ls -t .git/objects/pack/*.pack | head -1); \"$GIT\" multi-pack-index write"
        ));
    }
}

#[test]
fn repack_writes_what_its_pack_objects_child_writes() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "midx-repack", WRITTEN);
    for args in ["", "--batch-size=1k", "--batch-size=2k", "--batch-size=3000", "--batch-size=1k --progress"] {
        let out = w.same(&format!("\"$GIT\" multi-pack-index repack {args} && \"$GIT\" multi-pack-index expire"));
        assert_eq!(out.0, 0, "{}", out.2);
    }
}
