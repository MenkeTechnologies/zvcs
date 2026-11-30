//! `diff.renameLimit` never reached `diff-tree`, `diff-pairs` or the diffstats
//! `commit`, `cherry-pick`, `revert` and `merge` print.
//!
//! `diff_setup_done()` fills an unset `-l` from `diff_rename_limit_default`, which
//! `git_diff_basic_config()` sets from `diff.renameLimit` (diff.c:483-484,
//! :5317-5318). zvcs's `diff-tree` hands its patch and stat formats to the
//! `diff-pairs` renderer, which never read the key, so `-c diff.renameLimit=1
//! diff-tree -M` over four edited renames still paired them all and printed no
//! warning. `diff_result_code()` prints that warning after flushing stdout
//! (diff.c:7018-7029, :7526-7528), once per `diff-tree` run with the largest limit
//! any `--stdin` commit needed (builtin/diff-tree.c:225-232), and once per pending
//! commit of `show`. `print_commit_summary()` and merge's `finish()` never call it.
//! `git commit` keeps `diff.renameLimit` for its status (builtin/commit.c:1516-1520),
//! so its summary runs at the built-in 1000.
//!
//! Each case runs stock git and zvcs on identical repositories and compares stdout
//! and stderr written to one descriptor, so their order counts, plus the exit
//! status.

#[path = "support/stock_git.rs"]
mod stock_git;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_git");

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(bin: &str, dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    cmd
}

/// stdout and stderr through one file, so the bytes land in the order written, and
/// the exit status.
fn run(bin: &str, dir: &Path, args: &[&str], stdin: &[u8]) -> (String, i32) {
    let log = dir.with_extension(format!("out-{}", std::process::id()));
    let file = std::fs::File::create(&log).unwrap();
    let mut child = command(bin, dir, args)
        .stdin(Stdio::piped())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), stdin).unwrap();
    let code = child.wait().unwrap().code().expect("no signal");
    let out = std::fs::read_to_string(&log).unwrap();
    let _ = std::fs::remove_file(&log);
    (out, code)
}

/// `base` with four 20-line files, `ren` renaming each with a line appended, and
/// `copies` copying three of them with edits. `main` is at `base` and `side` at
/// `copies`.
fn fixture(stock: &str, root: &Path) {
    let _ = std::fs::remove_dir_all(root);
    std::fs::create_dir_all(root).unwrap();
    let git = |args: &[&str]| assert_eq!(run(stock, root, args, b"").1, 0, "{args:?}");
    let write = |name: &str, body: String| std::fs::write(root.join(name), body).unwrap();
    let append = |name: &str, line: &str| {
        let body = std::fs::read_to_string(root.join(name)).unwrap() + line;
        std::fs::write(root.join(name), body).unwrap();
    };
    let commit = |msg: &str| git(&["-c", "maintenance.auto=false", "commit", "-q", "-m", msg]);
    git(&["init", "-q", "-b", "main", "."]);
    for i in 1..=4 {
        write(&format!("f{i}.txt"), (1..=20).map(|n| format!("line {n} file{i}\n")).collect());
    }
    git(&["add", "."]);
    commit("base");
    git(&["checkout", "-q", "-b", "side"]);
    for i in 1..=4 {
        git(&["mv", &format!("f{i}.txt"), &format!("g{i}.txt")]);
        append(&format!("g{i}.txt"), "extra\n");
    }
    git(&["add", "-A"]);
    commit("ren");
    for i in 1..=3 {
        std::fs::copy(root.join(format!("g{i}.txt")), root.join(format!("h{i}.txt"))).unwrap();
    }
    append("g1.txt", "x\n");
    append("h1.txt", "y\n");
    append("h2.txt", "z\n");
    git(&["add", "-A"]);
    commit("copies");
    git(&["checkout", "-q", "main"]);
}

/// Runs `cases` on one fixture each binary only reads from.
fn compare_reads(tag: &str, cases: &[(&[&str], &str)]) {
    let Some(stock) = stock_git::stock_git() else {
        return;
    };
    let root = Dir(std::env::temp_dir().join(format!("zvcs-dt-rename-limit-{tag}-{}", std::process::id())));
    fixture(stock, &root.0);
    let rev = |spec: &str| {
        let out = command(stock, &root.0, &["rev-parse", spec]).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    for (args, stdin_revs) in cases {
        let stdin: String = stdin_revs.split_whitespace().map(rev).collect();
        assert_eq!(
            run(BIN, &root.0, args, stdin.as_bytes()),
            run(stock, &root.0, args, stdin.as_bytes()),
            "{args:?}"
        );
    }
}

/// Runs each script on a fresh fixture per binary, comparing every step's output
/// and the resulting history.
fn compare_writes(tag: &str, scripts: &[&[&[&str]]]) {
    let Some(stock) = stock_git::stock_git() else {
        return;
    };
    for (n, script) in scripts.iter().enumerate() {
        let mut seen = Vec::new();
        for bin in [stock, BIN] {
            let root = Dir(std::env::temp_dir().join(format!(
                "zvcs-dt-rename-limit-{tag}-{n}-{}-{}",
                (bin == BIN) as u8,
                std::process::id()
            )));
            fixture(stock, &root.0);
            let mut steps: Vec<(String, i32)> = script.iter().map(|args| run(bin, &root.0, args, b"")).collect();
            steps.push(run(stock, &root.0, &["log", "--format=%H %T", "--all"], b""));
            steps.push(run(stock, &root.0, &["status", "--porcelain"], b""));
            seen.push(steps);
        }
        assert_eq!(seen[1], seen[0], "{script:?}");
    }
}

#[test]
fn diff_tree_takes_the_configured_limit_and_warns_after_the_diff() {
    compare_reads(
        "diff-tree",
        &[
            (&["-c", "diff.renameLimit=1", "diff-tree", "-r", "-M", "--shortstat", "--summary", "main", "side~1"], ""),
            (&["-c", "diff.renameLimit=1", "diff-tree", "-r", "-M", "-p", "side~1"], ""),
            (&["-c", "diff.renameLimit=3", "diff-tree", "-r", "-M", "--name-status", "main", "side~1"], ""),
            (&["-c", "diff.renameLimit=4", "diff-tree", "-r", "-M", "--stat", "main", "side~1"], ""),
            (&["-c", "diff.renameLimit=0", "diff-tree", "-r", "-M", "--stat", "main", "side~1"], ""),
            (&["-c", "diff.renameLimit=1", "diff-tree", "-r", "-M", "-l5", "--stat", "main", "side~1"], ""),
            (&["-c", "diff.renameLimit=1", "diff-tree", "-r", "-C", "--stat", "side"], ""),
            (&["-c", "diff.renameLimit=2", "diff-tree", "-r", "-C", "-C", "--name-status", "side"], ""),
            (&["-c", "diff.renameLimit=1", "diff-tree", "-r", "-C", "-C", "--stat", "side"], ""),
            // One report after the whole `--stdin` loop, with the largest limit.
            (&["-c", "diff.renameLimit=1", "diff-tree", "-r", "-M", "--stat", "--stdin"], "side side~1 main"),
        ],
    );
}

#[test]
fn diff_pairs_takes_the_configured_limit() {
    let Some(stock) = stock_git::stock_git() else {
        return;
    };
    let root = Dir(std::env::temp_dir().join(format!("zvcs-dt-rename-limit-pairs-{}", std::process::id())));
    fixture(stock, &root.0);
    let raw = command(stock, &root.0, &["diff-tree", "-z", "-r", "main", "side~1"]).output().unwrap().stdout;
    for limit in ["diff.renameLimit=1", "diff.renameLimit=4"] {
        let args = ["-c", limit, "diff-pairs", "-z", "-M", "--name-status"];
        assert_eq!(run(BIN, &root.0, &args, &raw), run(stock, &root.0, &args, &raw), "{args:?}");
    }
}

#[test]
fn show_reports_after_each_pending_commit() {
    compare_reads(
        "show",
        &[
            (&["-c", "diff.renameLimit=1", "show", "-M", "--stat", "side~1", "side"], ""),
            (&["-c", "diff.renameLimit=1", "show", "-M", "--format=%s", "--name-only", "side~1", "side"], ""),
            (&["-c", "diff.renameLimit=1", "show", "-M", "--stat", "--line-prefix=>", "side~1", "side"], ""),
            (&["-c", "diff.renameLimit=1", "show", "-M", "--oneline", "--stat", "main..side"], ""),
        ],
    );
}

#[test]
fn commit_summaries_take_their_command_s_limit_and_never_warn() {
    let limit: &[&str] = &["-c", "diff.renameLimit=1", "-c", "maintenance.auto=false"];
    let with = |rest: &'static [&'static str]| -> Vec<&'static str> { [limit, rest].concat() };
    let pick = with(&["cherry-pick", "side~1"]);
    let revert = with(&["revert", "--no-edit", "HEAD"]);
    let commit = with(&["commit", "-m", "x"]);
    let merge = with(&["merge", "side~1"]);
    let plain_pick: &[&str] = &["-c", "maintenance.auto=false", "cherry-pick", "side~1"];
    compare_writes(
        "summary",
        &[
            &[&pick],
            &[plain_pick, &revert],
            &[&["cherry-pick", "-n", "side~1"], &commit],
            &[&merge],
        ],
    );
}
