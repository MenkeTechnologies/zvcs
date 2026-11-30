//! `git credential-store erase` refuses a pattern with no protocol, host, path
//! or username (credential-store.c:131-141), leaving every file untouched; and
//! the wait for `<file>.lock` is `credentialstore.lockTimeoutMS`
//! (credential-store.c:56-60), named in the refusal.
//!
//! `git credential-cache capability` announces only `authtype`
//! (builtin/credential-cache.c:117-122).
//!
//! zvcs and stock git run in twin `HOME`s; stdout, stderr, exit code and every
//! file under `HOME` (content and mode) are compared. Skipped when no stock git
//! is installed.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_git");

fn home(tag: &str, side: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("zvcs-credstore-{tag}-{side}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".config/git")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join(".git-credentials"), "https://u:p@other.org\n").unwrap();
    std::fs::write(root.join(".config/git/credentials"), "https://x:y@example.com\n").unwrap();
    for f in [".git-credentials", ".config/git/credentials"] {
        std::fs::set_permissions(root.join(f), std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    root
}

/// Every regular file under `dir` except zvcs's own state, with its mode.
fn files(dir: &Path) -> Vec<(String, u32, String)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".zvcs") {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else {
                let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                let rel = p.strip_prefix(dir).unwrap().display().to_string();
                out.push((rel, mode, std::fs::read_to_string(&p).unwrap_or_default()));
            }
        }
    }
    out.sort();
    out
}

fn run(bin: &str, home: &Path, args: &[&str], stdin: &[u8]) -> (String, String, Option<i32>, Vec<(String, u32, String)>) {
    let mut child = Command::new(bin)
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("ZVCS_HOME", home.join(".zvcs"))
        .env("GIT_CEILING_DIRECTORIES", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("XDG_CONFIG_HOME")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
        files(home),
    )
}

#[track_caller]
fn same(tag: &str, setup: impl Fn(&Path), args: &[&str], stdin: &[u8]) {
    let Some(stock) = stock_git() else {
        eprintln!("skipping {tag}: no stock git");
        return;
    };
    let (zh, sh) = (home(tag, "z"), home(tag, "s"));
    setup(&zh);
    setup(&sh);
    assert_eq!(run(BIN, &zh, args, stdin), run(stock, &sh, args, stdin), "{tag}");
    let _ = std::fs::remove_dir_all(&zh);
    let _ = std::fs::remove_dir_all(&sh);
}

/// Empty input, and input naming only a password, erase nothing: both files
/// keep their content and their 0644 mode.
#[test]
fn an_empty_erase_pattern_touches_no_file() {
    same("empty", |_| {}, &["credential-store", "erase"], b"");
    same("password-only", |_| {}, &["credential-store", "erase"], b"password=y\n");
    // A pattern with content still rewrites the file it matches.
    same("host", |_| {}, &["credential-store", "erase"], b"protocol=https\nhost=example.com\n");
}

/// A held lock is waited on for `credentialstore.lockTimeoutMS`, and the
/// refusal names that timeout.
#[test]
fn the_lock_timeout_comes_from_config() {
    let lock = |h: &Path| std::fs::write(h.join(".git-credentials.lock"), "").unwrap();
    let store = b"protocol=https\nhost=a\nusername=u\npassword=p\n";
    same("timeout0", lock, &["-c", "credentialstore.locktimeoutms=0", "credential-store", "store"], store);
    same("timeout-erase", lock, &["-c", "credentialStore.lockTimeoutMS=0", "credential-store", "erase"], b"protocol=https\nhost=other.org\n");
    same("timeout-bad", lock, &["-c", "credentialstore.locktimeoutms=soon", "credential-store", "store"], store);
}

/// `credential-cache capability` needs no daemon and prints the version line
/// and `capability authtype`.
#[test]
fn credential_cache_announces_authtype() {
    same("cache-capability", |_| {}, &["credential-cache", "capability"], b"");
}
