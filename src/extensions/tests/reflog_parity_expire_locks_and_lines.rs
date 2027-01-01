//! `reflog expire` and `delete` rewrite a log under two locks, and drop the lines
//! that do not parse.
//!
//! `files_reflog_expire()` takes the lock of the reference and then that of the log
//! (refs/files-backend.c:3546-3594), failing on either; `show_one_reflog_ent()`
//! (:2235-2246) passes over a malformed line, one without its newline included.
//! zvcs emptied the log of a ref another process held, and died on a bad line.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

const SHOW: &str = "echo \"exit $?\"; cat .git/logs/HEAD; cat .git/logs/refs/heads/main; cat .git/refs/heads/main; ";

/// The logs the fixture's own expiry emptied, filled again with pinned dates.
const LOGS: &str = "for n in 1 2 3 4; do GIT_COMMITTER_DATE=\"170001000$n +0000\" \"$GIT\" update-ref -m \"step $n\" HEAD HEAD~1; done";

#[test]
fn a_held_lock_leaves_the_log_alone() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "reflog-lock", LOGS);
    for lock in [".git/refs/heads/main.lock", ".git/logs/refs/heads/main.lock", ".git/HEAD.lock"] {
        for run in [
            "\"$GIT\" reflog expire --expire=now main",
            "\"$GIT\" reflog expire --expire=now --all",
            "\"$GIT\" reflog expire --dry-run --expire=now main",
            "\"$GIT\" reflog expire --expire=now --updateref --rewrite main",
            "\"$GIT\" reflog delete main@{1}",
            "\"$GIT\" reflog delete --updateref main@{0}",
        ] {
            w.same(&format!(": > {lock}; {run}; {SHOW} ls {lock}"));
        }
    }
    let out = w.same(&format!(": > .git/refs/heads/main.lock; \"$GIT\" reflog expire --expire=now main; {SHOW}"));
    assert!(out.1.contains("step 4"), "{}", out.1);
}

#[test]
fn a_malformed_line_is_dropped() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "reflog-lines", LOGS);
    let id = "1234567890123456789012345678901234567890";
    for line in [
        "junk\\n".to_string(),
        "\\n".to_string(),
        "no newline".to_string(),
        format!("{id} {id} N <n@example.com> 0 +0000\\tzero\\n"),
        format!("{id} {id} N <n@example.com> 1700010009 +000\\tzone\\n"),
        format!("{id} {id} N n@example.com 1700010009 +0000\\tmail\\n"),
        format!("{id} {id} N <n@example.com> 1700010009 +0000\\tunfinished"),
        format!("{id} 12 N <n@example.com> 1700010009 +0000\\tshort\\n"),
    ] {
        for run in [
            "\"$GIT\" reflog expire --expire=1700010002 main",
            "\"$GIT\" reflog delete main@{1}",
            "\"$GIT\" reflog delete --rewrite main@{1}",
        ] {
            let out = w.same(&format!("printf '{line}' >> .git/logs/refs/heads/main; {run}; {SHOW}"));
            assert!(out.1.starts_with("exit 0\n"), "{line} {run}: {}", out.1);
        }
    }
}
