//! Runs a shell scenario against stock git and against zvcs and compares everything it leaves:
//! both output streams, the exit status of every step, the refs and their logs, the index, the
//! worktree, the state files under `.git`, and what the hooks logged.
//!
//! A scenario is a `/bin/sh` script. `$GIT` is the git under test, `g <args>` runs it as a step
//! whose status is recorded, and `base`, `conf`, `clean`, `hook` and `hooklog` build fixtures
//! (see [`PRELUDE`]). Every commit has a fixed identity and date.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const PRELUDE: &str = r#"
g() { echo "\$ git $*"; "$GIT" "$@"; echo "rc=$?"; }
c() { printf '%s\n' "$2" > "$1"; "$GIT" add "$1"; "$GIT" commit -qm "$3"; }
lines() { i=1; while [ $i -le $2 ]; do echo "line $i"; i=$((i+1)); done > "$1"; }
edit() { while IFS= read -r l; do if [ "$l" = "$2" ]; then echo "$3"; else echo "$l"; fi; done < "$1" > ../edit.tmp; cat ../edit.tmp > "$1"; }
hook() { printf '#!/bin/sh\n%s\n' "$2" > .git/hooks/$1; chmod +x .git/hooks/$1; }
hooklog() {
    for h in "$@"; do
        case $h in
        reference-transaction) hook $h "while read -r l; do echo \"$h \$1 \$l\" >> ../hooks.log; done" ;;
        *) hook $h "echo \"$h \$*\" >> ../hooks.log" ;;
        esac
    done
}
base() {
    "$GIT" init -q -b main .; mkdir -p .git/hooks
    "$GIT" config maintenance.auto false; "$GIT" config gc.auto 0
    lines f 10; lines g 5; "$GIT" add .; "$GIT" commit -qm base
}
# topic (checked out): t1 edits f, t2 edits g, t3 adds h. main: m1 edits f where t1 does, m2 adds m.
conf() {
    base
    "$GIT" checkout -q -b topic; edit f 'line 2' 'topic 2'; "$GIT" commit -qam t1
    edit g 'line 4' 'topic 4'; "$GIT" commit -qam t2; c h h t3
    "$GIT" checkout -q main; edit f 'line 2' "${M1:-main 2}"; edit f "${M1L:-none}" 'main 9'; "$GIT" commit -qam m1
    c m m m2; "$GIT" checkout -q topic
}
# The same, with m1 editing another line of f.
clean() { M1='line 2' M1L='line 9' conf; }
"#;

/// What one run left behind, by heading.
pub type Left = BTreeMap<String, String>;

/// Run `script` with `bin` in a fresh repository directory and collect what it left.
pub fn run(bin: &str, script: &str) -> Left {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let base = std::env::temp_dir().join(format!(
        "zvcs-scenario-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("repo")).unwrap();
    let base = base.canonicalize().unwrap();
    let repo = base.join("repo");
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{PRELUDE}\n{script}\n"))
        .current_dir(&repo)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT", bin)
        .env("HOME", &base)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", ":")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        // No coordinator, and no long wait for a lock nobody releases.
        .env("ZVCS_HOME", base.join("zhome"))
        .env("ZVCS_SOCK", base.join("no-such-daemon.sock"))
        .env("ZVCS_INDEX_LOCK_WAIT_MS", "50")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let plain = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(base.to_str().unwrap(), "<base>");
    let mut left = Left::new();
    left.insert("stdout".into(), plain(&out.stdout));
    left.insert("stderr".into(), plain(&out.stderr));
    left.insert("status".into(), format!("{:?}", out.status.code()));
    left.insert("hooks.log".into(), plain(&std::fs::read(base.join("hooks.log")).unwrap_or_default()));
    files(&repo, &repo, &mut left);
    let index = Command::new(bin)
        .args(["ls-files", "-s"])
        .current_dir(&repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    left.insert("index".into(), plain(&index.stdout));
    let _ = std::fs::remove_dir_all(&base);
    left
}

/// Every file below `dir` but the ones that are the implementation's own business: objects,
/// the index file and its shared halves, hooks, the template files and the fixture's config.
fn files(repo: &Path, dir: &Path, left: &mut Left) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        let name = path.strip_prefix(repo).unwrap().to_str().unwrap().to_owned();
        if matches!(
            name.as_str(),
            ".git/objects" | ".git/hooks" | ".git/info" | ".git/index" | ".git/description" | ".git/config" | ".git/branches"
        ) || name.starts_with(".git/sharedindex.")
        {
            continue;
        }
        match path.is_dir() {
            true => files(repo, &path, left),
            false => {
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                left.insert(name, text);
            }
        }
    }
}

/// Assert that `script` ends the same under `stock` and `zvcs`, and give back what it left.
pub fn same(stock: &str, zvcs: &str, script: &str) -> Left {
    let want = run(stock, script);
    let got = run(zvcs, script);
    let mut report = String::new();
    for name in want.keys().chain(got.keys().filter(|k| !want.contains_key(*k))) {
        if want.get(name) != got.get(name) {
            report += &format!("--- {name}\nstock: {:#?}\nzvcs:  {:#?}\n", want.get(name), got.get(name));
        }
    }
    assert!(report.is_empty(), "{script}\n{report}");
    want
}
