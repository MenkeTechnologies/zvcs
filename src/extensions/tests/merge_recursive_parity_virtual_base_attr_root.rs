//! `merge-recursive` and `merge-subtree` renormalizing over a criss-cross history whose merge
//! bases disagree on `.gitattributes`, against stock git.
//!
//! attr.c keeps the root frame of its one attribute stack while merge-ort's
//! `GIT_ATTR_CHECKOUT` direction holds (attr.c:682-691, 982-1006), and the merge of the merge
//! bases runs first (merge-ort.c:5373), so its fake attribute index (merge-ort.c:2049-2108)
//! decides the root `.gitattributes` the merge of the heads renormalizes with.
//! `parse_merge_opt()` and `merge.renormalize` set `opt->renormalize` before
//! `merge_ort_generic()` runs (builtin/merge-recursive.c:51-60, :93), so the merge of the
//! bases renormalizes too.

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The `.gitattributes` of the two merge bases and of the two heads (`""`: none written).
struct Attrs {
    b1: &'static str,
    b2: &'static str,
    x: &'static str,
    y: &'static str,
}

impl Fixture {
    /// `root` commits CRLF content without attributes; `b1` and `b2` each change one line and
    /// write their `.gitattributes`; `x` merges `b2` into `b1` and `y` `b1` into `b2` with
    /// `-s ours`, each then rewriting `f`, so `x` and `y` have both `b1` and `b2` as merge bases.
    fn new(stock: &str, attrs: &Attrs) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("zvcs-mrec-attr-root-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let f = Fixture { root };
        let git = |args: &[&str]| {
            let out = f.cmd(stock, args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        let write = |name: &str, text: &str| std::fs::write(f.root.join("repo").join(name), text).unwrap();
        let commit = |msg: &str, amend: bool| {
            git(&["add", "."]);
            let mut args = vec!["-c", "maintenance.auto=false", "commit", "-q", "-m", msg];
            if amend {
                args.push("--amend");
            }
            git(&args);
        };
        git(&["init", "-q", "-b", "main"]);
        write("f", "a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\n");
        commit("root", false);
        git(&["checkout", "-q", "-b", "b1"]);
        write(".gitattributes", attrs.b1);
        write("f", "a\r\nB\r\nc\r\nd\r\ne\r\nf\r\ng\r\n");
        commit("b1", false);
        git(&["checkout", "-q", "-b", "b2", "main"]);
        write(".gitattributes", attrs.b2);
        write("f", "a\r\nb\r\nc\r\nD\r\ne\r\nf\r\ng\r\n");
        commit("b2", false);
        git(&["checkout", "-q", "-b", "x", "b1"]);
        git(&["-c", "maintenance.auto=false", "merge", "-q", "-s", "ours", "--no-edit", "b2"]);
        write(".gitattributes", attrs.x);
        write("f", "a\r\nB\r\nc\r\nD\r\ne\r\nf\r\ng\r\nX\r\n");
        commit("x", true);
        git(&["checkout", "-q", "-b", "y", "b2"]);
        git(&["-c", "maintenance.auto=false", "merge", "-q", "-s", "ours", "--no-edit", "b1"]);
        if !attrs.y.is_empty() {
            write(".gitattributes", attrs.y);
        }
        write("f", "Y\na\nB\nc\nD\ne\nf\ng\n");
        commit("y", true);
        git(&["checkout", "-q", "x"]);
        f
    }

    fn cmd(&self, bin: &str, args: &[&str]) -> Command {
        let mut c = Command::new(bin);
        c.args(args)
            .current_dir(self.root.join("repo"))
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .env("GIT_EDITOR", "true")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE");
        c
    }

    /// Output and exit code of `args`, then the index stages and the bytes of `f` it left.
    fn run(&self, stock: &str, bin: &str, args: &[&str]) -> (String, String, i32, String, Vec<u8>) {
        let out = self.cmd(bin, args).output().unwrap();
        let stages = self.cmd(stock, &["ls-files", "-s"]).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap(),
            String::from_utf8_lossy(&stages.stdout).into_owned(),
            std::fs::read(self.root.join("repo/f")).unwrap(),
        )
    }
}

fn same(stock: &str, attrs: &Attrs, args: &[&str]) -> i32 {
    let want = Fixture::new(stock, attrs).run(stock, stock, args);
    let got = Fixture::new(stock, attrs).run(stock, BIN, args);
    assert_eq!(got, want, "git {args:?}");
    want.2
}

#[test]
fn merge_subtree_renormalizes_with_the_virtual_bases_attribute_root() {
    let Some(stock) = stock_git::stock_git() else { return };
    let attrs = Attrs {
        b1: "* text=auto\n",
        b2: "* -text\n",
        x: "* -text\n",
        y: "* text=auto\n",
    };
    assert_eq!(same(stock, &attrs, &["-c", "merge.renormalize=true", "merge-subtree", "--", "x", "y"]), 1);
    same(stock, &attrs, &["merge-subtree", "--renormalize", "--", "x", "y"]);
}

#[test]
fn merge_recursive_renormalizes_with_the_virtual_bases_attribute_root() {
    let Some(stock) = stock_git::stock_git() else { return };
    let attrs = Attrs {
        b1: "* eol=crlf\n",
        b2: "* text=auto\n",
        x: "* -text\n",
        y: "* text\n",
    };
    same(stock, &attrs, &["-c", "merge.renormalize=true", "merge-recursive", "b1", "b2", "--", "x", "y"]);
}
