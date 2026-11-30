//! `git daemon --inetd` reads exactly one pkt-line request off stdin
//! (`packet_read()`, pkt-line.c) and leaves the rest of stdin to the service it
//! runs, so a client's flush after the advertisement reaches `upload-pack`
//! (exit 0). A request it cannot read is a `die()`, which under the default
//! syslog destination is `daemon_die()`: exit 1, nothing on stderr
//! (daemon.c:142-146, :1427-1429).
//!
//! `--interpolated-path=` expands `%H`, `%P` and `%D` from the request's
//! `host=` attribute (daemon.c:190-231, :590-621), and `--access-hook=` runs
//! with the service, path, host and port and refuses with its first output
//! line (daemon.c:311-366).
//!
//! zvcs and stock git run the same request in twin fixtures; stdout (with the
//! `agent=` version normalised), stderr, exit code and what the hook was given
//! are compared. Skipped when no stock git is installed.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// `<root>/r.git` and `<root>/vhost/9418/r.git`, both bare clones of a
/// one-commit repository with pinned dates.
fn fixture(stock: &str, tag: &str, side: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("zvcs-daemon-inetd-{tag}-{side}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let st = Command::new(stock)
            .args(["-c", "init.defaultBranch=main", "-c", "maintenance.auto=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "C")
            .env("GIT_COMMITTER_EMAIL", "c@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .output()
            .unwrap();
        assert!(st.status.success(), "{args:?}: {}", String::from_utf8_lossy(&st.stderr));
    };
    git(&root, &["init", "-q", "src"]);
    std::fs::write(root.join("src/f"), "a\n").unwrap();
    git(&root.join("src"), &["add", "f"]);
    git(&root.join("src"), &["commit", "-qm", "one"]);
    git(&root, &["clone", "-q", "--bare", "src", "r.git"]);
    std::fs::create_dir_all(root.join("vhost/9418")).unwrap();
    git(&root, &["clone", "-q", "--bare", "src", "vhost/9418/r.git"]);
    root
}

/// One pkt-line.
fn pkt(payload: &[u8]) -> Vec<u8> {
    let mut out = format!("{:04x}", payload.len() + 4).into_bytes();
    out.extend_from_slice(payload);
    out
}

fn run(bin: &str, root: &Path, args: &[String], stdin: &[u8]) -> (String, String, Option<i32>, String) {
    let mut child = Command::new(bin)
        .arg("daemon")
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("ZVCS_HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    let root_s = root.display().to_string();
    let norm = |b: &[u8]| {
        let s = String::from_utf8_lossy(b).replace(&root_s, "<ROOT>");
        // The version is the oracle's own, not a behaviour (agent=git/2.56.x).
        let mut out = String::new();
        let mut rest = s.as_str();
        while let Some(at) = rest.find("agent=git/") {
            out.push_str(&rest[..at + "agent=git/".len()]);
            rest = &rest[at + "agent=git/".len()..];
            let end = rest.find(|c: char| c == ' ' || c == '\n' || c == '\0').unwrap_or(rest.len());
            out.push_str("VER");
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    };
    let hook_log = std::fs::read_to_string(root.join("hook.log")).unwrap_or_default().replace(&root_s, "<ROOT>");
    (norm(&out.stdout), norm(&out.stderr), out.status.code(), hook_log)
}

#[track_caller]
fn same(tag: &str, args: &[&str], stdin: &[u8]) {
    let Some(stock) = stock_git() else {
        eprintln!("skipping {tag}: no stock git");
        return;
    };
    let (zr, sr) = (fixture(stock, tag, "z"), fixture(stock, tag, "s"));
    let args_for = |root: &Path| -> Vec<String> {
        args.iter().map(|a| a.replace("<ROOT>", &root.display().to_string())).collect()
    };
    let hook = "#!/bin/sh\necho \"$@\" >>\"$HOME/hook.log\"\ncase \"$6\" in 2) printf '  go away\\nsecond line\\n'; exit 1;; esac\n";
    for r in [&zr, &sr] {
        let path = r.join("hook");
        std::fs::write(&path, hook).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ours = run(BIN, &zr, &args_for(&zr), stdin);
    let theirs = run(stock, &sr, &args_for(&sr), stdin);
    assert_eq!(ours, theirs, "{tag}: (stdout, stderr, code, hook log)");
    let _ = std::fs::remove_dir_all(&zr);
    let _ = std::fs::remove_dir_all(&sr);
}

/// The flush after the request is `upload-pack`'s to read: it ends the
/// negotiation and the daemon exits 0 with the advertisement on stdout.
#[test]
fn the_flush_after_the_request_reaches_the_service() {
    let mut req = pkt(b"git-upload-pack /r.git\0host=localhost\0");
    req.extend_from_slice(b"0000");
    same("flush", &["--inetd", "--export-all", "--base-path=<ROOT>"], &req);
}

/// A request that cannot be read dies: exit 1 and silence under syslog, the
/// `fatal:` line and exit 128 under `--log-destination=stderr`.
#[test]
fn an_unreadable_request_dies() {
    let base = ["--inetd", "--export-all", "--base-path=<ROOT>"];
    same("empty", &base, b"");
    same("bad-length", &base, b"zzzz");
    same("short", &base, b"0030git-upload-pack");
    let stderr = ["--inetd", "--export-all", "--base-path=<ROOT>", "--log-destination=stderr"];
    same("bad-length-stderr", &stderr, b"zzzz");
    same("short-stderr", &stderr, b"0030git-upload-pack");
    same("bracket", &base, &pkt(b"git-upload-pack /r.git\0host=[::1\0"));
}

/// `%H` is the lower-cased host and `%P` its port; without a `host=`
/// attribute the path is taken as given.
#[test]
fn interpolated_path_expands_the_host_attribute() {
    let args = ["--inetd", "--export-all", "--informative-errors", "--interpolated-path=<ROOT>/%H/%P%D"];
    let mut req = pkt(b"git-upload-pack /r.git\0host=VHost:9418\0");
    req.extend_from_slice(b"0000");
    same("interp", &args, &req);
    same("interp-nohost", &args, &pkt(b"git-upload-pack /r.git\0"));
    same("interp-relative", &args, &pkt(b"git-upload-pack r.git\0host=vhost:9418\0"));
}

/// The hook sees the service, the path, the host and the port; a failing hook
/// refuses with its first output line, left-trimmed.
#[test]
fn the_access_hook_decides() {
    let mut allow = pkt(b"git-upload-pack /r.git\0host=localhost:1\0");
    allow.extend_from_slice(b"0000");
    let deny = pkt(b"git-upload-pack /r.git\0host=localhost:2\0");
    let args = ["--inetd", "--export-all", "--base-path=<ROOT>", "--access-hook=<ROOT>/hook"];
    same("hook-allow", &args, &allow);
    same("hook-deny", &args, &deny);
    let informative = ["--inetd", "--export-all", "--base-path=<ROOT>", "--informative-errors", "--access-hook=<ROOT>/hook"];
    same("hook-deny-informative", &informative, &deny);
}
