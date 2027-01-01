//! `--filter=auto` (list-objects-filter-options.c:57-64, fetch-pack.c:1704-1721), and the second
//! pack a filtered fetch leaves (builtin/index-pack.c:1814-1884).
//!
//! zvcs refused `auto` as an invalid filter-spec, and never packed the local objects a promisor
//! pack links to.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

fn source(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    for n in 1..=6 {
        p.commit("src", "deep", &format!("deep {n}\n"));
    }
    p.setup("src", &["branch", "side", "HEAD~3"]);
    Some(p)
}

fn packs(p: &Pair, dir: &str) {
    p.same(dir, &["-c", "alias.names=!ls .git/objects/pack", "names"]);
}

#[test]
fn clone_records_auto_and_filters_nothing_by_itself() {
    let Some(p) = source("clone-auto") else { return };
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    for (n, args) in [
        &["clone", "-q", "--no-local", "--filter=auto", "src"][..],
        &["clone", "-q", "--filter=auto", "src"],
    ]
    .iter()
    .enumerate()
    {
        let out = format!("out{n}");
        let args: Vec<&str> = args.iter().copied().chain([out.as_str()]).collect();
        assert_eq!(p.same("", &args).code, 0);
        p.same_repository(&out);
        let config = p.same(&out, &["config", "--local", "--get-regexp", "^remote"]).out;
        assert!(config.contains("partialclonefilter auto"), "{config}");
        // The recorded filter is what the next fetch asks with.
        p.same_unordered(&out, &["fetch", "origin"]);
    }
}

/// `blob:limit=` alone: 2.56.0 stops with a `BUG()` on any other advertised filter
/// (list-objects-filter-options.c:326-343).
#[test]
fn auto_becomes_what_an_accepted_promisor_advertises() {
    let Some(p) = source("clone-auto-advertised") else { return };
    for (key, value) in [
        ("uploadpack.allowFilter", "true"),
        ("promisor.advertise", "true"),
        ("promisor.sendFields", "partialCloneFilter"),
        ("remote.lop.url", "file://ROOT/lop"),
        ("remote.lop.promisor", "true"),
        ("remote.lop.partialCloneFilter", "blob:limit=8"),
    ] {
        p.setup("src", &["config", key, value]);
    }
    p.setup("", &["clone", "-q", "--bare", "src", "lop"]);
    p.setup("lop", &["config", "uploadpack.allowFilter", "true"]);
    p.same_unordered(
        "",
        &[
            "clone", "-q", "--no-checkout", "--no-local", "--filter=auto",
            "-c", "promisor.acceptFromServer=All",
            "-c", "remote.lop.url=file://ROOT/lop",
            "-c", "remote.lop.promisor=true",
            "src", "out",
        ],
    );
    p.same_repository("out");
}

#[test]
fn a_command_without_promisors_to_ask_refuses_auto() {
    let Some(p) = source("auto-refused") else { return };
    p.same("src", &["rev-list", "--objects", "--filter=auto", "HEAD"]);
}

#[test]
fn a_filtered_fetch_packs_the_local_objects_it_links_to() {
    let Some(p) = source("promisor-links") else { return };
    p.setup("", &["clone", "-q", "--no-local", "--no-single-branch", "--depth=2", "src", "dst"]);
    assert_eq!(p.same_unordered("dst", &["fetch", "--filter=blob:none", "--deepen=1"]).code, 0);
    packs(&p, "dst");
    p.same_repository("dst");
    let Some(p) = source("promisor-links-new") else { return };
    p.setup("", &["clone", "-q", "--no-local", "src", "dst"]);
    p.commit("src", "other", "new\n");
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    assert_eq!(p.same_unordered("dst", &["fetch", "--filter=blob:none"]).code, 0);
    packs(&p, "dst");
    p.same_repository("dst");
}
