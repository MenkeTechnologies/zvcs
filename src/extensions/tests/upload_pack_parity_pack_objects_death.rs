//! `upload-pack` when its `pack-objects` fails.
//!
//! The child's `fatal:` travels on band 2, `upload-pack` reports the child on its
//! own stderr, and the client is told on band 3 before the server dies
//! (upload-pack.c:299-341, :466-484). zvcs dropped the connection instead.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

/// `partial` lacks a blob its own remote no longer has.
fn fixture(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "src"]);
    p.commit("src", "f", "one\n");
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    p.setup("", &["clone", "-q", "--no-checkout", "--filter=blob:none", "file://ROOT/src", "partial"]);
    p.setup("partial", &["config", "remote.origin.url", "ROOT/gone"]);
    Some(p)
}

#[test]
fn the_client_is_told_that_the_pack_could_not_be_made() {
    for version in ["protocol.version=0", "protocol.version=2"] {
        let Some(p) = fixture("upload-pack-death") else { return };
        p.setup("", &["init", "-q", "work"]);
        let (stock, zvcs) = p.both("work", &["-c", version, "fetch", "../partial", "HEAD"]);
        assert_eq!((zvcs.code, &zvcs.out), (stock.code, &stock.out));
        for line in [
            "error: git upload-pack: git-pack-objects died with error.",
            "fatal: git upload-pack: aborting due to possible repository corruption on the remote side.",
            "remote: aborting due to possible repository corruption on the remote side.",
            "from promisor remote",
        ] {
            assert!(stock.err.contains(line), "stock lacks {line:?}: {}", stock.err);
            assert!(zvcs.err.contains(line), "zvcs lacks {line:?}: {}", zvcs.err);
        }
    }
}
