//! `git credential` speaks the whole of credential.c's protocol: `capability[]`
//! announcements and the legs they reach (`credential_has_capability()`,
//! credential.c:296-312), `authtype`/`credential`/`ephemeral`, `state[]` handed
//! from one helper to the next and back out (`credential_next_state()`),
//! `continue`, `wwwauth[]`, `quit`, `password_expiry_utc`, and the `die()`s and
//! the `BUG()` that `credential_read()` and `credential_write_item()` raise.
//!
//! Each case runs the same invocation through zvcs and stock git in twin
//! `HOME`s and compares stdout, stderr, exit code and what the helpers were
//! sent (each helper appends its stdin to `$HOME/log`). Skipped when no stock
//! git is installed.

#[path = "support/stock_git.rs"]
mod stock_git;
use stock_git::stock_git;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_git");

/// A helper that records the operation and its stdin, then answers with `$2`
/// lines (the function body's `printf`).
fn logging_helper(answer: &str) -> String {
    format!(
        "credential.helper=!f() {{ echo \"== $1\" >>\"$HOME/log\"; cat >>\"$HOME/log\"; printf '{answer}'; }}; f"
    )
}

fn home(tag: &str, side: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("zvcs-credproto-{tag}-{side}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root.canonicalize().unwrap()
}

/// stdout, stderr, exit code and the helper log of one run.
fn run(bin: &str, home: &Path, config: &[&str], args: &[&str], stdin: &[u8]) -> (String, String, Option<i32>, String) {
    let mut cmd = Command::new(bin);
    for c in config {
        cmd.arg("-c").arg(c);
    }
    let mut child = cmd
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("ZVCS_HOME", home)
        .env("GIT_CEILING_DIRECTORIES", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    let log = std::fs::read_to_string(home.join("log")).unwrap_or_default();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
        log,
    )
}

#[track_caller]
fn same(tag: &str, config: &[&str], args: &[&str], stdin: &[u8]) {
    let Some(stock) = stock_git() else {
        eprintln!("skipping {tag}: no stock git");
        return;
    };
    let (zh, sh) = (home(tag, "z"), home(tag, "s"));
    let ours = run(BIN, &zh, config, args, stdin);
    let theirs = run(stock, &sh, config, args, stdin);
    assert_eq!(ours, theirs, "{tag}: (stdout, stderr, code, helper log)");
    let _ = std::fs::remove_dir_all(&zh);
    let _ = std::fs::remove_dir_all(&sh);
}

/// A caller that announces `authtype` and `state` gets them back only when the
/// helper announced them too; the helper is sent the caller's `state[]` and
/// its own `state[]`, `continue` and `ephemeral` come back out.
#[test]
fn capabilities_reach_the_helper_and_the_response() {
    let both = logging_helper(
        "capability[]=authtype\\ncapability[]=state\\nauthtype=Bearer\\ncredential=tok\\nstate[]=h:1\\ncontinue=1\\nephemeral=1\\n",
    );
    let authtype_only = logging_helper("capability[]=authtype\\nauthtype=Bearer\\ncredential=tok\\nstate[]=h:1\\n");
    let input = b"capability[]=authtype\ncapability[]=state\nprotocol=https\nhost=example.com\nstate[]=c:1\nwwwauth[]=Basic realm=\"x\"\n";
    same("both", &[&both], &["credential", "fill"], input);
    same("authtype", &[&authtype_only], &["credential", "fill"], input);
    // The caller never announced anything: the helper's `credential` is not passed
    // on, and with no username the fill is not complete.
    same("silent", &[&both], &["credential", "fill"], b"protocol=https\nhost=example.com\n");
}

/// `approve` and `reject` set every capability for the helper leg, so the
/// helper's stdin carries what the caller announced; a credential with only a
/// `credential` (no username/password) is still stored.
#[test]
fn approve_and_reject_forward_the_announced_capabilities() {
    let helper = logging_helper("");
    let input = b"capability[]=authtype\nprotocol=https\nhost=example.com\nauthtype=Bearer\ncredential=tok\nstate[]=s:1\n";
    same("approve", &[&helper], &["credential", "approve"], input);
    same("reject", &[&helper], &["credential", "reject"], input);
}

/// `quit` is read from the caller as well as from a helper, and stops the
/// helper loop after the first helper that did not complete the credential.
#[test]
fn quit_stops_after_the_first_incomplete_helper() {
    let first = logging_helper("username=a\\n");
    let second = logging_helper("username=b\\npassword=c\\n");
    same("quit-input", &[&first, &second], &["credential", "fill"], b"protocol=https\nhost=example.com\nquit=1\n");
    same("quit-helper", &[&logging_helper("quit=true\\n"), &second], &["credential", "fill"], b"protocol=https\nhost=example.com\n");
    same("quit-bad", &[&first], &["credential", "fill"], b"protocol=https\nhost=example.com\nquit=maybe\n");
}

/// A password whose `password_expiry_utc` has passed is cleared and the next
/// helper asked; a valid expiry and `oauth_refresh_token` are printed.
#[test]
fn an_expired_password_is_dropped() {
    let expired = logging_helper("username=u\\npassword=old\\npassword_expiry_utc=5\\n");
    let fresh = logging_helper("username=u\\npassword=new\\npassword_expiry_utc=9999999999\\noauth_refresh_token=rt\\n");
    same("expired", &[&expired, &fresh], &["credential", "fill"], b"protocol=https\nhost=example.com\n");
}

/// `credential_read()`'s refusals: a line with no `=` from the caller dies, the
/// same line from a helper only ends that helper's answer; a carriage return in
/// a value dies when it is written.
#[test]
fn invalid_lines_and_carriage_returns() {
    let garbage = logging_helper("username=g\\nnonsense\\npassword=p\\n");
    let answer = logging_helper("username=u\\npassword=p\\n");
    same("bad-input", &[&answer], &["credential", "fill"], b"protocol=https\nbogus\nhost=example.com\n");
    same("bad-helper", &[&garbage, &answer], &["credential", "fill"], b"protocol=https\nhost=example.com\n");
    same("cr", &[], &["credential", "fill"], b"protocol=https\nhost=x\nusername=u\npassword=p\rx\n");
}

/// A complete credential is echoed without consulting config, so one with no
/// `host` reaches `credential_write_item()`'s `BUG()` (exit 134).
#[test]
fn a_complete_credential_without_host_is_a_bug() {
    same("bug", &[], &["credential", "fill"], b"protocol=https\nusername=u\npassword=p\n");
}

/// `credential_apply_config()`: a pattern `url_normalize()` refuses is read as a
/// partial url, and one with a newline is skipped with a warning; a valueless
/// `credential.helper` is `config_error_nonbool()`.
#[test]
fn partial_url_patterns_and_valueless_keys() {
    same(
        "partial",
        &["credential.example.com.username=pu", &logging_helper("password=p\\n")],
        &["credential", "fill"],
        b"protocol=https\nhost=example.com\n",
    );
    same(
        "newline",
        &["credential.a%0ab.helper=!echo x", &logging_helper("username=u\\npassword=p\\n")],
        &["credential", "fill"],
        b"protocol=https\nhost=example.com\n",
    );
    same("nonbool", &["credential.helper"], &["credential", "fill"], b"protocol=https\nhost=example.com\n");
}
