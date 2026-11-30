//! `git merge FETCH_HEAD` against stock git when the file holds no for-merge
//! line, a line `handle_fetch_head()` refuses, or is absent, plus the octopus
//! script's lines under `-q` and the title of a tag object named by its id.
//!
//! * `collect_parents()` takes `handle_fetch_head()`'s arm for a lone
//!   `FETCH_HEAD` operand (builtin/merge.c:1299-1301) whatever the file holds:
//!   an empty file or one of only not-for-merge lines leaves no heads, and the
//!   merge is `Already up to date.` (:1617, :1646-1653); into an unborn branch
//!   it is `fatal: FETCH_HEAD - not something we can merge` (:1546-1549). zvcs
//!   took an empty for-merge list for a typed operand and refused with
//!   `merge: FETCH_HEAD - not something we can merge` at 1.
//! * `handle_fetch_head()` opens the file with `xopen()` (wrapper.c:201) and
//!   dies on a bad record or a for-merge id that is no commit
//!   (builtin/merge.c:1255-1274); zvcs skipped both.
//! * `git-merge-octopus` prints its step lines with no verbosity check
//!   (git-merge-octopus.sh:77, :89, :97), so `-q` keeps them.
//! * `merge_name()` writes a tag object named by its id as a bare
//!   `tag '<id>'` line (builtin/merge.c:625-631), its own source in
//!   `fmt_merge_msg_title()`.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(bin: &str, cwd: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(bin)
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("spawn git");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().expect("no signal"),
    )
}

/// `main` (base, main2), `side` and `other` forked from base, and an annotated
/// `v1` on `side`, built with stock git.
fn build_template(stock: &str, root: &Path) {
    let ok = |args: &[&str]| {
        let (_, err, code) = run(stock, root, args);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    let commit = |file: &str, msg: &str| {
        std::fs::write(root.join(file), format!("{msg}\n")).unwrap();
        ok(&["add", file]);
        ok(&["commit", "-qm", msg]);
    };
    std::fs::create_dir_all(root).unwrap();
    ok(&["init", "-q", "-b", "main"]);
    commit("f", "base");
    ok(&["checkout", "-qb", "side"]);
    commit("s", "side1");
    ok(&["tag", "-a", "-m", "ann", "v1"]);
    ok(&["checkout", "-qb", "other", "main"]);
    commit("o", "other1");
    ok(&["checkout", "-q", "main"]);
    commit("m", "main2");
}

fn copy_dir(from: &Path, to: &Path) {
    let st = Command::new("cp").arg("-R").arg(from).arg(to).status().unwrap();
    assert!(st.success());
}

/// `fetch_head` becomes `.git/FETCH_HEAD` (`None` leaves it absent); `unborn`
/// switches to an orphan branch with an empty index and tree.
fn prepare(stock: &str, root: &Path, fetch_head: Option<&str>, unborn: bool) {
    if let Some(text) = fetch_head {
        std::fs::write(root.join(".git/FETCH_HEAD"), text).unwrap();
    }
    if unborn {
        for args in [&["checkout", "-q", "--orphan", "newb"][..], &["rm", "-rqf", "."]] {
            let (_, err, code) = run(stock, root, args);
            assert_eq!(code, 0, "{args:?}: {err}");
        }
    }
}

const NOT_FOR_MERGE: &str = "{side}\tnot-for-merge\tbranch 'side' of ../up\n\
                             {other}\tnot-for-merge\tbranch 'other' of ../up\n";
const TWO: &str = "{side}\t\tbranch 'side' of ../up\n{other}\t\tbranch 'other' of ../up\n";
const MISSING: &str = "{side}\t\tbranch 'side' of ../up\n\
                       1111111111111111111111111111111111111111\t\tbranch 'gone' of ../up\n";

#[test]
fn merge_fetch_head_operands_match_stock() {
    let Some(stock) = stock_git() else {
        return;
    };
    let base = std::env::temp_dir().join(format!("zvcs-merge-fh-operands-{}", std::process::id()));
    let _guard = Scratch(base.clone());
    let template = base.join("template");
    build_template(stock, &template);
    // `{side}`, `{other}` and `{v1}` in a case's FETCH_HEAD text name these ids.
    let id = |rev: &str| run(stock, &template, &["rev-parse", rev]).0.trim().to_string();
    let ids = [("{side}", id("side")), ("{other}", id("other")), ("{v1}", id("v1"))];
    let cases: &[(Option<&str>, bool, &[&str])] = &[
        // No for-merge line: no heads, `Already up to date.`
        (Some(""), false, &["merge", "--log", "FETCH_HEAD"]),
        (Some(NOT_FOR_MERGE), false, &["merge", "FETCH_HEAD"]),
        (Some(NOT_FOR_MERGE), false, &["merge", "--no-ff", "-m", "msg", "FETCH_HEAD"]),
        // `xopen()` and `handle_fetch_head()`'s own refusals.
        (None, false, &["merge", "FETCH_HEAD"]),
        (Some(MISSING), false, &["merge", "FETCH_HEAD"]),
        (Some("garbage line\n"), false, &["merge", "FETCH_HEAD"]),
        // An unborn branch takes the same arm.
        (Some(NOT_FOR_MERGE), true, &["merge", "FETCH_HEAD"]),
        (Some(TWO), true, &["merge", "FETCH_HEAD"]),
        // The octopus script's lines under `-q`.
        (Some(TWO), false, &["merge", "-q", "--no-edit", "FETCH_HEAD"]),
        (None, false, &["merge", "-q", "--no-edit", "side", "other"]),
        // A tag object named by `FETCH_HEAD` is its own source in the title.
        (Some("{v1}\t\ttag 'v1' of ../up\n"), false, &["merge", "--no-edit", "FETCH_HEAD", "other"]),
    ];
    // Every case works in its own copies of the template, so they run at once.
    let check = |i: usize, &(fetch_head, unborn, args): &(Option<&str>, bool, &[&str])| {
        let fetch_head = fetch_head.map(|text| ids.iter().fold(text.to_string(), |t, (k, v)| t.replace(k, v)));
        let fetch_head = fetch_head.as_deref();
        let mut sides = Vec::new();
        for (side, bin) in [("stock", stock), ("zvcs", ZVCS)] {
            let root = base.join(format!("{i}-{side}"));
            copy_dir(&template, &root);
            prepare(stock, &root, fetch_head, unborn);
            let (out, err, code) = run(bin, &root, args);
            let state = [
                run(stock, &root, &["log", "-1", "--format=%H %P%n%B"]).0,
                run(stock, &root, &["reflog", "-1"]).0,
                run(stock, &root, &["status", "--porcelain"]).0,
                std::fs::read_to_string(root.join(".git/ORIG_HEAD")).unwrap_or_default(),
                std::fs::read_to_string(root.join(".git/MERGE_MSG")).unwrap_or_default(),
            ]
            .concat();
            sides.push((out, err, code, state));
        }
        assert_eq!(sides[1], sides[0], "git {args:?} over FETCH_HEAD {fetch_head:?}, unborn {unborn}");
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> =
            cases.iter().enumerate().map(|(i, case)| scope.spawn(move || check(i, case))).collect();
        handles.into_iter().for_each(|handle| handle.join().unwrap());
    });
}
