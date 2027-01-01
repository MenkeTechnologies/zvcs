//! What ends a clone over a transport: the checks `fetch-pack` makes of the pack,
//! and the refusals on either side.
//!
//! * `fetch.fsckObjects`/`transfer.fsckObjects` make `index-pack` check every
//!   object (fetch-pack.c:1054-1064). zvcs checked them in `fetch` alone and
//!   cloned a malformed commit.
//! * An `ERR` line is `fatal: remote error: …` (pkt-line.c:456-458).
//! * `clone.rejectShallow` and `--reject-shallow` are
//!   `fatal: source repository is shallow, reject to clone.` (fetch-pack.c:1260, :1602).

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

/// `bad` holds a commit whose author date is zero-padded.
fn malformed(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    p.setup("", &["init", "-q", "bad"]);
    p.commit("bad", "f", "one\n");
    p.write(
        "bad/raw",
        "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor A <a@example.com> 01700000000 +0000\n\
         committer A <a@example.com> 1700000000 +0000\n\nm\n",
    );
    p.setup("bad", &["hash-object", "-w", "-t", "tree", "/dev/null"]);
    p.setup("bad", &["hash-object", "-w", "-t", "commit", "--literally", "raw"]);
    let id = p.same("bad", &["hash-object", "-t", "commit", "--literally", "raw"]).out;
    p.setup("bad", &["update-ref", "refs/heads/main", id.trim()]);
    Some(p)
}

#[test]
fn a_malformed_commit_ends_the_clone_when_objects_are_checked() {
    let Some(p) = malformed("clone-fsck") else { return };
    for key in ["fetch.fsckObjects=true", "transfer.fsckObjects=true"] {
        let ran = p.same("", &["-c", key, "clone", "file://ROOT/bad", "k"]);
        assert_eq!(ran.code, 128);
        assert!(ran.err.contains("zeroPaddedDate"), "{}", ran.err);
        assert_eq!(p.exists("k"), [false, false]);
    }
    let check = ["-c", "fetch.fsckObjects=true"];
    for (n, severity) in ["warn", "ignore", "error", "bogus"].into_iter().enumerate() {
        let severity = format!("fetch.fsck.zeroPaddedDate={severity}");
        let to = format!("s{n}");
        p.same("", &[&check[..], &["-c", &severity, "clone", "file://ROOT/bad", &to][..]].concat());
        let [stock, zvcs] = p.exists(&to);
        assert_eq!(zvcs, stock, "{severity}");
    }
    // `fetch.fsckObjects` decides ahead of `transfer.fsckObjects`, and a local clone has no pack to check.
    for args in [
        &["-c", "fetch.fsckObjects=false", "-c", "transfer.fsckObjects=true", "clone", "file://ROOT/bad", "off"][..],
        &["-c", "fetch.fsckObjects=true", "clone", "bad", "local"][..],
    ] {
        assert_eq!(p.same("", args).code, 0);
    }
}

#[test]
fn a_shallow_source_and_a_refused_filter_end_the_clone() {
    let Some(p) = Pair::new("clone-refusals") else { return };
    p.setup("", &["init", "-q", "src"]);
    p.commit("src", "f", "one\n");
    p.commit("src", "f", "two\n");
    p.setup("", &["clone", "-q", "--depth", "1", "file://ROOT/src", "shallow"]);
    let ran = p.same("", &["clone", "--reject-shallow", "file://ROOT/shallow", "a"]);
    assert_eq!(ran.code, 128);
    assert!(ran.err.contains("source repository is shallow, reject to clone."), "{}", ran.err);
    p.same("", &["-c", "clone.rejectShallow=true", "clone", "file://ROOT/shallow", "b"]);
    p.setup("src", &["config", "uploadpack.allowFilter", "true"]);
    p.setup("src", &["config", "uploadpackfilter.blob:none.allow", "false"]);
    let ran = p.same_unordered("", &["clone", "--filter=blob:none", "file://ROOT/src", "c"]);
    assert_eq!(ran.code, 128);
    assert!(ran.err.contains("fatal: remote error: filter 'blob:none' not supported"), "{}", ran.err);
}
