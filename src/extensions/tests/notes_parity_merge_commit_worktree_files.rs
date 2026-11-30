//! `git notes merge --commit` over what the user left in `NOTES_MERGE_WORKTREE`.
//!
//! `notes_merge_commit()` `stat()`s every hex-named entry, writes it with
//! `index_path(…, INDEX_WRITE_OBJECT)` and `add_note()`s the result into a tree
//! `merge_commit()` initialised with `combine_notes_overwrite`
//! (notes-merge.c:711-741, builtin/notes.c:844). zvcs read each file raw and
//! diverged wherever that is not the same thing:
//!
//! * an emptied conflict file is the empty note `e69de29`; zvcs dropped the note;
//! * the regular-file arm runs `convert_to_git()` under the file's path
//!   (object-file.c:996-1003), so `core.autocrlf=true` or `* text=auto` stores LF,
//!   the latter with the `core.safecrlf` warning; zvcs stored the CRLF bytes;
//! * a directory is a gitlink whose HEAD becomes the note, or
//!   `error: '<path>' does not have a commit checked out` and
//!   `fatal: Failed to write blob object from '<path>'` (object-file.c:1014-1016);
//!   zvcs failed with `Is a directory` and exit 1;
//! * a dangling symlink dies with `Failed to stat '<path>'`.
//!
//! The failure line names the worktree through `repo_git_path()`, whose
//! `strbuf_cleanup_path()` (path.c:42-57) drops the `./` a git dir of `.` gives,
//! so run from inside `.git` it reads `Fix conflicts in NOTES_MERGE_WORKTREE`;
//! zvcs printed `./NOTES_MERGE_WORKTREE`.
#![cfg(unix)]

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::path::Path;
use std::process::Command;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// `refs/notes/commits` and `refs/notes/x` both change the note on HEAD and on
/// HEAD~1 from a common base, so a manual merge leaves two conflict files.
const FIXTURE: &str = r#"
set -e
"$GIT" init -q -b main .
for i in 1 2; do echo $i > f; "$GIT" add f; "$GIT" commit -q -m c$i; done
"$GIT" notes add -m base HEAD
"$GIT" notes add -m base1 HEAD~1
"$GIT" update-ref refs/notes/x refs/notes/commits
"$GIT" notes append -m local HEAD
"$GIT" notes append -m local1 HEAD~1
"$GIT" notes --ref=x append -m remote HEAD
"$GIT" notes --ref=x append -m remote1 HEAD~1
"#;

const STATE: &str = r#"; echo "rc=$?"; cd "$TOP"; "$STOCK" for-each-ref; "$STOCK" ls-tree -r refs/notes/commits; ls .git/NOTES_MERGE_WORKTREE; true"#;

fn env<'a>(cmd: &'a mut Command, root: &Path) -> &'a mut Command {
    cmd.env("HOME", root)
        .env("GIT_EDITOR", "true")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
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
        .env_remove("GIT_NOTES_REF")
}

fn sh(root: &Path, dir: &Path, bin: &str, stock: &str, script: &str) -> (String, String, i32) {
    let out = env(&mut Command::new("sh"), root)
        .args(["-c", script])
        .env("GIT", bin)
        .env("STOCK", stock)
        .env("TOP", dir)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn merge_commit_writes_each_worktree_entry_as_index_path_does() {
    let Some(stock) = stock_git() else { return };
    let root = std::env::temp_dir().join(format!("zvcs-notes-merge-wt-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let tmpl = root.join("tmpl");
    std::fs::create_dir_all(&tmpl).unwrap();
    let fixture = sh(&root, &tmpl, stock, stock, FIXTURE);
    assert_eq!(fixture.2, 0, "fixture: {}", fixture.1);
    let wt = ".git/NOTES_MERGE_WORKTREE";
    let hex = "0123456789012345678901234567890123456789";
    for (label, script) in [
        ("empty", format!(r#""$GIT" notes merge x >/dev/null; for f in {wt}/*; do : > $f; done; "$GIT" notes merge -v -v --commit"#)),
        ("autocrlf", format!(r#""$GIT" notes merge x >/dev/null; for f in {wt}/*; do printf 'a\r\nb\r\n' > $f; done; "$GIT" -c core.autocrlf=true notes merge --commit"#)),
        ("textauto", format!(r#""$GIT" notes merge x >/dev/null; echo '* text=auto' > .gitattributes; for f in {wt}/*; do printf 'a\r\n' > $f; done; "$GIT" notes merge --commit"#)),
        ("dir", format!(r#""$GIT" notes merge x >/dev/null; mkdir {wt}/{hex}; "$GIT" notes merge --commit"#)),
        ("symlink", format!(r#""$GIT" notes merge x >/dev/null; ln -s nowhere {wt}/{hex}; "$GIT" notes merge --commit"#)),
        ("gitdir", r#"cd .git && "$GIT" notes merge x"#.to_string()),
    ] {
        let mut seen = Vec::new();
        for (side, bin) in [("zvcs", ZVCS), ("stock", stock)] {
            let dir = root.join(label).join(side);
            std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
            let cp = Command::new("cp").arg("-R").arg(&tmpl).arg(&dir).status().unwrap();
            assert!(cp.success());
            seen.push(sh(&root, &dir, bin, stock, &format!("{script}{STATE}")));
        }
        assert_eq!(seen[0], seen[1], "{label}: {script}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
