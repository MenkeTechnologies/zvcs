//! Degenerate `.gitignore` lines and negated leading directories, against stock git.
//!
//! `add_patterns_from_buffer()` hands every non-empty, non-comment line to
//! `add_pattern()` after `trim_trailing_spaces()` (dir.c:1246-1252), so a line of
//! spaces is the empty pattern, `!` its negation, and a lone `/` the empty pattern
//! under `PATTERN_FLAG_MUSTBEDIR` (dir.c:702-738); `match_basename()` matches them
//! against the empty basename of a `<dir>/` path. `prep_exclude()` clears a negative
//! match on a leading directory and keeps descending, and the shallowest positive
//! one stands for the path (dir.c:1726-1747, :1824-1825).

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(stock: &str, tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-ckign-blank-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "repo/nope", "repo/sub/deep"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let f = Fixture { root };
        let repo = f.root.join("repo");
        assert!(Command::new(stock).args(["init", "-q", "-b", "main"]).current_dir(&repo).status().unwrap().success());
        for file in ["a", "sub/f", "sub/deep/g"] {
            std::fs::write(repo.join(file), "").unwrap();
        }
        f
    }

    fn ignore(&self, text: &str) {
        std::fs::write(self.root.join("repo/.gitignore"), text).unwrap();
    }

    fn run(&self, bin: &str, args: &[&str]) -> (String, String, i32) {
        let out = Command::new(bin)
            .args(args)
            .current_dir(self.root.join("repo"))
            .env("HOME", self.root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GIT_DIR")
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap(),
        )
    }

    fn same(&self, stock: &str, args: &[&str]) -> (String, String, i32) {
        let want = self.run(stock, args);
        assert_eq!(self.run(BIN, args), want, "git {args:?}");
        want
    }
}

#[test]
fn blank_slash_and_bang_lines_match_an_empty_basename() {
    let Some(stock) = stock_git::stock_git() else { return };
    let f = Fixture::new(stock, "blank");
    let probe = ["check-ignore", "-v", "-n", "nope/", "nope", "a/", "sub/deep/"];

    f.ignore("x\n  \n");
    let (out, _, code) = f.same(stock, &probe);
    assert_eq!(
        (out.as_str(), code),
        (".gitignore:2:\tnope/\n::\tnope\n.gitignore:2:\ta/\n.gitignore:2:\tsub/deep/\n", 0)
    );
    f.same(stock, &["status", "--porcelain", "--ignored", "-uall"]);
    f.same(stock, &["ls-files", "-o", "-i", "--exclude-standard", "--directory"]);

    f.ignore("x\n/\n");
    let (out, _, _) = f.same(stock, &probe);
    assert!(out.starts_with(".gitignore:2:/\tnope/\n::\tnope\n"), "{out}");

    f.ignore("*\n!  \n");
    f.same(stock, &probe);
}

#[test]
fn a_negated_leading_directory_stands_for_nothing() {
    let Some(stock) = stock_git::stock_git() else { return };
    let f = Fixture::new(stock, "negated");
    let probe = ["check-ignore", "-v", "-n", "sub/f", "sub/deep/g"];

    f.ignore("!sub/\n");
    let (out, _, code) = f.same(stock, &probe);
    assert_eq!((out.as_str(), code), ("::\tsub/f\n::\tsub/deep/g\n", 1));

    // `sub/` excludes the shallower directory, so the deeper `!deep/` is never consulted.
    f.ignore("!deep/\nsub/\n");
    let (out, _, _) = f.same(stock, &probe);
    assert_eq!(out, ".gitignore:2:sub/\tsub/f\n.gitignore:2:sub/\tsub/deep/g\n");
    f.same(stock, &["status", "--porcelain", "--ignored", "-uall"]);
    f.same(stock, &["ls-files", "-o", "-i", "--exclude-standard"]);
    f.same(stock, &["add", "--dry-run", "-v", "sub/deep"]);
}
