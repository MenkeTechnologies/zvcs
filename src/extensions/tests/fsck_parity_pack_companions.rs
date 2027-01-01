//! `fsck` checks the `.rev` and `.bitmap` files beside each pack.
//!
//! `odb_source_packed_fsck()` (odb/source-packed.c:984-1003) runs
//! `verify_reverse_indices()` and `verify_bitmap_files()` with or without `--full`,
//! and a failure of either is `ERROR_OBJECT`, 1 (builtin/fsck.c:934-935).
//! zvcs never opened either file and exited 0 over a damaged one.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

/// `patch <file> <offset> <octal bytes>`, and the one big pack every case damages.
const SETUP: &str = "patch() { chmod u+w $1; printf \"$3\" | dd of=$1 bs=1 seek=$2 conv=notrunc 2>/dev/null; }; \
    size() { wc -c < $1 | tr -d ' '; }; p=$(ls .git/objects/pack/*.pack); p=${p%.pack}; ";

fn world(tag: &str) -> Option<World> {
    let stock = stock_git::stock_git_at_least((2, 56, 0))?;
    Some(World::new(stock, tag, "\"$GIT\" repack -q -a -d -b"))
}

#[test]
fn a_damaged_reverse_index_is_reported() {
    let Some(w) = world("fsck-rev") else { return };
    for damage in [
        "patch $p.rev 0 X",
        "patch $p.rev 7 '\\002'",
        "patch $p.rev 11 '\\007'",
        "patch $p.rev 15 '\\377'",
        "patch $p.rev $(($(size $p.rev) - 3)) '\\001\\002'",
        "chmod u+w $p.rev; printf x >> $p.rev",
        "chmod u+w $p.rev; printf RIDX > $p.rev",
    ] {
        for args in ["", "--no-full", "--connectivity-only"] {
            let out = w.same(&format!("{SETUP} {damage}; \"$GIT\" fsck {args}"));
            assert_eq!(out.0, i32::from(args != "--connectivity-only"), "{damage} {args}");
        }
    }
    assert_eq!(w.same(&format!("{SETUP} rm -f $p.rev; \"$GIT\" fsck")).0, 0);
}

#[test]
fn a_damaged_bitmap_is_reported() {
    let Some(w) = world("fsck-bitmap") else { return };
    let out = w.same(&format!("{SETUP} patch $p.bitmap 40 '\\252\\125'; \"$GIT\" fsck"));
    assert_eq!(out.0, 1);
    let out = w.same(&format!("{SETUP} patch $p.bitmap 40 '\\252\\125'; \"$GIT\" fsck --no-full"));
    assert_eq!(out.0, 1);
    // Without the pack's own bitmap, whose name hashes the new one would copy.
    let out = w.same(
        "rm -f .git/objects/pack/*.bitmap; \"$GIT\" multi-pack-index write --bitmap; b=$(ls .git/objects/pack/multi-pack-index-*.bitmap); chmod u+w $b; \
         printf x >> $b; \"$GIT\" fsck",
    );
    assert_eq!(out.0, 1);
}

#[test]
fn a_symbolic_ref_to_a_missing_object_names_the_object() {
    let Some(w) = world("fsck-symref") else { return };
    let out = w.same(
        "mkdir -p .git/refs/remotes/o; echo 1234567890123456789012345678901234567890 > .git/refs/remotes/o/main; \
         \"$GIT\" symbolic-ref refs/remotes/o/HEAD refs/remotes/o/main; \"$GIT\" fsck",
    );
    assert!(out.2.contains("refs/remotes/o/HEAD: invalid sha1 pointer 1234567890123456789012345678901234567890"), "{}", out.2);
}
