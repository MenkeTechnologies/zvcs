//! Which `--filter` specs `upload-pack` serves, and what `uploadpackfilter.*` refuses.
//!
//! Without configuration git runs every spec that parses, `tree:<n>` at any depth, `sparse:oid=`
//! and `combine:` included (upload-pack.c:150-152, :1006-1041). zvcs answered `filter 'tree' not
//! supported` for a depth above zero, and the same for `sparse:oid` and `combine`.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use std::io::Write;
use std::process::{Command, Stdio};

use transport_pair::Pair;

/// `src` with files three directories deep, a sparse pattern file and filters allowed.
fn fixture(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    p.make_dir("src/one/two");
    p.commit("src", "top", "top\n");
    p.commit("src", "one/mid", "mid\n");
    p.commit("src", "one/two/deep", "deep\n");
    p.commit("src", "patterns", "/one/mid\n");
    p.setup("src", &["tag", "-a", "-m", "v1", "v1"]);
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    Some(p)
}

/// Clone `src` with `filter` on both sides and require the same outcome and the same objects.
fn clone(p: &Pair, version: &str, filter: &str, to: &str) -> i32 {
    let (version, filter) = (format!("protocol.version={version}"), format!("--filter={filter}"));
    let ran = p.same_unordered("", &["-c", &version, "clone", "-q", "--no-checkout", &filter, "file://ROOT/src", to]);
    if ran.code == 0 {
        p.same_repository(to);
    }
    ran.code
}

#[test]
fn every_filter_is_served_by_default() {
    let Some(p) = fixture("upload-pack-filter-served") else { return };
    for version in ["0", "2"] {
        for (n, filter) in [
            "blob:none",
            "blob:limit=4",
            "tree:0",
            "tree:1",
            "tree:2",
            "tree:3",
            "object:type=commit",
            "sparse:oid=main:patterns",
            "combine:tree:2+blob:limit=4",
            "combine:sparse:oid=main:patterns+tree:3",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(clone(&p, version, filter, &format!("v{version}-{n}")), 0, "{filter}");
        }
    }
}

#[test]
fn a_filter_the_configuration_bans_is_refused() {
    let Some(p) = fixture("upload-pack-filter-banned") else { return };
    // Each step adds to the configuration of the one before it.
    for (step, (key, value, filter, served)) in [
        ("uploadpackfilter.allow", "false", "blob:none", false),
        ("uploadpackfilter.combine.allow", "true", "combine:blob:none+tree:1", false),
        ("uploadpackfilter.blob:none.allow", "true", "combine:blob:none+tree:1", false),
        ("uploadpackfilter.tree.maxDepth", "1", "combine:blob:none+tree:1", true),
        ("uploadpackfilter.tree.maxDepth", "1", "tree:2", false),
        ("uploadpackfilter.tree.allow", "false", "tree:0", false),
        ("uploadpackfilter.sparse:oid.allow", "true", "sparse:oid=main:patterns", true),
    ]
    .into_iter()
    .enumerate()
    {
        p.setup("src", &["config", key, value]);
        for version in ["0", "2"] {
            let code = clone(&p, version, filter, &format!("s{step}-v{version}"));
            assert_eq!(code == 0, served, "{filter} after {key}={value}, protocol {version}");
        }
    }
}

/// A spec that does not parse ends the server without an `ERR` line, unlike a banned one
/// (upload-pack.c:1616-1618). The clients refuse such a spec themselves, so the request is fed.
#[test]
fn a_malformed_filter_is_not_reported_to_the_client() {
    let Some(p) = fixture("upload-pack-filter-malformed") else { return };
    p.setup("src", &["config", "uploadpackfilter.blob:none.allow", "false"]);
    let tip = p.same("src", &["rev-parse", "HEAD"]).out;
    let stock = stock_git::stock_git().unwrap();
    for filter in ["nonsense", "tree:x", "auto", "combine:", "combine:tree:x", "sparse:path=x", "blob:none"] {
        let line = |text: String| format!("{:04x}{text}", text.len() + 4);
        let request = [
            line("command=fetch".into()),
            "0001".into(),
            line(format!("want {}", tip.trim())),
            line(format!("filter {filter}")),
            line("done".into()),
            "0000".into(),
        ]
        .concat();
        let [want, got] = [(stock, "g"), (env!("CARGO_BIN_EXE_git"), "z")].map(|(bin, side)| {
            let mut child = Command::new(bin)
                .args(["upload-pack", "--stateless-rpc", "src"])
                .current_dir(p.side(side))
                .env("GIT_PROTOCOL", "version=2")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("LC_ALL", "C")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(request.as_bytes()).unwrap();
            let out = child.wait_with_output().unwrap();
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            (out.status.code(), text(&out.stdout), text(&out.stderr))
        });
        assert_eq!(got, want, "left is zvcs, right is stock: {filter}");
        assert_eq!((want.0, want.1.contains("ERR ")), (Some(128), filter == "blob:none"), "{filter}: {want:?}");
    }
}
