//! `git request-pull` against stock git:
//!
//! * The two `warn:` lines name `$url` as typed: git-request-pull.sh reassigns it
//!   from `git ls-remote --get-url` only after them (:117-143), so
//!   `request-pull v0 origin` warns `No match for commit <id> found at origin`
//!   where zvcs printed the remote's URL.
//! * `head=$(git symbolic-ref -q "$local")` dies with `No such ref: <end>` for an
//!   end that is no valid refname, such as `feat~1` (builtin/symbolic-ref.c:22-27):
//!   `-q` does not silence that `die()`, so the line reaches stderr while the
//!   script goes on to `rev-parse` the end. zvcs printed nothing there.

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
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PAGER", "cat")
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

#[test]
fn warnings_name_the_url_as_typed_and_a_bad_end_reports_the_symref_die() {
    let Some(stock) = stock_git() else {
        return;
    };
    let root = std::env::temp_dir().join(format!("zvcs-request-pull-typed-url-{}", std::process::id()));
    let _guard = Scratch(root.clone());
    std::fs::create_dir_all(&root).unwrap();
    let ok = |dir: &Path, args: &[&str]| {
        let mut full = vec!["-c", "maintenance.auto=false", "-c", "init.defaultBranch=main"];
        full.extend_from_slice(args);
        let (_, err, code) = run(stock, dir, &full);
        assert_eq!(code, 0, "{args:?}: {err}");
    };
    ok(&root, &["init", "-q", "--bare", "pub.git"]);
    ok(&root, &["init", "-q", "wc"]);
    let wc = root.join("wc");
    std::fs::write(wc.join("b"), "b\n").unwrap();
    ok(&wc, &["add", "b"]);
    ok(&wc, &["commit", "-qm", "base"]);
    ok(&wc, &["tag", "v0"]);
    ok(&wc, &["remote", "add", "origin", "../pub.git"]);
    ok(&wc, &["push", "-q", "origin", "main"]);
    ok(&wc, &["checkout", "-q", "-b", "feat"]);
    std::fs::write(wc.join("f"), "f\n").unwrap();
    ok(&wc, &["add", "f"]);
    ok(&wc, &["commit", "-qm", "feat one"]);
    ok(&wc, &["push", "-q", "origin", "feat"]);

    for args in [
        &["request-pull", "v0", "origin"][..],
        &["request-pull", "v0", "../pub.git", "feat~1"],
        &["request-pull", "v0", "origin", "feat^"],
    ] {
        let expected = run(stock, &wc, args);
        let actual = run(ZVCS, &wc, args);
        assert_eq!(actual, expected, "git {args:?}");
    }
}
