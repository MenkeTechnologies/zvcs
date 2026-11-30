//! `git check-ignore <dir>/` against stock git.
//!
//! `last_matching_pattern()` takes `item->match` with its trailing `/`
//! (dir.c:1813-1828): `prep_exclude()` checks every component as a directory,
//! the last one too, and loads its `.gitignore`; then `<dir>/` itself is matched
//! with an empty basename (dir.c:1428-1470). `log/` is therefore ignored by
//! `log/.gitignore`'s `*` and `q/` by the root's `q/**`, although neither
//! pattern matches the directory `log` or `q`.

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
    fn new(stock: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-ckign-trailslash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "repo/log", "repo/q/r", "repo/w", "repo/n/o", "repo/sub"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let f = Fixture { root };
        let repo = f.root.join("repo");
        assert!(Command::new(stock).args(["init", "-q", "-b", "main"]).current_dir(&repo).status().unwrap().success());
        std::fs::write(repo.join(".gitignore"), "q/**\nw/*\n").unwrap();
        std::fs::write(repo.join("log/.gitignore"), "*\n!.gitignore\n").unwrap();
        std::fs::write(repo.join("n/.gitignore"), "o/\n!o/keep\n").unwrap();
        std::fs::write(repo.join("log/x"), "").unwrap();
        std::fs::write(repo.join("q/r/s"), "").unwrap();
        f
    }

    fn run(&self, bin: &str, cwd: &str, args: &[&str]) -> (String, String, i32) {
        let out = Command::new(bin)
            .args(args)
            .current_dir(self.root.join(cwd))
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

    fn same(&self, stock: &str, cwd: &str, args: &[&str]) -> (String, String, i32) {
        let want = self.run(stock, cwd, args);
        assert_eq!(self.run(BIN, cwd, args), want, "git {args:?} in {cwd}");
        want
    }
}

#[test]
fn a_trailing_slash_path_is_matched_with_an_empty_basename() {
    let Some(stock) = stock_git::stock_git() else { return };
    let f = Fixture::new(stock);
    let (out, _, code) = f.same(stock, "repo", &["check-ignore", "-v", "-n", "log/", "q/", "w/", "log", "q", "w"]);
    assert_eq!(
        (out.as_str(), code),
        ("log/.gitignore:1:*\tlog/\n.gitignore:1:q/**\tq/\n.gitignore:2:w/*\tw/\n::\tlog\n::\tq\n::\tw\n", 0)
    );
    f.same(stock, "repo", &["check-ignore", "-v", "-n", "w/.", "q/./", "q/r/", "n/o/", "n/o/keep/", "nope/", "log/.."]);
    f.same(stock, "repo", &["check-ignore", "log/", "q/"]);
    f.same(stock, "repo/sub", &["check-ignore", "-v", "-n", "../log/", "../q/", "./", "../"]);
}
