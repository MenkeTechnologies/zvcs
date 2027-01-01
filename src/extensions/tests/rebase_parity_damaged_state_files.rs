//! `git rebase --continue|--skip|--abort` over a state directory whose `head-name`, `onto` or
//! `orig-head` is missing or wrong: `read_basic_state()` (builtin/rebase.c:439-472) says which
//! file it is and the command exits 1. `--skip` has discarded the stopped commit by then
//! (:1385-1396), and `--quit` reads none of the three.
#![cfg(unix)]

#[path = "support/scenario.rs"]
mod scenario;
#[path = "support/stock_git.rs"]
mod stock_git;

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn damaged(backend: &str, dir: &str) {
    let Some(stock) = stock_git::stock_git_at_least((2, 56, 0)) else { return };
    for damage in [
        "rm .git/$D/head-name",
        "rm .git/$D/onto",
        "rm .git/$D/orig-head",
        "echo zzz > .git/$D/onto",
        "\"$GIT\" rev-parse 'HEAD^{tree}' > .git/$D/orig-head",
    ] {
        for action in ["--abort", "--skip", "--quit", "--continue"] {
            let resolve = if action == "--continue" { "echo r > f; \"$GIT\" add f;" } else { "" };
            let script = format!("conf; g rebase {backend} main; D={dir}; {resolve} {damage}; g rebase {action}");
            let left = scenario::same(stock, BIN, &script);
            let refused = left["stdout"].ends_with("rc=1\n");
            assert_eq!(refused, action != "--quit", "{script}: {left:?}");
        }
    }
}

#[test]
fn merge_backend() {
    damaged("--merge", "rebase-merge");
}

#[test]
fn apply_backend() {
    damaged("--apply", "rebase-apply");
}
