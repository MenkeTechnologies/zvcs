//! The xdiff options every diff command shares, against stock git.
//!
//! * `xdi_diff()` drops the common tail of a diff without context, in whole 1024-byte blocks
//!   (`trim_common_tail()`, xdiff-interface.c:112-150), which moves the hunks of a repetitive file
//!   and with them what `blame` and `log -L` attribute.
//! * `combine_diff()` diffs each parent with `opt->xdl_opts` and no anchors (combine-diff.c:441-473),
//!   and `match_string_spaces()` pairs lost lines under the same whitespace rule (:139-177).
//! * `diff_tree_combined()` refuses `-I` (combine-diff.c:1495-1497).
//! * `XDL_ISSPACE()` is git's own `isspace()`, to which `\v` and `\f` are not space, and the
//!   whitespace flags are independent bits of which the strongest wins whatever the order.
//! * `builtin_diffstat()` counts with the same options (diff.c:4215-4232).
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

fn git_env(bin: &str, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .envs(env.iter().copied())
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
    let root = std::env::temp_dir().join(format!("zvcs-xdl-opts-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("repo")).unwrap();
    Root(std::fs::canonicalize(&root).unwrap())
}

fn run(stock: &str, dir: &Path, args: &[&str]) {
    let (code, _, err) = git_env(stock, dir, args, &[]);
    assert_eq!(code, 0, "{args:?}: {err}");
}

fn init(stock: &str, dir: &Path) {
    run(stock, dir, &["init", "-q", "-b", "main"]);
    run(stock, dir, &["config", "maintenance.auto", "false"]);
}

fn commit(stock: &str, dir: &Path, message: &str) {
    run(stock, dir, &["add", "-A"]);
    run(stock, dir, &["commit", "-q", "-m", message]);
}

/// Every `command option` pair, run read-only by both binaries in `dir`.
fn compare(stock: &str, dir: &Path, commands: &[&str], options: &[&str], env: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for command in commands {
        for option in options {
            let args: Vec<&str> = command.split(' ').chain(option.split(' ')).filter(|a| !a.is_empty()).collect();
            let want = git_env(stock, dir, &args, env);
            let got = git_env(ZVCS, dir, &args, env);
            if want != got {
                wrong.push(format!("git {}\n  stock: {want:?}\n  zvcs:  {got:?}", args.join(" ")));
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

fn write(dir: &Path, rel: &str, body: &str) {
    std::fs::write(dir.join(rel), body).unwrap();
}

/// A two-parent merge both sides of which changed whitespace, blank lines and text, resolved by hand.
#[test]
fn a_combined_diff_takes_the_xdiff_options() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("combined");
    let dir = &root.0.join("repo");
    init(stock, dir);
    write(dir, "f", "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\nn\no\np\n");
    write(dir, "g", "x  y\n\nz\n");
    commit(stock, dir, "base");
    run(stock, dir, &["checkout", "-q", "-b", "side"]);
    write(dir, "f", "a\nb  \nc\n\nd\ne\nf\ng\nh\ni side\nj\nk\nl\n m\nn\no\np\n");
    write(dir, "g", "x y\nz\nq\n");
    commit(stock, dir, "side");
    run(stock, dir, &["checkout", "-q", "main"]);
    write(dir, "f", "a\n b\nc\nd\ne\nf\ng\nh\ni main\nj\nk\n\n\nl\nm\nn\no\np2\n");
    write(dir, "g", "x   y\n\n\nz\nw\n");
    commit(stock, dir, "main");
    let _ = git_env(stock, dir, &["merge", "-q", "side"], &[]);
    // The unmerged index: `diff` and `diff-files` show the same combined form.
    write(dir, "f", "a\nb \nc\nd\n\ne\nf\ng\nh\ni merged\nj\n\nk\nl\n  m\nn\no\np2\n");
    write(dir, "g", "x y\n\nz\nw\nq \n");
    let options = [
        "",
        "-w",
        "-b",
        "--ignore-space-at-eol",
        "--ignore-blank-lines",
        "-w --ignore-blank-lines",
        "-w -U0",
        "--patience -w",
        "--histogram -b",
        "--no-indent-heuristic",
        "--anchored=e",
    ];
    compare(stock, dir, &["diff", "diff --cc", "diff-files -c", "diff-files --cc"], &options, &[]);
    commit(stock, dir, "merge");
    let commands = [
        "show -c",
        "show --cc",
        "log -1 -c",
        "log -1 --cc",
        "diff-tree -p -c HEAD",
        "diff-tree -p --cc HEAD",
    ];
    compare(stock, dir, &commands, &options, &[]);
    // Without `--anchored`: `diff_tree_combined()` frees the anchors through its copy of the
    // options (combine-diff.c:1518, :1578) and stock `git diff` frees them again, so it may abort.
    compare(stock, dir, &["diff HEAD HEAD^1 HEAD^2"], &options[..options.len() - 1], &[]);
    compare(stock, dir, &["diff HEAD HEAD^1 HEAD^2"], &["-I^i"], &[]);
    compare(stock, dir, &commands, &["-I^i", "--ignore-matching-lines=x"], &[]);
}

/// Files whose tail repeats one block for far more than a kilobyte, grown by a few copies of it.
#[test]
fn a_diff_without_context_drops_the_common_tail() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("tail");
    let dir = &root.0.join("repo");
    init(stock, dir);
    let head: String = (1..=30).map(|n| format!("h{n}\n")).collect();
    let body = |block: &str, times: usize| format!("{head}{}", block.repeat(times));
    write(dir, "a", &body("}\n\n", 400));
    write(dir, "b", &body("same line here\n", 400));
    write(dir, "d", &body("blk {\n  x;\n}\n\n", 200));
    commit(stock, dir, "one");
    write(dir, "a", &body("}\n\n", 404));
    write(dir, "b", &body("same line here\n", 403));
    write(dir, "d", &body("blk {\n  x;\n}\n\n", 203));
    commit(stock, dir, "two");
    let commands = [
        "diff HEAD^ HEAD",
        "diff-tree -p HEAD",
        "diff-index -p --cached HEAD^",
        "show",
        "log -1 -p",
        "format-patch --stdout -1",
    ];
    compare(stock, dir, &commands, &["-U0", "-U0 --patience", "-U0 --no-indent-heuristic", "-U0 -W", "-U1"], &[]);
    for file in ["a", "b", "d"] {
        let lines = format!("log -L31,35:{file}");
        compare(stock, dir, &["blame", "blame -M", "blame -C -C"], &[file], &[]);
        compare(stock, dir, &[&lines], &[""], &[]);
    }
}

#[test]
fn only_gits_own_isspace_is_whitespace() {
    let Some(stock) = stock_git::stock_git() else { return };
    let root = root("space");
    let dir = &root.0.join("repo");
    init(stock, dir);
    let pairs = [
        ("a\u{b}b\n", "ab\n"),
        ("a \u{c} b\n", "a b\n"),
        ("a\u{c}\n", "a\n"),
        ("\u{c}\na\n", "a\n"),
        ("a\n \u{b}\nb\n", "a\nb\n"),
        ("a\r\nb", "a\nb\n"),
        ("a\r\r\n", "a\n"),
        ("a  b\n", "a b\n"),
        ("a\n\n b\n", "a\nb\n"),
        ("x a\nb\n", "xa\nb c\n"),
    ];
    for (i, (old, _)) in pairs.iter().enumerate() {
        write(dir, &format!("f{i}"), old);
    }
    commit(stock, dir, "one");
    for (i, (_, new)) in pairs.iter().enumerate() {
        write(dir, &format!("f{i}"), new);
    }
    let options = [
        "-w",
        "-b",
        "-w -b",
        "-b -w",
        "--ignore-cr-at-eol",
        "-w --ignore-cr-at-eol",
        "--ignore-blank-lines",
        "-b --ignore-blank-lines",
    ];
    let worktree = ["diff", "diff-files -p", "diff-index -p HEAD", "diff-index --dirstat=lines,0 HEAD", "diff-files --numstat"];
    compare(stock, dir, &worktree, &options, &[]);
    commit(stock, dir, "two");
    let history = [
        "show",
        "show --stat",
        "log -1 --numstat",
        "log -1 --shortstat",
        "diff-tree -p HEAD",
        "format-patch --stdout -1",
    ];
    compare(stock, dir, &history, &options, &[]);
    compare(stock, dir, &["log -1 --numstat", "show --name-status"], &["-I^a", "--patience", "-U0"], &[]);
    for i in 0..pairs.len() {
        compare(stock, dir, &["blame -w"], &[&format!("f{i}")], &[]);
    }
}
