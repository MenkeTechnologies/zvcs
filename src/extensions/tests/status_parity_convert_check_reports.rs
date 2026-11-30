//! How often a broken `.gitattributes` is reported by the reads of `convert_attrs()`' check,
//! against stock git.
//!
//! `convert_attrs()` keeps one `static struct attr_check` (convert.c:1319-1326) and attr.c one
//! stack per check for the whole process (attr.c:910-918, :1186), so a frame is parsed, and its
//! refused lines reported, once each time that one stack reads it, however many callers ask:
//! `status`' refresh and its index write (`ce_compare_data()`, read-cache.c:231-245), the racy
//! compare and the worktree populate of a `diff` (diff.c:4483-4495), `ls-files -m`'s
//! `ie_modified()`, and the hash of `add` and `update-index`. zvcs parsed the file again in each
//! conversion pipeline and in every thread of its status walk.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// How the worktree's stat data stands against the index.
#[derive(Clone, Copy)]
enum Stat {
    /// Every entry's mtime is not older than the index's: each is hashed to be told apart.
    Racy,
    /// Every file's mtime moved since the index recorded it, and the index is newer than all.
    Dirty,
}

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn set_mtime(path: &Path, when: SystemTime) {
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

impl Fixture {
    /// `f` and `sub/h` committed under `attributes` (and `sub_attributes` in `sub/`), then both
    /// changed in the worktree.
    fn new(stock: &str, attributes: &str, sub_attributes: &str, stat: Stat) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("zvcs-convert-check-reports-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo/sub")).unwrap();
        let f = Fixture { root };
        let repo = f.root.join("repo");
        let git = |args: &[&str]| assert!(f.cmd(stock, args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q", "-b", "main"]);
        let files = [".gitattributes", "sub/.gitattributes", "f", "sub/h"];
        for (name, body) in files.iter().zip([attributes, sub_attributes, "a\n", "s\n"]) {
            std::fs::write(repo.join(name), body).unwrap();
        }
        git(&["add", "."]);
        git(&["-c", "maintenance.auto=false", "commit", "-q", "-m", "base"]);
        std::fs::write(repo.join("f"), "a\nb\n").unwrap();
        std::fs::write(repo.join("sub/h"), "s\nt\n").unwrap();
        for name in files {
            set_mtime(&repo.join(name), at(1_420_070_400));
        }
        git(&["update-index", "-q", "--refresh"]);
        match stat {
            Stat::Racy => set_mtime(&repo.join(".git/index"), at(1_388_534_400)),
            Stat::Dirty => {
                for name in files {
                    set_mtime(&repo.join(name), at(1_451_606_400));
                }
                set_mtime(&repo.join(".git/index"), at(1_483_228_800));
            }
        }
        f
    }

    fn cmd(&self, bin: &str, args: &[&str]) -> Command {
        let mut c = Command::new(bin);
        c.args(args)
            .current_dir(self.root.join("repo"))
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_PAGER", "cat")
            .env("LC_ALL", "C")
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

    fn run(&self, bin: &str, args: &[&str]) -> (String, String, i32) {
        let out = self.cmd(bin, args).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap(),
        )
    }
}

/// Run each of `cases` through stock git and zvcs, each on a fixture of its own, and compare.
fn compare(stock: &str, attributes: &str, sub_attributes: &str, stat: Stat, cases: &[&[&str]]) {
    for args in cases {
        let want = Fixture::new(stock, attributes, sub_attributes, stat).run(stock, args);
        let got = Fixture::new(stock, attributes, sub_attributes, stat).run(BIN, args);
        assert_eq!(got, want, "git {args:?}");
        assert!(want.1.contains("is not a valid attribute name"), "git {args:?}: {}", want.1);
    }
}

#[test]
fn a_racy_compare_reports_through_the_one_conversion_check() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "* text\n* (bad)\n",
        "* (sbad)\n",
        Stat::Racy,
        &[&["status", "--porcelain"], &["ls-files", "-m"], &["add", "f"], &["update-index", "f"]],
    );
}

#[test]
fn a_worktree_diff_reports_its_reads_once() {
    let Some(stock) = stock_git::stock_git() else { return };
    for stat in [Stat::Racy, Stat::Dirty] {
        compare(
            stock,
            "* text\n* (bad)\n",
            "",
            stat,
            &[&["status", "--porcelain"], &["diff"], &["diff", "--stat"], &["diff", "HEAD"]],
        );
    }
}
