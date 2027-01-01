//! `pack-objects --stdin-packs[=follow]` and `--cruft`: which objects go in, in
//! what order, and under what name hash.
//!
//! * `read_stdin_packs()` (builtin/pack-objects.c:4093-4153) adds the objects of
//!   the named packs newest pack first, each in pack order, and the walk after it
//!   only names them;
//! * `read_cruft_objects()` (:4321-4378) adds them with the newest mtime of any
//!   copy, read through a `.mtimes` file that has to load;
//! * `no_try_delta()` (:1549-1559) reads the `delta` attribute of the name, and
//!   `pack_name_hash_fn()` (:280-298) hashes it by `--name-hash-version`.
//!
//! All of it shows in the pack's bytes, which are compared with one thread.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::{count, World};

/// Every `.pack` name, `$1` the prefix of all but the last three.
const LISTS: &str = r#"
packs() { (cd .git/objects/pack && ls *.pack); }
mix() { packs | awk -v p="$1" 'NR > 5 { printf "%s", p } { print }'; }
"#;

#[test]
fn stdin_packs_adds_objects_in_pack_order() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "stdin-packs", "");
    for args in ["--stdin-packs", "--stdin-packs --unpacked", "--stdin-packs=follow", "--stdin-packs=follow --unpacked"] {
        for prefix in ["^", "!"] {
            if prefix == "!" && !args.contains("follow") {
                continue;
            }
            let out = w.same(&format!("{LISTS} mix '{prefix}' | \"$GIT\" pack-objects -q {args} .git/objects/pack/new"));
            assert_eq!((out.0, count(&out, ".pack")), (0, 9), "{out:?}", out = (out.0, &out.2));
        }
    }
    let out = w.same("echo pack-nope.pack | \"$GIT\" pack-objects -q --stdin-packs .git/objects/pack/new");
    assert_eq!(out.0, 128);
}

#[test]
fn cruft_packs_keep_the_newest_mtime_in_pack_order() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "cruft", "\"$GIT\" repack -q --cruft -d && touch -t 202101010000 .git/objects/pack/*");
    let list = "ls .git/objects/pack | grep 'pack$' | while read p; do \
                if test -f .git/objects/pack/${p%.pack}.mtimes; then echo -$p; else echo $p; fi; done";
    for args in ["--cruft", "--cruft --cruft-expiration=2020-01-01", "--cruft --cruft-expiration=2022-01-01"] {
        let out = w.same(&format!("{list} | \"$GIT\" pack-objects -q {args} .git/objects/pack/new"));
        assert_eq!(out.0, 0, "{}", out.2);
    }
    let broken = "f=$(ls .git/objects/pack/*.mtimes); chmod u+w $f; printf x | dd of=$f bs=1 conv=notrunc 2>/dev/null;";
    let out = w.same(&format!("{broken} {list} | \"$GIT\" pack-objects -q --cruft .git/objects/pack/new"));
    assert_eq!(out.0, 128);
}

#[test]
fn the_delta_attribute_and_the_hash_version_reach_the_search() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "delta-attr", "");
    let all = "pack-objects -q --all --no-reuse-delta .git/objects/pack/new </dev/null";
    let plain = w.same(&format!("\"$GIT\" {all}"));
    let hashed = w.same(&format!("\"$GIT\" pack-objects -q --all --no-reuse-delta --name-hash-version=2 --window=2 .git/objects/pack/new </dev/null"));
    let unset = w.same(&format!("echo 'src/*.c -delta' > .git/info/attributes; \"$GIT\" {all}"));
    let size = |o: &object_store::Outcome| {
        o.3.iter().filter(|(n, _)| n.starts_with("pack/new-") && n.ends_with(".pack")).map(|(_, f)| f.1.len()).sum::<usize>()
    };
    assert!(size(&unset) > size(&plain), "the attribute changes nothing here");
    assert_eq!((plain.0, hashed.0, unset.0), (0, 0, 0));
}
