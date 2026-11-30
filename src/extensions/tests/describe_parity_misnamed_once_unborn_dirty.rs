//! `git describe` naming one misnamed annotated tag for several arguments, and
//! `--dirty` on an unborn branch.
//!
//! `append_name()` warns `tag '<path>' is externally known as '<tag>'` only while
//! `n->name_checked` is unset and then sets it (builtin/describe.c:304-311); the
//! commit_name lives for the whole process, so `describe A B` that reaches the
//! same misnamed tag from both arguments warns once. zvcs warned per argument.
//!
//! The `--dirty` arm runs `setup_revisions()` over `diff-index --quiet HEAD --`
//! (builtin/describe.c:768-771) before `describe("HEAD", 1)`, so an unborn HEAD
//! dies with `bad revision 'HEAD'` (revision.c:3119-3120); zvcs reached
//! describe()'s `Not a valid object name HEAD`.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::Path;
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// An annotated tag `realname` moved to `refs/tags/othername`, two commits
/// above it, and a plain annotated tag `x` one commit above that.
const FIXTURE: &str = r#"
set -e
"$GIT" init -q -b main .
c() { echo $1 > f; "$GIT" add f; "$GIT" commit -q -m $1; }
c a; "$GIT" tag -a -m renamed realname
"$GIT" update-ref refs/tags/othername refs/tags/realname
"$GIT" tag -d realname >/dev/null
c b; c c; "$GIT" tag -a -m x x
"#;

fn env<'a>(cmd: &'a mut Command, root: &Path) -> &'a mut Command {
    cmd.env("HOME", root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1800000000 +0000")
        .env("GIT_COMMITTER_DATE", "1800000000 +0000")
        .env("ZVCS_HOME", root.join("zvcs-home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
}

fn out(cmd: &mut Command) -> (String, String, i32) {
    let o = cmd.output().unwrap();
    (
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
        o.status.code().unwrap_or(-1),
    )
}

#[test]
fn a_misnamed_tag_warns_once_per_process() {
    let Some(stock) = stock_git() else { return };
    let root = std::env::temp_dir().join(format!("zvcs-describe-misnamed-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let fixture = out(env(&mut Command::new("sh"), &root).args(["-c", FIXTURE]).env("GIT", stock).current_dir(&root));
    assert_eq!(fixture.2, 0, "fixture: {}", fixture.1);
    for args in [
        &["describe", "HEAD~1", "HEAD~2", "HEAD~1"][..],
        &["describe", "--exclude", "x*", "HEAD", "HEAD~2"],
        &["describe", "--all", "HEAD~1", "HEAD~2"],
        &["describe", "--tags", "--long", "HEAD~2", "HEAD~1", "HEAD"],
    ] {
        let z = out(env(&mut Command::new(ZVCS), &root).args(args).current_dir(&root));
        let s = out(env(&mut Command::new(stock), &root).args(args).current_dir(&root));
        assert_eq!(z, s, "{args:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dirty_on_an_unborn_branch_is_a_bad_revision() {
    let Some(stock) = stock_git() else { return };
    let root = std::env::temp_dir().join(format!("zvcs-describe-unborn-dirty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let script = format!("{FIXTURE}\"$GIT\" checkout -q --orphan new\n");
    let fixture = out(env(&mut Command::new("sh"), &root).args(["-c", &script]).env("GIT", stock).current_dir(&root));
    assert_eq!(fixture.2, 0, "fixture: {}", fixture.1);
    for args in [&["describe", "--dirty"][..], &["describe", "--dirty=-x", "--all"], &["describe", "--always", "--dirty"]] {
        let z = out(env(&mut Command::new(ZVCS), &root).args(args).current_dir(&root));
        let s = out(env(&mut Command::new(stock), &root).args(args).current_dir(&root));
        assert_eq!(z, s, "{args:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
