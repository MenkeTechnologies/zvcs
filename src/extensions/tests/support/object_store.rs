//! A repository with many packs, and one command run on a copy of it by stock
//! and by zvcs: exit code, both streams and every file below `.git/objects`,
//! mode and bytes, have to agree.
//!
//! Every pack and loose object carries a pinned mtime, and both binaries work in
//! a directory of the same path, one after the other, so a message that spells
//! an absolute path compares as it is.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const ZVCS: &str = env!("CARGO_BIN_EXE_git");

pub struct World {
    root: PathBuf,
    stock: &'static str,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = Command::new("chmod").args(["-R", "u+rwx"]).arg(&self.root).status();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// What a run leaves: exit code, stdout, stderr and the files below `.git/objects`.
pub type Outcome = (i32, String, String, BTreeMap<String, (u32, Vec<u8>)>);

fn shell(git: &str, dir: &Path, script: &str) -> (i32, String, String) {
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("GIT", git)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
}

fn files(dir: &Path, below: &Path, out: &mut BTreeMap<String, (u32, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            files(&path, below, out);
            continue;
        }
        let name = path.strip_prefix(below).unwrap().to_string_lossy().into_owned();
        // The order of its lines is the order of `struct packed_git` addresses.
        if name == "info/packs" {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap_or_default();
        out.insert(name, (meta.permissions().mode() & 0o777, bytes));
    }
}

impl World {
    /// Seven packs of a growing history whose files delta against one another,
    /// with a duplicated object, then a stretch of loose objects nothing
    /// reaches. `extra` runs last in the fixture, with `$GIT` the stock git.
    pub fn new(stock: &'static str, tag: &str, extra: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zvcs-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let base = root.join("base");
        std::fs::create_dir_all(&base).unwrap();
        let w = World { root, stock };
        let script = format!(
            r#"set -e
"$GIT" init -q -b main
"$GIT" config pack.threads 1
"$GIT" config maintenance.auto false
t=1700000000
body() {{ i=0; while [ $i -lt 60 ]; do echo "line $i of $1, number $((i * i))"; i=$((i + 1)); done; }}
commit() {{ t=$((t + 60)); GIT_AUTHOR_DATE="$t +0000" GIT_COMMITTER_DATE="$t +0000" "$GIT" commit -q -m "$1"; }}
mkdir src doc
n=1
while [ $n -le 7 ]; do
    body common > src/main.c; echo "change $n" >> src/main.c
    body common > doc/main.c; echo "doc $n" >> doc/main.c
    m=0; while [ $m -lt $((n * n)) ]; do echo "$n.$m" > src/f$m; m=$((m + 1)); done
    "$GIT" add . ; commit "c$n"
    "$GIT" repack -q -d
    n=$((n + 1))
done
GIT_COMMITTER_DATE="$t +0000" "$GIT" tag -a -m v1 v1
"$GIT" rev-parse HEAD:src/main.c HEAD | "$GIT" pack-objects -q .git/objects/pack/pack >/dev/null
"$GIT" checkout -q -b gone
for k in 1 2 3; do body common > src/main.c; echo "gone $k" >> src/main.c; "$GIT" add .; commit "g$k"; done
"$GIT" checkout -q main
"$GIT" branch -q -D gone
"$GIT" reflog expire --expire=now --expire-unreachable=now --all
n=0
for p in .git/objects/pack/*.pack; do
    touch -t 20200101000$n "${{p%.pack}}".*
    n=$((n + 1))
done
find .git/objects/?? -type f -exec touch -t 202006010000 {{}} +
{extra}
"#
        );
        let out = shell(stock, &w.root.join("base"), &script);
        assert_eq!(out.0, 0, "fixture: {out:?}");
        w
    }

    fn run(&self, git: &str, script: &str) -> Outcome {
        let copy = self.root.join("copy");
        let _ = Command::new("chmod").args(["-R", "u+rwx"]).arg(&copy).stderr(std::process::Stdio::null()).status();
        let _ = std::fs::remove_dir_all(&copy);
        let ok = Command::new("cp").arg("-Rp").arg(self.root.join("base")).arg(&copy).status().unwrap();
        assert!(ok.success());
        let (code, out, err) = shell(git, &copy, script);
        let _ = Command::new("chmod").args(["-R", "u+rwX"]).arg(copy.join(".git/objects/pack")).status();
        let mut store = BTreeMap::new();
        let objects = copy.join(".git/objects");
        files(&objects, &objects, &mut store);
        for (_, (mode, _)) in store.iter_mut() {
            *mode &= 0o577;
        }
        (code, out, err, store)
    }

    /// Run `script` for both binaries, `$GIT` naming the one at hand, and compare.
    /// Answers with what stock did.
    pub fn same(&self, script: &str) -> Outcome {
        let s = self.run(self.stock, script);
        let z = self.run(ZVCS, script);
        assert_eq!((&z.0, &z.1, &z.2), (&s.0, &s.1, &s.2), "{script}");
        let names = |o: &Outcome| o.3.iter().map(|(n, (mode, _))| format!("{mode:o} {n}")).collect::<Vec<_>>();
        assert_eq!(names(&z), names(&s), "{script}");
        for (name, (_, bytes)) in &s.3 {
            assert!(z.3[name].1 == *bytes, "{script}: {name} differs");
        }
        s
    }
}

/// How many files of the store end in `ext`.
pub fn count(outcome: &Outcome, ext: &str) -> usize {
    outcome.3.keys().filter(|name| name.ends_with(ext)).count()
}
