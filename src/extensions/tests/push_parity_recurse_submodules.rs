//! `push --recurse-submodules` (transport.c:1529-1607, submodule.c:1082-1256).
//!
//! zvcs refused `on-demand` and `only` when a submodule had anything to push, and looked for
//! unpushed submodule commits in the pushed tips alone, so one a later commit replaced went
//! unnoticed.

#[path = "support/stock_git.rs"]
mod stock_git;
#[path = "support/transport_pair.rs"]
mod transport_pair;

use transport_pair::Pair;

/// `super` with the submodule `sub`, both with a commit their remotes lack.
fn superproject(name: &str) -> Option<Pair> {
    let p = Pair::new(name)?;
    for bare in ["sub.git", "super.git"] {
        p.setup("", &["init", "-q", "--bare", bare]);
    }
    p.setup("", &["init", "-q", "seed"]);
    p.commit("seed", "s", "one\n");
    p.setup("seed", &["push", "-q", "../sub.git", "main"]);
    p.setup("", &["init", "-q", "super"]);
    p.setup("super", &["remote", "add", "origin", "../super.git"]);
    p.setup("super", &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", "../sub.git", "sub"]);
    p.setup("super", &["commit", "-q", "-m", "add"]);
    p.setup("super", &["push", "-q", "origin", "main"]);
    bump(&p, "two\n");
    Some(p)
}

fn bump(p: &Pair, content: &str) {
    p.commit("super/sub", "s", content);
    p.setup("super", &["commit", "-q", "-a", "-m", "bump"]);
}

fn same_push(p: &Pair, args: &[&str]) -> i32 {
    let ran = p.same_unordered("super", args);
    for repo in ["super.git", "sub.git", "super", "super/sub"] {
        p.same_repository(repo);
    }
    ran.code
}

#[test]
fn on_demand_pushes_the_submodule_first() {
    let Some(p) = superproject("push-on-demand") else { return };
    assert_eq!(same_push(&p, &["push", "-n", "--recurse-submodules=on-demand", "origin", "main"]), 0);
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=on-demand", "origin", "main"]), 0);
    // Nothing is left.
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=on-demand", "origin", "main"]), 0);
}

#[test]
fn only_leaves_the_superproject_alone() {
    let Some(p) = superproject("push-only") else { return };
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=only", "origin", "main"]), 0);
    assert_eq!(same_push(&p, &["push", "--porcelain", "--recurse-submodules=only", "origin", "main"]), 0);
    bump(&p, "three\n");
    assert_eq!(same_push(&p, &["-c", "push.recurseSubmodules=only", "push", "-q", "origin", "main"]), 0);
}

#[test]
fn check_sees_a_commit_a_later_one_replaced() {
    let Some(p) = superproject("push-check") else { return };
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=check", "origin", "main"]), 128);
    // The tip names the pushed commit again; the one before it does not.
    p.setup("super/sub", &["checkout", "-q", "HEAD~1"]);
    p.setup("super", &["commit", "-q", "-a", "-m", "back"]);
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=check", "origin", "main"]), 128);
}

#[test]
fn a_submodule_that_cannot_be_pushed_ends_the_push() {
    let Some(p) = superproject("push-sub-fails") else { return };
    // `push-check` finds no such branch in the submodule.
    p.setup("super", &["branch", "other"]);
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=on-demand", "origin", "other"]), 128);
    // The push itself is refused.
    p.setup("sub.git", &["config", "transfer.hideRefs", "refs/heads"]);
    assert_eq!(same_push(&p, &["push", "--recurse-submodules=on-demand", "origin", "main"]), 128);
}
