//! receive-pack's hooks come from `list_hooks()`: every `hook.<friendly-name>.command`
//! configured for the event runs through the shell before the hookdir script
//! (hook.c:535-553, :611-627), compared against stock git over local pushes.
//!
//! * `pre-receive` and `post-receive` are fed the `<old> <new> <ref>` lines afresh for
//!   each hook (builtin/receive-pack.c:830-896), with the push options in the
//!   environment, and their output reaches the pusher as `remote: ` lines; a
//!   configured `pre-receive` that fails is `pre-receive hook declined`.
//! * `update` runs every hook and ORs their results (hook.c:649-663), so the second of
//!   two configured hooks declining is `hook declined`.
//! * `post-update` gets no environment of its own (builtin/receive-pack.c:1658-1681),
//!   so it sees no `GIT_PUSH_OPTION_COUNT`.
//! * A configured hook that cannot start is `error: cannot run <cmd>` on the
//!   sideband and ends the run with 1 (hook.c:638-647).
//! * `push-to-checkout` under `receive.denyCurrentBranch=updateInstead` runs the
//!   configured hook (builtin/receive-pack.c:1433-1477); one that cannot start sets no
//!   `invoked_hook`, so `push_to_deploy()` updates the work tree.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/stock_git.rs"]
mod stock_git;

const ZVCS: &str = env!("CARGO_BIN_EXE_git");

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(bin: &str, dir: &Path, root: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PROTOCOL")
        .env("GIT_EDITOR", ":")
        .env("HOME", root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("TERM", "dumb")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let scrub = |b: &[u8]| String::from_utf8_lossy(b).replace(root.to_str().unwrap(), "ROOT");
    (scrub(&out.stdout), scrub(&out.stderr), out.status.code().unwrap_or(-1))
}

/// Everything a case compares: the push's stdout, stderr and exit code, the
/// server's refs, and (for a non-bare server) its work-tree file.
type Observed = ((String, String, i32), String, String);

/// Build a client with one commit `main` and a server by stock git, configure the
/// server with `server_config`, push `push_args` from the client with `bin`.
///
/// `bare` false makes the server a non-bare repository at `main`, cloned into the
/// client and advanced by one commit there, with `receive.denyCurrentBranch=updateInstead`.
fn case(tag: &str, side: &str, stock: &str, bin: &str, bare: bool, server_config: &[(&str, &str)], push_args: &[&str]) -> Observed {
    let root = std::env::temp_dir().join(format!("zvcs-rp-cfg-hooks-{tag}-{side}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = Root(root);
    let r = root.0.as_path();
    let srv = r.join("srv");
    let cli = r.join("cli");
    let g = |dir: &Path, args: &[&str]| {
        let mut full = vec!["-c", "maintenance.auto=false"];
        full.extend_from_slice(args);
        let (_, err, rc) = git(stock, dir, r, &full);
        assert_eq!(rc, 0, "{args:?}: {err}");
    };
    if bare {
        g(r, &["init", "-q", "--bare", "srv"]);
        g(r, &["init", "-q", "-b", "main", "cli"]);
        std::fs::write(cli.join("f"), "a\n").unwrap();
        g(&cli, &["add", "f"]);
        g(&cli, &["commit", "-qm", "one"]);
        g(&cli, &["branch", "side"]);
        g(&cli, &["push", "-q", "../srv", "side"]);
    } else {
        g(r, &["init", "-q", "-b", "main", "srv"]);
        std::fs::write(srv.join("f"), "a\n").unwrap();
        g(&srv, &["add", "f"]);
        g(&srv, &["commit", "-qm", "one"]);
        g(r, &["clone", "-q", "srv", "cli"]);
        std::fs::write(cli.join("f"), "b\n").unwrap();
        g(&cli, &["commit", "-qam", "two"]);
        g(&srv, &["config", "receive.denyCurrentBranch", "updateInstead"]);
    }
    for (k, v) in server_config {
        g(&srv, &["config", "--add", k, v]);
    }
    // `ROOT` in an argument names this side's root, as the scrub spells it back.
    let push_args: Vec<String> = push_args.iter().map(|a| a.replace("ROOT", r.to_str().unwrap())).collect();
    let push_args: Vec<&str> = push_args.iter().map(String::as_str).collect();
    let pushed = git(bin, &cli, r, &push_args);
    let (refs, _, _) = git(stock, &srv, r, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let worktree = std::fs::read_to_string(srv.join("f")).unwrap_or_default();
    (pushed, refs, worktree)
}

fn compare(tag: &str, bare: bool, server_config: &[(&str, &str)], push_args: &[&str]) -> Observed {
    let stock = stock_git::stock_git().unwrap();
    let want = case(tag, "stock", &stock, &stock, bare, server_config, push_args);
    let got = case(tag, "zvcs", &stock, ZVCS, bare, server_config, push_args);
    assert_eq!(got, want, "{tag}: zvcs vs stock");
    want
}

#[test]
fn configured_receive_hooks_run_and_veto_like_stock() {
    if stock_git::stock_git().is_none() {
        return;
    }
    // A configured pre-receive that declines, fed the command lines, with push
    // options reaching it; the second configured hook still runs and reads its own
    // copy of stdin.
    let (pushed, ..) = compare(
        "pre-receive",
        true,
        &[
            ("receive.advertisePushOptions", "true"),
            ("hook.a.event", "pre-receive"),
            ("hook.a.command", "echo a $GIT_PUSH_OPTION_COUNT $GIT_PUSH_OPTION_1; cat; exit 1"),
            ("hook.b.event", "pre-receive"),
            ("hook.b.command", "echo b; wc -l | tr -d ' '"),
        ],
        &["push", "-o", "x", "-o", "y", "../srv", "main"],
    );
    assert!(pushed.1.contains("(pre-receive hook declined)"), "{}", pushed.1);

    // Two configured update hooks on a deletion over file://, the second declining.
    let (pushed, ..) = compare(
        "update",
        true,
        &[
            ("hook.u1.event", "update"),
            ("hook.u1.command", "echo u1"),
            ("hook.u2.event", "update"),
            ("hook.u2.command", "echo u2 >&2; false"),
        ],
        &["push", "file://ROOT/srv", ":side"],
    );
    assert!(pushed.1.contains("(hook declined)"), "{}", pushed.1);

    // post-receive and post-update, one configured hook registered for both: only
    // post-receive sees the push options.
    let (pushed, ..) = compare(
        "post",
        true,
        &[
            ("receive.advertisePushOptions", "true"),
            ("hook.n.event", "post-receive"),
            ("hook.n.event", "post-update"),
            ("hook.n.command", "echo n \"$#\" ${GIT_PUSH_OPTION_COUNT-unset}; cat"),
        ],
        &["push", "-o", "x", "../srv", "main"],
    );
    assert!(pushed.1.contains("remote: n 1 unset"), "{}", pushed.1);

    // A configured pre-receive that cannot start declines the push.
    compare(
        "unstartable",
        true,
        &[("hook.x.event", "pre-receive"), ("hook.x.command", "no-such-command-zvcs-test")],
        &["push", "../srv", "main"],
    );
}

#[test]
fn configured_push_to_checkout_runs_like_stock() {
    if stock_git::stock_git().is_none() {
        return;
    }
    // A configured push-to-checkout that declines: the ref stays, the work tree too.
    let (pushed, _, worktree) = compare(
        "ptc-decline",
        false,
        &[("hook.p.event", "push-to-checkout"), ("hook.p.command", "echo no \"$1\"; exit 3")],
        &["push", "origin", "main"],
    );
    assert!(pushed.1.contains("(push-to-checkout hook declined)"), "{}", pushed.1);
    assert_eq!(worktree, "a\n");

    // One that cannot start invokes nothing, so push_to_deploy() updates the work tree.
    let (_, _, worktree) = compare(
        "ptc-unstartable",
        false,
        &[("hook.p.event", "push-to-checkout"), ("hook.p.command", "no-such-command-zvcs-test")],
        &["push", "origin", "main"],
    );
    assert_eq!(worktree, "b\n");
}
