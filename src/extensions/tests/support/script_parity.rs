//! Runs one shell script over two identical repositories, with `git` first as zvcs and then as
//! stock git 2.56 or later, and compares everything the script printed and its exit status.
//!
//! A file using this includes `stock_git.rs` as `mod stock_git` as well.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(bin: &str, root: &Path, script: &str) -> String {
    let home = root.join("home");
    let work = root.join("work");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    // `git` is a function, so that the message prefix is the same whatever the binary is called.
    let script = format!("git() {{ \"$BIN\" \"$@\"; }}\ngit init -q -b main . || exit 99\n{script}");
    let out = Command::new("/bin/sh")
        .args(["-c", &script])
        .current_dir(&work)
        .stdin(Stdio::null())
        .env_clear()
        .env("BIN", bin)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("ZVCS_HOME", &home)
        .env("LC_ALL", "C")
        .env("TERM", "dumb")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_CEILING_DIRECTORIES", root)
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    // Bytes that are not ASCII text are shown escaped, so that they compare as they are.
    let show = |bytes: &[u8]| {
        let text = bytes.escape_ascii().to_string();
        text.replace("\\n", "\n").replace("\\'", "'").replace("\\\"", "\"")
    };
    format!(
        "--- stdout\n{}--- stderr\n{}--- {:?}\n",
        show(&out.stdout),
        show(&out.stderr),
        out.status.code()
    )
}

/// What `script` prints with zvcs, once it is known to print the same with stock git. Without a
/// stock git of 2.56 or later only the former runs.
pub fn same_as_stock(tag: &str, script: &str) -> String {
    let base = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("zvcs-script-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let scratch = Scratch(base);
    // Both run at the same path, one after the other, so that no message differs by it.
    let root = scratch.0.join("r");
    let ours = run(env!("CARGO_BIN_EXE_git"), &root, script);
    let Some(stock) = super::stock_git::stock_git_at_least((2, 56, 0)) else {
        return ours;
    };
    std::fs::remove_dir_all(&root).unwrap();
    let theirs = run(stock, &root, script);
    assert!(ours == theirs, "{tag}: zvcs (left) and stock git differ\n{ours}\n======\n{theirs}");
    ours
}
