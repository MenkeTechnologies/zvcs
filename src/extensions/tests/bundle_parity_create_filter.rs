//! `bundle create --filter=<spec>` hands the filter to `pack-objects`
//! (bundle.c:`write_pack_data()`), which applies every kind of it while it walks
//! (list-objects-filter.c). zvcs applied `blob:*` and `object:type` to the
//! finished list, kept a blob of exactly the limit's size, and ignored
//! `tree:<depth>`, `sparse:oid=` and `combine:` without a word.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

#[test]
fn every_filter_decides_the_objects_in_the_bundle() {
    let Some(p) = Pair::new("bundle-filter") else { return };
    p.setup("", &["init", "-q", "src"]);
    p.commit("src", "small", "four\n");
    p.commit("src", "large", "a longer line than that\n");
    p.make_dir("src/d");
    p.commit("src", "d/deep", "deep\n");
    p.commit("src", "pattern", "small\n");
    for (n, filter) in [
        "blob:none",
        "blob:limit=5",
        "tree:0",
        "tree:1",
        "tree:2",
        "object:type=commit",
        "combine:blob:limit=6+tree:2",
        "sparse:oid=main:pattern",
    ]
    .into_iter()
    .enumerate()
    {
        let file = format!("../{n}.bundle");
        let repo = format!("{n}.git");
        let ran = p.same("src", &["bundle", "create", "-q", &file, &format!("--filter={filter}"), "main"]);
        assert_eq!(ran.code, 0, "{filter}: {}", ran.err);
        p.setup("", &["init", "-q", "--bare", &repo]);
        p.setup(&repo, &["bundle", "unbundle", &file]);
        p.same_repository(&repo);
    }
    let ran = p.same("src", &["bundle", "create", "-q", "../x.bundle", "--filter=sparse:oid=nope", "main"]);
    assert_ne!(ran.code, 0);
}
