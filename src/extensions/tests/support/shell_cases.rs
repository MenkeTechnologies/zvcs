//! Differential shell cases: a fixture is built by stock git, a script then runs with `git` being
//! stock or zvcs, and everything the script leaves behind is compared. Both runs use the same
//! path, one after the other, so messages and recorded paths are comparable as they are.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

/// Helpers every script can call. `age` gives each work tree file an old mtime and refreshes the
/// index, so an entry is stat-clean without being racily so, and a file written afterwards shows.
const PRELUDE: &str = r#"
set -u
age() {
    find . -name .git -prune -o -type f -exec touch -t 202001010000 {} +
    "$STOCK" update-index -q --refresh || :
}
log_hooks() {
    mkdir -p "$("$STOCK" rev-parse --git-common-dir)/hooks"
    for h in post-index-change post-checkout; do
        printf '#!/bin/sh\necho "%s $*" >>"$LOG"\n' "$h" >"$("$STOCK" rev-parse --git-common-dir)/hooks/$h"
        chmod +x "$("$STOCK" rev-parse --git-common-dir)/hooks/$h"
    done
}
"#;

/// One run: what the script printed, how it exited, and the state of the tree below the root.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub files: BTreeMap<String, String>,
    pub index: String,
    pub refs: String,
    pub hooks: String,
}

pub struct Cases<'a> {
    stock: &'a str,
    root: PathBuf,
}

impl<'a> Cases<'a> {
    pub fn new(stock: &'a str, name: &str) -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zvcs-{name}-{}", std::process::id()));
        Cases { stock, root }
    }

    fn sh(&self, git: &str, script: &str, cwd: &Path) -> std::process::Output {
        let bin = self.root.join("bin");
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
        let _ = std::fs::remove_file(bin.join("git"));
        std::os::unix::fs::symlink(git, bin.join("git")).unwrap();
        let mut cmd = Command::new("/bin/sh");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        cmd.arg("-c")
            .arg(format!("{PRELUDE}\n{script}"))
            .current_dir(cwd)
            .stdin(Stdio::null())
            .env("PATH", path)
            .env("STOCK", self.stock)
            .env("LOG", self.root.join("hooklog"))
            .env("HOME", self.root.join("home"))
            .env("ZVCS_HOME", self.root.join("home/zvcs"))
            .env("ZVCS_QUEUED", "1")
            .env("ZVCS_SOCK", self.root.join("no-such-daemon.sock"))
            .env("ZVCS_INDEX_LOCK_WAIT_MS", "50")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
            .env("GIT_CONFIG_VALUE_0", "always")
            .env("GIT_CONFIG_KEY_1", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_1", "false")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@x")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "C")
            .env("GIT_COMMITTER_EMAIL", "c@x")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap()
    }

    /// Build `fixture` in `<root>/w/r` with stock git, run `script` there with `git`.
    pub fn outcome(&self, git: &str, fixture: &str, script: &str) -> Outcome {
        self.clear();
        let work = self.root.join("w/r");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(self.root.join("bin")).unwrap();
        std::fs::create_dir_all(self.root.join("home")).unwrap();
        let made = self.sh(self.stock, fixture, &work);
        assert!(
            made.status.success(),
            "fixture failed: {}",
            String::from_utf8_lossy(&made.stderr)
        );
        let _ = std::fs::remove_file(self.root.join("hooklog"));
        let ran = self.sh(git, script, &work);
        let hooks = std::fs::read_to_string(self.root.join("hooklog")).unwrap_or_default();
        unlock(&self.root.join("w"));
        let listing = self.sh(self.stock, "git ls-files -s -v; git status --porcelain=v2 2>&1", &work);
        let refs = self.sh(self.stock, "cat .git/HEAD; git for-each-ref; cat .git/logs/HEAD", &work);
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        Outcome {
            stdout: text(&ran.stdout),
            stderr: text(&ran.stderr),
            code: ran.status.code(),
            files: snapshot(&self.root.join("w")),
            index: text(&listing.stdout),
            refs: text(&refs.stdout),
            hooks,
        }
    }

    /// Run `script` with both binaries and require the same outcome.
    pub fn same(&self, fixture: &str, script: &str) {
        let stock = self.outcome(self.stock, fixture, script);
        let zvcs = self.outcome(ZVCS, fixture, script);
        assert_eq!(zvcs, stock, "`{script}`: zvcs (left) differs from stock git (right)");
    }

    pub fn zvcs(&self, fixture: &str, script: &str) -> Outcome {
        self.outcome(ZVCS, fixture, script)
    }

    pub fn stock(&self, fixture: &str, script: &str) -> Outcome {
        self.outcome(self.stock, fixture, script)
    }

    fn clear(&self) {
        unlock(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Drop for Cases<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Give every directory its owner bits back, for a fixture that took them away.
fn unlock(dir: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
    if !meta.is_dir() {
        return;
    }
    if meta.mode() & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        unlock(&entry.path());
    }
}

/// Every path below `root`: a link's target, a file's executable bit, content and whether it
/// still has the mtime `age` gave it. Of a git directory only `config` files, which is where a
/// submodule's `core.worktree` lives.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, in_git: bool, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = path.strip_prefix(root).unwrap().display().to_string();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let in_git = in_git || (name == ".git" && meta.is_dir());
            if meta.is_dir() {
                if !in_git {
                    out.insert(rel, "dir".into());
                }
                walk(root, &path, in_git, out);
            } else if meta.file_type().is_symlink() {
                if !in_git {
                    out.insert(rel, format!("link {}", std::fs::read_link(&path).unwrap().display()));
                }
            } else if !in_git {
                let kept = if meta.mtime() < 1_600_000_000 { "kept" } else { "written" };
                let exec = if meta.mode() & 0o100 != 0 { "x" } else { "-" };
                let content = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                out.insert(rel, format!("{kept} {exec} {content:?}"));
            } else if name == "config" {
                out.insert(rel, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, false, &mut out);
    out
}
