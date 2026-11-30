//! The `whitespace` gitattribute in the renderers other than `diff`/`log -p`/`show`, against
//! stock git.
//!
//! Every renderer that reaches `builtin_diff()`'s text arm asks `whitespace_rule(o->repo->index,
//! name_b)` for the pair (diff.c:4009-4013), and `--check` asks it for `attr_path`
//! (diff.c:4276): `diff-tree`, `diff-index`, `diff-files`, `format-patch`, `log -L`/`show -L`,
//! `diff --no-index` run inside a repository, and `range-diff` — whose inner `git log` child asks
//! for each section's path and whose outer diff asks for the filespec it names `b`
//! (range-diff.c:477-495). A `whitespace=<list>` value is parsed on every lookup, so an
//! out-of-range `tabwidth` warns each time and a list enforcing both `tab-in-indent` and
//! `indent-with-non-tab` dies (ws.c:32-80, :107-109), after what the command wrote ahead of it.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

fn git(bin: &str, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .env("GIT_PAGER", "cat")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
}

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root(label: &str) -> Root {
    let root = std::env::temp_dir().join(format!("zvcs-diff-tree-ws-attr-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

/// `main`: a base commit and one whose `.gitattributes` is `attrs` and which adds whitespace
/// damage to a text file and a C file. `amended`: the same commit rewritten with one more damaged
/// line, for a `range-diff` pair. A staged and an unstaged change sit on top.
fn fixture(stock: &str, dir: &Path, attrs: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, dir, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(dir.join(rel), body).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    write("a.txt", "one\ntwo\n");
    write("b.c", "int x;\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "base"]);
    write(".gitattributes", attrs);
    write("a.txt", "one \ntwo\n \tsp\n\tind\n        eight\n");
    write("b.c", "int x;\nint y; \n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "second"]);
    run(&["checkout", "-q", "-b", "amended", "HEAD~"]);
    write(".gitattributes", attrs);
    write("a.txt", "one \ntwo\n \tsp\n\tind\n        eight\nnew  \n");
    write("b.c", "int x;\nint y; \n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "second"]);
    run(&["checkout", "-q", "main"]);
    write("b.c", "int x;\nint y; \nint z; \n");
    run(&["add", "b.c"]);
    write("a.txt", "one \ntwo\n \tsp\n\tind\n        eight\nwt \n");
    // Every tracked file well in the past, so no index entry is racily clean and no command
    // compares one by content.
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for file in git(stock, dir, &["ls-files"]).1.lines() {
        std::fs::File::options().write(true).open(dir.join(file)).unwrap().set_modified(past).unwrap();
    }
    run(&["update-index", "-q", "--refresh"]);
}

/// Run every command in `cases` with stock git and with zvcs, each binary on its own copy of the
/// fixture, and compare exit code, stdout and stderr.
/// `format-patch` runs with `--no-signature`, whose version line is the oracle's own.
fn compare(stock: &str, label: &str, attrs: &str, cases: &[&[&str]]) {
    let root = root(label);
    let template = root.0.join("template");
    fixture(stock, &template, attrs);
    let copy = |name: &str| {
        let dir = root.0.join(name);
        assert!(Command::new("cp").arg("-Rp").arg(&template).arg(&dir).status().unwrap().success());
        // The copy keeps the mtimes but not the ctimes the index recorded.
        assert_eq!(git(stock, &dir, &["update-index", "-q", "--refresh"]).0, 0);
        dir
    };
    let (stock_dir, zvcs_dir) = (copy("stock"), copy("zvcs"));
    for args in cases {
        let want = git(stock, &stock_dir, args);
        let got = git(ZVCS, &zvcs_dir, args);
        assert_eq!(got, want, "{label}: {args:?}");
    }
}

#[test]
fn every_renderer_paints_by_the_whitespace_attribute() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "paint",
        "*.txt whitespace=-trailing-space\n*.c -whitespace\n",
        &[
            &["diff-tree", "-p", "--color=always", "HEAD"],
            &["diff-index", "-p", "--color=always", "HEAD"],
            &["diff-files", "-p", "--color=always"],
            &["format-patch", "-1", "--stdout", "--no-signature", "--color=always"],
            &["log", "-L1,3:a.txt", "--color=always"],
            &["range-diff", "--no-dual-color", "--color=always", "main~..main", "main~..amended"],
            &["diff", "--no-index", "--color=always", "a.txt", "b.c"],
        ],
    );
}

#[test]
fn a_contradictory_rule_dies_after_what_each_renderer_wrote() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "die",
        "* whitespace=tab-in-indent,indent-with-non-tab\n",
        &[
            &["diff-tree", "-p", "HEAD"],
            &["diff-index", "--check", "HEAD"],
            &["diff-files", "-p"],
            &["format-patch", "-1", "--stdout", "--no-signature"],
            &["log", "-L1,3:a.txt"],
            &["show", "-L1,3:a.txt"],
            &["range-diff", "main~..main", "main~..amended"],
            &["diff", "--no-index", "--check", "a.txt", "b.c"],
        ],
    );
}

#[test]
fn an_out_of_range_tabwidth_warns_at_every_lookup() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "tabwidth",
        "* whitespace=tabwidth=200\n",
        &[
            &["format-patch", "-2", "--stdout", "--no-signature"],
            &["diff-tree", "--check", "HEAD"],
            &["range-diff", "--color=always", "main~..main", "main~..amended"],
            &["log", "-L1,3:a.txt"],
        ],
    );
}
