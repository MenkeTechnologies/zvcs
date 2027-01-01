//! Histories with one unreadable commit, and the comparison of zvcs against stock
//! over them. The including file declares `mod stock_git` itself.
//!
//! `main` is c1 .. c6, one commit a minute, `l<n>` tagging each, `f` changing in
//! every commit and `g` in the even ones. `side` leaves at c2 with s1 and s2. `t3`
//! and `t6` annotate c3 and c6, `tt3` annotates `t3`, `blob` and `tree` name what
//! they say and `old` is a branch at c3. Every fixture damages c3.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// What is wrong with c3.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub enum Damage {
    /// Nothing.
    None,
    /// Its loose file is gone.
    Missing,
    /// Its loose file does not inflate.
    Corrupt,
    /// Its loose file holds a commit whose `tree` line is not one.
    BogusTree,
    /// Its loose file holds a commit whose `parent` line is not one.
    BogusParent,
    /// Its loose file holds c1.
    Mismatch,
    /// It is replaced by c4, whose parent it is.
    Cycle,
    /// Its loose file is gone, and a commit-graph still has it.
    GraphOnly,
}

/// A repository, removed when dropped.
pub struct Repo(pub PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run `bin` in `dir` with a pinned environment, at `minute` past the epoch the
/// fixtures count from.
pub fn run(bin: &str, dir: &Path, args: &[&str], minute: u32) -> Output {
    let mut c = Command::new(bin);
    for (k, _) in std::env::vars() {
        if k.starts_with("GIT_") {
            c.env_remove(k);
        }
    }
    let date = format!("{} +0000", 1_700_000_000 + 60 * minute);
    c.args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("XDG_CONFIG_HOME")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn git")
}

/// Run stock git for the fixture's sake: it must succeed.
pub fn ok(git: &str, dir: &Path, args: &[&str], minute: u32) -> String {
    let out = run(git, dir, args, minute);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// An empty repository of this process's own.
pub fn init(git: &str, tag: &str) -> Repo {
    let dir = std::env::temp_dir().join(format!("zvcs-damaged-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    ok(git, &dir, &["init", "-q", "-b", "main"], 0);
    ok(git, &dir, &["config", "maintenance.auto", "false"], 0);
    Repo(dir)
}

/// Commit `files` with their contents.
pub fn commit(git: &str, dir: &Path, files: &[(&str, &str)], msg: &str, minute: u32) {
    for (file, body) in files {
        std::fs::write(dir.join(file), body).unwrap();
        ok(git, dir, &["add", file], minute);
    }
    ok(git, dir, &["commit", "-q", "-m", msg], minute);
}

fn loose(dir: &Path, id: &str) -> PathBuf {
    dir.join(".git/objects").join(&id[..2]).join(&id[2..])
}

/// The history described above, with c3 damaged.
#[allow(dead_code)]
pub fn history(git: &str, damage: Damage, tag: &str) -> Repo {
    let repo = init(git, tag);
    let dir = repo.0.as_path();
    for i in 1..=6u32 {
        let body = format!("{i}\n");
        let files = [("f", body.as_str()), ("g", body.as_str())];
        commit(git, dir, &files[..if i % 2 == 0 { 2 } else { 1 }], &format!("c{i}"), i);
        ok(git, dir, &["tag", &format!("l{i}")], i);
    }
    for (name, target) in [("t3", "l3"), ("t6", "l6"), ("tt3", "t3")] {
        ok(git, dir, &["tag", "-a", "-m", name, name, target], 7);
    }
    ok(git, dir, &["tag", "blob", "HEAD:f"], 7);
    ok(git, dir, &["tag", "tree", "HEAD^{tree}"], 7);
    ok(git, dir, &["branch", "old", "l3"], 7);
    ok(git, dir, &["checkout", "-q", "-b", "side", "l2"], 8);
    commit(git, dir, &[("h", "s1\n")], "s1", 8);
    commit(git, dir, &[("h", "s2\n")], "s2", 9);
    ok(git, dir, &["checkout", "-q", "main"], 10);

    let c3 = ok(git, dir, &["rev-parse", "l3"], 10);
    let bogus = |body: String| {
        let file = dir.join(".git/bogus");
        std::fs::write(&file, body).unwrap();
        let id = ok(git, dir, &["hash-object", "-t", "commit", "--literally", "-w", file.to_str().unwrap()], 10);
        put(dir, &c3, &std::fs::read(loose(dir, &id)).unwrap());
    };
    match damage {
        Damage::None => {}
        Damage::Missing => std::fs::remove_file(loose(dir, &c3)).unwrap(),
        Damage::Corrupt => put(dir, &c3, b"garbage\n"),
        Damage::BogusTree => bogus("tree 1234\nparent zz\n\nbad\n".into()),
        Damage::BogusParent => {
            let tree = ok(git, dir, &["rev-parse", "l3^{tree}"], 10);
            let who = "A U Thor <author@example.com> 1700000180 +0000";
            bogus(format!("tree {tree}\nparent 1234\nauthor {who}\ncommitter {who}\n\nbad\n"));
        }
        Damage::Mismatch => {
            let c1 = ok(git, dir, &["rev-parse", "l1"], 10);
            put(dir, &c3, &std::fs::read(loose(dir, &c1)).unwrap());
        }
        Damage::Cycle => {
            ok(git, dir, &["replace", "-f", "l3", "l4"], 10);
        }
        Damage::GraphOnly => {
            ok(git, dir, &["commit-graph", "write", "--reachable"], 10);
            std::fs::remove_file(loose(dir, &c3)).unwrap();
        }
    }
    repo
}

/// Replace the read-only loose file of `id`.
fn put(dir: &Path, id: &str, data: &[u8]) {
    let path = loose(dir, id);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(path, data).unwrap();
}

/// Every one of `cases` (words split at spaces) whose status, stdout or stderr
/// differs between `git` and zvcs in `dir`.
pub fn differences(git: &str, dir: &Path, cases: &[String]) -> Vec<String> {
    let show = |out: &Output| {
        format!(
            "{:?}\n--- stdout\n{}--- stderr\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    cases
        .iter()
        .filter_map(|case| {
            let args: Vec<&str> = case.split(' ').collect();
            let (ours, stock) = (show(&run(BIN, dir, &args, 20)), show(&run(git, dir, &args, 20)));
            (ours != stock).then(|| format!("git {case}\nzvcs {ours}\nstock {stock}"))
        })
        .collect()
}

/// Assert that no case differs.
pub fn assert_same(what: &str, differences: Vec<String>) {
    assert!(differences.is_empty(), "{what}: {} differ\n{}", differences.len(), differences.join("\n\n"));
}
