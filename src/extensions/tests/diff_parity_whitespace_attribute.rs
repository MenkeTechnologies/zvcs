//! The `whitespace` gitattribute in a patch, against stock git.
//!
//! `builtin_diff()` asks `whitespace_rule(o->repo->index, name_b)` for every pair it takes into its
//! text arm (diff.c:4009-4013), so the attribute — not only `core.whitespace` — decides which
//! whitespace errors `diff`, `log -p` and `show` paint. A `whitespace=<list>` value is parsed on
//! every lookup: an out-of-range `tabwidth` warns each time and a list enforcing both
//! `tab-in-indent` and `indent-with-non-tab` dies (ws.c:32-80, :107-109), with the pairs ahead of it
//! and the header of a pair that must show one already out.
//!
//! Each `static struct attr_check` keeps one stack for the whole process (attr.c:910-918, :1186), so
//! a broken `.gitattributes` is reported once per check that reads it: `userdiff_find_by_path()`'s,
//! `whitespace_rule()`'s, `ll_merge_marker_size()`'s under `--check`, and `convert_attrs()`'s
//! through `reuse_worktree_file()` once the index is read (diff.c:4409) — however many commits a
//! `show` prints.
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
    let root = std::env::temp_dir().join(format!("zvcs-diff-ws-attr-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

/// A base commit, a commit whose `.gitattributes` is `attrs` and which adds whitespace damage of
/// every kind to a text file, a C file and a file in `sub/` (whose own `.gitattributes` is
/// `sub_attrs`), renames a file and adds one, and a dirty work tree on top.
fn fixture(stock: &str, dir: &Path, attrs: &str, sub_attrs: &str) {
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, dir, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(dir.join(rel), body).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    write("f.txt", "a\nb\nc\nd\ne\nf\n");
    write("g.c", "x\n");
    write("sub/h", "s\n");
    write("ren.txt", "old\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "base"]);
    write(".gitattributes", attrs);
    write("sub/.gitattributes", sub_attrs);
    write("f.txt", "a \n\tb\nc\nd\ne\nf \n");
    write("g.c", "x \n \ty\n");
    write("sub/h", "s \n \tt\n        u\n");
    run(&["mv", "ren.txt", "ren2.txt"]);
    write("ren2.txt", "old \nnew\t\n");
    write("new.txt", "n \n\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "change"]);
    write("f.txt", "a  \n\tb\n");
    write("g.c", "w \n");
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
fn compare(stock: &str, label: &str, attrs: &str, sub_attrs: &str, cases: &[&[&str]]) {
    let root = root(label);
    let template = root.0.join("template");
    fixture(stock, &template, attrs, sub_attrs);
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
fn the_whitespace_attribute_decides_what_a_patch_paints() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "paint",
        "*.txt whitespace=-trailing-space,tab-in-indent\n*.c -whitespace\n",
        "h whitespace=space-before-tab,tabwidth=4\n",
        &[
            &["log", "-p", "--color=always"],
            &["show", "--color=always", "-B"],
            &["diff", "--color=always"],
            &["diff", "--color=always", "--relative=sub", "HEAD~"],
            &["diff", "--check", "HEAD~"],
            &["log", "--check"],
            // `show` reads `--ws-error-highlight` and `diff.wsErrorHighlight` as `log` does.
            &["show", "--color=always", "--ws-error-highlight=old,new"],
            &["-c", "diff.wsErrorHighlight=all", "show", "--color=always"],
        ],
    );
}

#[test]
fn a_contradictory_or_out_of_range_rule_is_reported_by_each_lookup() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "die",
        "*.c whitespace=indent-with-non-tab,tab-in-indent\n*.txt whitespace=tabwidth=99\n",
        "",
        &[
            &["log", "-p"],
            &["show", "--color=always"],
            &["diff"],
            &["log", "--check"],
            &["diff", "--check"],
        ],
    );
}

#[test]
fn a_broken_gitattributes_is_reported_once_per_attribute_check() {
    let Some(stock) = stock_git::stock_git() else { return };
    compare(
        stock,
        "checks",
        "* whitespace=-trailing-space\n* (bad)\n",
        "",
        &[
            &["show", "HEAD", "HEAD~"],
            &["show", "--check"],
            &["log", "-p"],
            &["log", "--check"],
            &["diff"],
            &["diff", "--check"],
            &["diff", "--cached", "HEAD~"],
            &["diff", "HEAD~", "HEAD"],
        ],
    );
}

/// A rebase that stops on an add/add conflict in `.gitattributes` writes the stopped commit's patch
/// (`make_patch()`, sequencer.c), whose diff asks the `diff` and `whitespace` checks about the
/// conflicted file, each reporting its `>>>>>>> <id> (<subject>)` marker line once. Every entry is
/// racily clean, so the index write has already read the file through the conversion check.
///
/// The file the merge writes is racily clean only if the index is written within the same second
/// (`is_racy_stat()`, read-cache.c), which decides on which side of `could not apply` git itself
/// puts one of the reports. So each run starts with a second, and is repeated from a fresh copy if
/// it did not end within it.
#[test]
fn a_rebase_stop_reports_the_conflicted_gitattributes_from_its_patch() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("rebase");
    let template = root.0.join("template");
    std::fs::create_dir_all(&template).unwrap();
    let run = |args: &[&str]| {
        let (code, _, err) = git(stock, &template, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let write = |rel: &str, body: &str| std::fs::write(template.join(rel), body).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "maintenance.auto", "false"]);
    run(&["config", "core.autocrlf", "false"]);
    write("f", "one\r\ntwo\r\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "base"]);
    run(&["branch", "crlf"]);
    write(".gitattributes", "* text=auto\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "norm"]);
    run(&["checkout", "-q", "crlf"]);
    write(".gitattributes", "* text eol=crlf\n");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "crlf"]);
    run(&["checkout", "-q", "main"]);
    let future = SystemTime::now() + Duration::from_secs(10 * 365 * 24 * 3600);
    let mut states = Vec::new();
    let since_epoch = || SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    for (name, bin) in [("stock", stock), ("zvcs", ZVCS)] {
        let repo = root.0.join(name);
        let mut attempts = 0;
        let run = loop {
            attempts += 1;
            assert!(attempts <= 30, "{name}: no rebase ended within the second it started in");
            let _ = std::fs::remove_dir_all(&repo);
            assert!(Command::new("cp").arg("-R").arg(&template).arg(&repo).status().unwrap().success());
            for file in git(stock, &repo, &["ls-files"]).1.lines() {
                std::fs::File::options().write(true).open(repo.join(file)).unwrap().set_modified(future).unwrap();
            }
            assert_eq!(git(stock, &repo, &["update-index", "-q", "--refresh"]).0, 0);
            let now = since_epoch();
            std::thread::sleep(Duration::from_secs(now.as_secs() + 1) - now);
            let second = since_epoch().as_secs();
            let run = git(bin, &repo, &["rebase", "crlf"]);
            if since_epoch().as_secs() == second {
                break run;
            }
        };
        let state = ["status --porcelain", "ls-files -s"].map(|cmd| git(stock, &repo, &cmd.split(' ').collect::<Vec<_>>()).1);
        let patch = std::fs::read(repo.join(".git/rebase-merge/patch")).ok();
        states.push((run, state, patch));
    }
    assert_eq!(states[1], states[0]);
}
