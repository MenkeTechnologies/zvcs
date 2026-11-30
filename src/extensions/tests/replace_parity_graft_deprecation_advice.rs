//! `git replace --graft` parsing its commit with a graft file present.
//!
//! `lookup_commit_reference()` parses the commit, and `parse_commit_buffer()`
//! looks it up in the graft table (commit.c:554); the first lookup runs
//! `prepare_commit_graft()` -> `read_graft_file()`, which prints the
//! `Support for <GIT_DIR>/info/grafts is deprecated` advice and one
//! `bad graft data` error per malformed line (commit.c:287-314). A tree argument
//! is never parsed as a commit, so it reads no graft file.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::{Path, PathBuf};
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// Four commits `c1`..`c4` touching `f1`..`f4`.
const FIXTURE: &str = r#"
set -e
t=1700000000
c() { t=$((t+3600)); GIT_AUTHOR_DATE="@$t +0000" GIT_COMMITTER_DATE="@$t +0000" "$GIT" -c maintenance.auto=false commit -q -m "$1"; }
"$GIT" init -q -b main .
for i in 1 2 3 4; do echo $i > f$i; "$GIT" add f$i; c c$i; done
"#;

struct Twin {
    root: PathBuf,
}

impl Drop for Twin {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Twin {
    fn new(stock: &str, label: &str) -> Twin {
        let root = std::env::temp_dir().join(format!("zvcs-replace-graftadv-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for side in ["stock", "zvcs"] {
            let dir = root.join(side);
            std::fs::create_dir_all(&dir).unwrap();
            let out = env(&mut Command::new("sh"), &root)
                .args(["-c", FIXTURE])
                .env("GIT", stock)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "fixture: {}", String::from_utf8_lossy(&out.stderr));
        }
        Twin { root }
    }

    fn sh(&self, bin: &str, side: &str, script: &str) -> (String, String, i32) {
        let out = env(&mut Command::new("sh"), &self.root)
            .args(["-c", script])
            .env("GIT", bin)
            .env("STOCK", stock_git().unwrap())
            .current_dir(self.root.join(side))
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        )
    }

    /// The script's output and the refs and graft file it left, read back with
    /// stock git.
    fn same(&self, stock: &str, script: &str) {
        let state = r#"; echo "rc=$?"; "$STOCK" for-each-ref; cat .git/info/grafts 2>/dev/null; true"#;
        let script = format!("{script}{state}");
        assert_eq!(self.sh(ZVCS, "zvcs", &script), self.sh(stock, "stock", &script), "{script}");
    }
}

fn env<'a>(cmd: &'a mut Command, root: &Path) -> &'a mut Command {
    cmd.env("HOME", root)
        .env("GIT_EDITOR", "true")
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
        .env_remove("GIT_NO_REPLACE_OBJECTS")
        .env_remove("XDG_CONFIG_HOME")
}

#[test]
fn graft_reads_the_graft_file_when_it_parses_the_commit() {
    let Some(stock) = stock_git() else { return };
    let t = Twin::new(stock, "advice");
    let grafts = r#"printf '%s %s\n' "$("$STOCK" rev-parse HEAD~1)" "$("$STOCK" rev-parse HEAD~3)" > .git/info/grafts; "#;
    t.same(stock, &format!(r#"{grafts}"$GIT" replace --graft HEAD"#));
    t.same(stock, &format!(r#"{grafts}"$GIT" replace -f --graft HEAD HEAD~2"#));
    t.same(stock, &format!(r#"{grafts}"$GIT" replace --graft "$("$STOCK" rev-parse HEAD^{{tree}})""#));
    t.same(stock, &format!(r#"{grafts}"$GIT" -c advice.graftFileDeprecated=false replace -f --graft HEAD"#));
    t.same(stock, &format!(r#"{grafts}echo bogus >> .git/info/grafts; "$GIT" replace -f --graft HEAD"#));
}
