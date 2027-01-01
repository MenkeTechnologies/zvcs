//! The transports `transport_get()` chooses ahead of its own (transport.c:1247-1264): a bundle
//! file, and a remote helper's `<helper>::<address>`.
//!
//! zvcs took a bundle for a broken gitfile and `ext::` for an ssh host called `ext`.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

fn source(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    for n in ["one\n", "two\n", "three\n"] {
        p.commit("src", "f", n);
    }
    p.setup("src", &["tag", "-a", "-m", "t", "v1"]);
    p.setup("src", &["branch", "topic", "HEAD~1"]);
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    p.setup("src", &["bundle", "create", "-q", "../all.bundle", "--all"]);
    p.setup("src", &["bundle", "create", "-q", "../part.bundle", "main", "^main~1"]);
    p.setup("", &["init", "-q", "dst"]);
    Some(p)
}

fn same_fetch(p: &Pair, args: &[&str]) -> i32 {
    let ran = p.same("dst", args);
    p.same_repository("dst");
    p.same("dst", &["-c", "alias.head=!cat .git/FETCH_HEAD", "head"]);
    p.same("dst", &["-c", "alias.names=!ls .git/objects/pack", "names"]);
    ran.code
}

#[test]
fn ls_remote_lists_a_bundle() {
    let Some(p) = source("bundle-ls-remote") else { return };
    for args in [
        &["ls-remote", "../all.bundle"][..],
        &["ls-remote", "--heads", "../all.bundle"],
        &["ls-remote", "--symref", "../all.bundle", "main"],
        &["ls-remote", "../part.bundle"],
    ] {
        assert_eq!(p.same("dst", args).code, 0, "{args:?}");
    }
    // Outside a repository too, where a relative path starts at the current directory.
    p.same("", &["ls-remote", "all.bundle"]);
}

#[test]
fn fetch_takes_refs_and_pack_from_a_bundle() {
    for (n, refs) in [&[][..], &["main:x", "topic:y"], &["--tags"], &["nosuch"]].iter().enumerate() {
        let Some(p) = source(&format!("bundle-fetch-{n}")) else { return };
        let args: Vec<&str> = match refs.first() {
            Some(&"--tags") => vec!["fetch", "--tags", "../all.bundle"],
            _ => ["fetch", "../all.bundle"].iter().chain(*refs).copied().collect(),
        };
        same_fetch(&p, &args);
        // Nothing is left to fetch the second time.
        same_fetch(&p, &args);
    }
}

#[test]
fn a_configured_remote_may_be_a_bundle() {
    let Some(p) = source("bundle-remote") else { return };
    p.setup("dst", &["remote", "add", "origin", "../all.bundle"]);
    assert_eq!(same_fetch(&p, &["fetch", "origin"]), 0);
}

#[test]
fn a_bundle_with_missing_prerequisites_is_refused() {
    let Some(p) = source("bundle-prereq") else { return };
    assert_eq!(same_fetch(&p, &["fetch", "../part.bundle", "main:x"]), 1);
    p.setup("dst", &["fetch", "-q", "../all.bundle", "topic:y"]);
    assert_eq!(same_fetch(&p, &["fetch", "../part.bundle", "main:x"]), 0);
}

#[test]
fn ext_runs_its_command() {
    let Some(p) = source("ext-url") else { return };
    p.link_git("git");
    let url = "ext::ROOT/git upload-pack ROOT/src";
    let allow = ["-c", "protocol.ext.allow=always"];
    let with = |args: &[&'static str]| -> Vec<&'static str> { allow.iter().chain(args).copied().collect() };
    assert_eq!(p.same("dst", &with(&["ls-remote", url])).code, 0);
    assert_eq!(same_fetch(&p, &with(&["fetch", url, "main:x"])), 0);
    // Refused unless it is allowed, and by its own name.
    p.same("dst", &["ls-remote", url]);
    p.same("dst", &["fetch", url]);
    p.same("dst", &with(&["ls-remote", "ext::false"]));
}

#[test]
fn clone_and_push_go_through_a_helper_too() {
    let Some(p) = source("ext-clone") else { return };
    p.link_git("git");
    p.setup("", &["config", "-f", "dst/.git/config", "protocol.ext.allow", "always"]);
    for (n, option) in ["--no-tags", "--bare", "--depth=1", "--no-single-branch"].into_iter().enumerate() {
        let out = format!("out{n}");
        let args = ["-c", "protocol.ext.allow=always", "clone", "-q", option, "ext::ROOT/git %s ROOT/src", &out];
        assert_eq!(p.same("", &args).code, 0, "{option}");
        p.same_repository(&out);
    }
    p.commit("dst", "g", "new\n");
    let push = ["push", "ext::ROOT/git %s ROOT/src", "main:pushed"];
    assert_eq!(p.same_unordered("dst", &push).code, 0);
    p.same_repository("src");
    p.same_unordered("dst", &["push", "ext::false", "main"]);
}

/// A fetch into `FETCH_HEAD` alone updates no ref, and its pack is unlocked all the same.
#[test]
fn a_kept_pack_is_left_without_its_lock() {
    let Some(p) = source("fetch-lock") else { return };
    assert_eq!(same_fetch(&p, &["-c", "fetch.unpackLimit=1", "fetch", "../src", "main"]), 0);
}

#[test]
fn a_helper_nobody_has_is_named() {
    let Some(p) = source("no-helper") else { return };
    p.same("dst", &["ls-remote", "nosuchhelper::address"]);
    p.same("dst", &["fetch", "nosuchhelper::address"]);
    p.same("src", &["push", "nosuchhelper::address", "main"]);
    p.same("", &["clone", "nosuchhelper::address", "out"]);
}
