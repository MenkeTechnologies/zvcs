//! A pick or revert that came out empty hands over to a `git commit` child (sequencer.c:1123-1186),
//! which has work of its own ahead of its refusal: it reads the configuration of `git commit`
//! (builtin/commit.c:1808), validates `commit.cleanup`
//! (sequencer.c:685-701) and writes the index with its cache tree brought up to date
//! (builtin/commit.c:482-491).
#![cfg(unix)]

#[path = "support/scenario.rs"]
mod scenario;
#[path = "support/stock_git.rs"]
mod stock_git;

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// `both` already has what `side` changes, next to a change of its own on another line.
const FIXTURE: &str = r#"
base
"$GIT" checkout -q -b side; edit f 'line 3' three; "$GIT" commit -qam side
"$GIT" checkout -q main; edit f 'line 3' three; edit f 'line 9' nine; "$GIT" commit -qam both
"#;

/// The same for a revert: `p` is undone by the commit after it.
const REVERTED: &str = r#"
base
edit f 'line 3' three; "$GIT" commit -qam p; "$GIT" tag p
edit f three 'line 3'; edit f 'line 9' nine; "$GIT" commit -qam both
"#;

#[test]
fn a_strategy_pick_that_is_empty_leaves_a_cache_tree() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let script = format!("{FIXTURE}g cherry-pick --strategy=resolve side\ngrep -c TREE .git/index");
    let left = scenario::same(stock, BIN, &script);
    assert!(left["stdout"].ends_with("rc=1\n1\n"), "{left:?}");
}

#[test]
fn an_empty_pick_refuses_an_unknown_commit_cleanup() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for option in ["--cleanup=scissors", "-x", "-s"] {
        let script = format!("{FIXTURE}g -c commit.cleanup=bogus cherry-pick {option} side");
        let left = scenario::same(stock, BIN, &script);
        assert!(left["stderr"].contains("fatal: Invalid cleanup mode bogus"), "{left:?}");
    }
    // `--cleanup=verbatim` is passed to the child, so the configuration is not looked at.
    let left = scenario::same(stock, BIN, &format!("{FIXTURE}g -c commit.cleanup=bogus cherry-pick side"));
    assert!(!left["stderr"].contains("fatal:"), "{left:?}");
}

#[test]
fn an_empty_revert_refuses_an_unknown_commit_cleanup() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for option in ["--cleanup=whitespace", "-s"] {
        let script = format!("{REVERTED}g -c commit.cleanup=bogus revert --no-edit {option} p");
        let left = scenario::same(stock, BIN, &script);
        assert!(left["stderr"].contains("fatal: Invalid cleanup mode bogus"), "{left:?}");
    }
}

#[test]
fn the_commit_child_refuses_a_setting_the_pick_does_not_read() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for setting in ["diff.relative=abc", "status.short=abc"] {
        for (fixture, command) in [(FIXTURE, "cherry-pick side"), (REVERTED, "revert --no-edit p")] {
            let left = scenario::same(stock, BIN, &format!("{fixture}g -c {setting} {command}"));
            assert!(left["stderr"].contains("fatal: bad boolean config value 'abc'"), "{left:?}");
        }
        let script = format!("conf\n\"$GIT\" cherry-pick main~1\necho r >f\n\"$GIT\" add f\ng -c {setting} cherry-pick --continue");
        let left = scenario::same(stock, BIN, &script);
        assert!(left["stderr"].contains("fatal: bad boolean config value 'abc'"), "{left:?}");
    }
}

#[test]
fn rebase_continue_stops_when_its_commit_child_refuses_a_setting() {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    let script = "conf\n\"$GIT\" rebase main\necho r >f\n\"$GIT\" add f\ng -c diff.relative=abc rebase --continue\ng rebase --continue";
    let left = scenario::same(stock, BIN, script);
    assert!(left["stderr"].contains("error: could not commit staged changes."), "{left:?}");
}
