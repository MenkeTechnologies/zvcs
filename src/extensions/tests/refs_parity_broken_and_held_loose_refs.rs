//! A loose ref that holds no value is never written over, and a locked one does
//! not keep the others from being packed.
//!
//! `lock_raw_ref()` fails with `reference broken` on a loose file that is neither an
//! object id nor a symbolic ref (refs/files-backend.c:887-959). zvcs read such a file,
//! an empty one left by a crash say, as a missing ref: `update-ref`, `branch` and
//! `commit` replaced it, and deletions removed it, all with exit 0.
//!
//! `pack-refs` prunes each loose ref in its own transaction after `packed-refs` is in
//! place (refs/files-backend.c:1373-1415, :1566-1573); zvcs gave up on all of them.
#![cfg(unix)]

#[path = "support/object_store.rs"]
mod object_store;
#[path = "support/stock_git.rs"]
mod stock_git;

use object_store::World;

/// Shows the refs, their logs and the exit code of what ran before.
const SHOW: &str = "echo \"exit $?\"; cat .git/refs/heads/* .git/logs/refs/heads/* .git/logs/HEAD; ";

#[test]
fn a_broken_loose_ref_is_not_replaced() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "broken-ref", "");
    let date = "export GIT_AUTHOR_DATE='1700009000 +0000' GIT_COMMITTER_DATE='1700009000 +0000'; ";
    for body in ["", "garbage\\n", "1234\\n"] {
        for run in [
            "\"$GIT\" update-ref refs/heads/bad HEAD",
            "\"$GIT\" update-ref --no-deref refs/heads/bad HEAD",
            "\"$GIT\" update-ref -d refs/heads/bad",
            "echo 'create refs/heads/bad HEAD' | \"$GIT\" update-ref --stdin",
            "echo 'update refs/heads/bad HEAD' | \"$GIT\" update-ref --stdin",
            "\"$GIT\" branch -f bad HEAD~1",
            "\"$GIT\" branch -D bad",
        ] {
            let out = w.same(&format!("{date} printf '{body}' > .git/refs/heads/bad; {run}; {SHOW}"));
            assert!(!out.1.contains("exit 0\n"), "{run}: {}", out.1);
        }
    }
    // The branch HEAD is on, behind a packed value: neither may be lost.
    for run in ["\"$GIT\" update-ref HEAD v1", "\"$GIT\" update-ref refs/heads/main v1", "\"$GIT\" update-ref -d refs/heads/main"] {
        let out = w.same(&format!(
            "{date} \"$GIT\" pack-refs --all; : > .git/refs/heads/main; {run}; {SHOW} cat .git/packed-refs"
        ));
        assert!(!out.1.contains("exit 0\n"), "{run}: {}", out.1);
    }
}

#[test]
fn pack_refs_packs_around_a_held_lock() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let w = World::new(stock, "pack-refs-held", "\"$GIT\" branch other; \"$GIT\" branch topic HEAD~1");
    for held in [&["heads/main"][..], &["heads/other", "tags/v1"], &["heads/main", "heads/other", "heads/topic", "tags/v1"]] {
        for args in ["--all", "--all --no-prune"] {
            let locks: String = held.iter().map(|name| format!(": > .git/refs/{name}.lock; ")).collect();
            let out = w.same(&format!(
                "{locks} \"$GIT\" pack-refs {args}; echo $?; cat .git/packed-refs; find .git/refs -type f | sort; \"$GIT\" show-ref -d"
            ));
            assert!(out.1.starts_with("0\n"), "{}", out.1);
        }
    }
}
