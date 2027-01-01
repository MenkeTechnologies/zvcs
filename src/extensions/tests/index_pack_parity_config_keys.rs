//! `index-pack` reads `pack.indexVersion` and `pack.threads`.
//!
//! `git_index_pack_config()` (builtin/index-pack.c:1665-1698) runs ahead of the
//! options: the version is the index's unless `--index-version` overrides it, and
//! one above 2 or a negative thread count dies. zvcs wrote a version 2 index
//! whatever the key said and accepted `pack.indexVersion=9`.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

#[test]
fn the_configured_version_is_written_and_checked() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "index-pack-config", "");
    let pick = "set -- .git/objects/pack/*.pack; cp $1 .git/objects/x.pack; ";
    for version in ["0", "1", "2"] {
        let out = w.same(&format!("{pick} \"$GIT\" -c pack.indexVersion={version} index-pack .git/objects/x.pack"));
        let index = &out.3["x.idx"].1;
        assert_eq!(index.starts_with(b"\xfftOc"), version == "2", "version {version}");
    }
    w.same(&format!("{pick} \"$GIT\" -c pack.indexVersion=1 index-pack --index-version=2 .git/objects/x.pack"));
    w.same(&format!("{pick} rm -f .git/objects/pack/*; \"$GIT\" -c pack.indexVersion=1 -c pack.writeReverseIndex=false index-pack --stdin < .git/objects/x.pack"));
    for bad in ["pack.indexVersion=9", "pack.indexVersion=-1", "pack.indexVersion=x", "pack.threads=-2"] {
        let out = w.same(&format!("{pick} \"$GIT\" -c {bad} index-pack .git/objects/x.pack"));
        assert_eq!(out.0, 128, "{bad}");
        assert!(!out.3.contains_key("x.idx"), "{bad}");
    }
}
