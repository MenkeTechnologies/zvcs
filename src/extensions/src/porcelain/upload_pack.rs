//! `git upload-pack` — the *server* half of `git fetch`.
//!
//! `upload-pack` is invoked by `git fetch-pack` over a transport. It writes a ref
//! advertisement, reads `want`/`have` negotiation from stdin, and streams a
//! generated pack back. The serving path (`serve`) is implemented for the
//! bidirectional v0 protocol: the `write_v0_ref()` capability advertisement with
//! the `symref=HEAD:<target>` hint, the want/have loop in either acknowledgement
//! dialect (see [`MultiAck`]), and a side-banded pack built
//! from the negotiated closure (`pack_objects::list_for_pack` +
//! `pack_objects::pack_bytes_for`). Enough for a local (`file://`) or ssh
//! clone/fetch served by this binary. The want policy of `receive_needs()` is
//! enforced: a `want` outside the advertised ref tips is refused with
//! `ERR upload-pack: not our ref <oid>` and exit 128 unless
//! `uploadpack.allowTipSHA1InWant`, `uploadpack.allowReachableSHA1InWant` or
//! `uploadpack.allowAnySHA1InWant` widens it (see [`WantPolicy`]).
//! Object filters *are* negotiated when `uploadpack.allowFilter` is on: the
//! `filter` capability is advertised, a `filter <spec>` line is honoured by
//! leaving the filtered objects out of the pack, and a spec that
//! `uploadpackfilter.*` bans is refused with an `ERR` pkt-line (see
//! [`FilterPolicy`]). Shallow/deepen is still
//! not negotiated (ignored). `--stateless-rpc` (the smart-HTTP POST half)
//! suppresses the advertisement, which belongs to the separate
//! `--advertise-refs` request, and relaxes the want policy to a reachability
//! check. Argument parsing and repository resolution are checked against git
//! 2.55.0 on Darwin:
//!
//!   * `-h` → the 368-byte usage block on **stdout**, exit 0, before any
//!     repository is touched (so it works outside a repository).
//!   * `--help-all` → the 532-byte block on **stdout**, exit 0: the same
//!     table with the two hidden entries (`--http-backend-info-refs` and its
//!     `--advertise-refs` alias) left in, each on its own line.
//!   * no `<directory>`, or more than one → the 458-byte usage block (a third
//!     variant, which lists only the `--advertise-refs` alias and renders it
//!     with the `...` argument marker) on **stderr**, exit 129.
//!   * an unknown long option → ``error: unknown option `<name>'`` followed by
//!     the short usage block, both on **stderr**, exit 129.
//!   * an unknown short switch → ``error: unknown switch `<c>'`` followed by the
//!     short usage block, both on **stderr**, exit 129.
//!   * an ambiguous abbreviation → ``error: ambiguous option: <name> (could be
//!     --<a> or --<b>)`` on **stderr** followed by the short usage block, also on **stderr**,
//!     exit 129 (`PARSE_OPT_HELP_ERROR`).
//!   * `--timeout` diagnostics — missing value, non-numeric value, empty value,
//!     and out-of-`i32`-range value — each on **stderr** with no usage block,
//!     exit 129.
//!   * `--strict=<v>` and friends → ``error: option `<name>' takes no value``,
//!     exit 129.
//!   * `<directory>` that resolves to no repository → `fatal: '<directory>' does
//!     not appear to be a git repository` on **stderr**, exit 128, quoting the
//!     argument exactly as given.
//!
//! Protocol **v2** is served as well: `GIT_PROTOCOL=version=2` selects the
//! `serve.c` capability advertisement and command loop instead of the v0
//! advertisement, with the `ls-refs`, `fetch` and `object-info` commands (see
//! [`serve_v2`]). Protocol v1 is v0 preceded by a `version 1` pkt-line, as
//! `builtin/upload-pack.c` has it. Which v2 capabilities are advertised is
//! documented on [`V2Config`]; `packfile-uris` is deliberately withheld because
//! the honouring code for it is not written.
//!
//! Shallow clients are served on both protocols. `shallow`, `deepen-since`,
//! `deepen-not` and `deepen-relative` are advertised, the client's `shallow` and
//! `deepen*` lines are parsed, and [`crate::shallow_serve`] computes the boundary
//! they describe: the `shallow`/`unshallow` lines go back before the have loop on
//! v0 and in the `shallow-info` section on v2, and the pack is cut to the window
//! so nothing behind the boundary is sent. A repository that is itself shallow
//! contributes its own grafts to that boundary and, with no deepen request in
//! play, still reports them in the advertisement (upload-pack.c:1438).
//!
//! What is *not* served, and why:
//!
//!   1. **The pack is built in one piece, not streamed.**
//!      `pack_objects::pack_bytes_for` returns a finished `Vec<u8>` before a
//!      byte goes out, so there is no silent producer to interleave keepalives
//!      with (`uploadpack.keepAlive`, upload-pack.c:382-498). Its progress
//!      still reaches band 2 as it is drawn, through
//!      [`crate::progress::with_relay`]. It is also built in-process, so there is no `pack-objects`
//!      argument vector to hand to `uploadpack.packObjectsHook` — which would
//!      additionally need the protected-config scope that keeps a cloned
//!      repository's own `.git/config` from running commands on the serving
//!      machine (upload-pack.c:1387, `git_protected_config`). Both keys are
//!      therefore unread rather than half-honoured.
//!
//! These paths are deliberately not approximated. An `upload-pack` that exited 0
//! having written a plausible-looking but wrong advertisement would corrupt the
//! fetch of whoever ran it, while looking like a success to a harness that
//! compares exit codes.

use super::list_objects_filter::{gently_parse_list_objects_filter, FilterOptions};
use anyhow::{bail, Result};
use gix::ObjectId;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

/// The usage block git prints for `-h` and for option errors: 368 bytes, with
/// the hidden `--advertise-refs` alias omitted.
const USAGE_SHORT: &str = concat!(
    "usage: git-upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]\n",
    "                       [--advertise-refs] <directory>\n",
    "\n",
    "    --[no-]stateless-rpc  quit after a single request/response exchange\n",
    "    --[no-]strict         do not try <directory>/.git/ if <directory> is no Git directory\n",
    "    --[no-]timeout <n>    interrupt transfer after <n> seconds of inactivity\n",
    "\n",
);

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE_SHORT`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]http-backend-info-refs`, `--[no-]advertise-refs`.
/// Captured byte-for-byte from stock git 2.55.0's `git upload-pack --help-all`.
const USAGE_HELP_ALL: &str = r#"usage: git-upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]
                       [--advertise-refs] <directory>

    --[no-]stateless-rpc  quit after a single request/response exchange
    --[no-]http-backend-info-refs
                          serve up the info/refs for git-http-backend
    --[no-]advertise-refs alias of --http-backend-info-refs
    --[no-]strict         do not try <directory>/.git/ if <directory> is no Git directory
    --[no-]timeout <n>    interrupt transfer after <n> seconds of inactivity

"#;

/// The usage block git prints when the `<directory>` count is wrong: 458 bytes.
/// This is the explicit `usage_with_options()` call in the command itself, which
/// unlike the `-h`/error path also lists the hidden `--advertise-refs` alias.
const USAGE_FULL: &str = concat!(
    "usage: git-upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]\n",
    "                       [--advertise-refs] <directory>\n",
    "\n",
    "    --[no-]stateless-rpc  quit after a single request/response exchange\n",
    "    --[no-]advertise-refs ...\n",
    "                          alias of --http-backend-info-refs\n",
    "    --[no-]strict         do not try <directory>/.git/ if <directory> is no Git directory\n",
    "    --[no-]timeout <n>    interrupt transfer after <n> seconds of inactivity\n",
    "\n",
);

/// The long options, in the order they appear in git's option table. The order
/// is load-bearing: ambiguous abbreviations are reported against it.
const LONG_OPTS: [&str; 5] = [
    "stateless-rpc",
    "http-backend-info-refs",
    "advertise-refs",
    "strict",
    "timeout",
];

/// Index into [`LONG_OPTS`] for `--strict`, the only option this module acts on.
const OPT_STRICT: usize = 3;

/// Index into [`LONG_OPTS`] for the only option that takes a value.
const OPT_TIMEOUT: usize = 4;

/// The suffixes git's integer parser accepts, and the factor each applies.
const MAGNITUDES: [(char, i128); 6] = [
    ('k', 1024),
    ('K', 1024),
    ('m', 1024 * 1024),
    ('M', 1024 * 1024),
    ('g', 1024 * 1024 * 1024),
    ('G', 1024 * 1024 * 1024),
];

/// One resolved long option: which entry of [`LONG_OPTS`], and whether it was
/// spelled with the `no-` prefix.
#[derive(Clone, Copy)]
struct Resolved {
    index: usize,
    negated: bool,
}

impl Resolved {
    /// The canonical spelling git uses when naming this option in a diagnostic,
    /// i.e. the full long name including any `no-` prefix, without dashes.
    fn name(self) -> String {
        if self.negated {
            format!("no-{}", LONG_OPTS[self.index])
        } else {
            LONG_OPTS[self.index].to_owned()
        }
    }
}

/// `git upload-pack` — argument parsing and repository resolution only; serving
/// the fetch protocol is not ported.
///
/// See the module documentation for the exact set of invocations reproduced
/// byte-for-byte, and for the substrate the rest would need.
pub fn upload_pack(args: &[String]) -> Result<ExitCode> {
    // Dispatch includes the verb at index 0. `upload-pack`'s only positional is
    // `<directory>`, so a leading literal verb is unambiguous only as the verb;
    // strip exactly one. Both spellings git installs are accepted.
    let args = match args.first().map(String::as_str) {
        Some("upload-pack" | "git-upload-pack") => &args[1..],
        _ => args,
    };

    // ```c
    // packet_trace_identity("upload-pack");
    // disable_replace_refs();
    // save_commit_buffer = 0;
    // xsetenv(NO_LAZY_FETCH_ENVIRONMENT, "1", 0);
    // ```
    //
    // (`cmd_upload_pack()`, builtin/upload-pack.c:46-49, before the options are
    // even parsed.) A server must answer out of what it holds: serving a
    // repository that is itself a partial clone would otherwise make every
    // request for a filtered-out object a lazy fetch *into the server*, so
    // `git clone <partial-repo>` grew the source by the blobs it was missing.
    // git therefore refuses the fetch and lets pack generation fail instead —
    // `git-upload-pack(1)`: "Since Git 2.34 … `git upload-pack` sets the
    // `GIT_NO_LAZY_FETCH` variable to 1."
    //
    // `xsetenv` with an overwrite of `0` leaves an existing value alone, which
    // is what lets an operator who trusts the client set `GIT_NO_LAZY_FETCH=0`
    // and get the old behaviour back.
    if std::env::var_os("GIT_NO_LAZY_FETCH").is_none() {
        std::env::set_var("GIT_NO_LAZY_FETCH", "1");
    }
    // The same line `setup_git_env_internal()` reaches once a git directory is
    // established (setup.c:1066); `upload-pack` sets the variable after that
    // point has already passed for this process, so the flag is set here too.
    gix::odb::store::set_fetch_if_missing(false);

    let mut strict = false;
    let mut directories: Vec<&str> = Vec::new();
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();

        if end_of_opts {
            directories.push(a);
            i += 1;
            continue;
        }

        if a == "--" {
            end_of_opts = true;
            i += 1;
            continue;
        }

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): an exact match tested after the `--` break
        // above and before `resolve_long()`, so it neither abbreviates nor takes
        // an `=<value>`. `USAGE_FULL` here is not [`USAGE_FULL`] the constant:
        // that one is `usage_with_options()`'s rendering of the *original*
        // option array for the argument-count error, whose alias slot still
        // prints `...`.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE_HELP_ALL));
        }

        // A long option, possibly abbreviated, possibly `--name=value`.
        if let Some(body) = a.strip_prefix("--") {
            let (name, inline) = match body.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (body, None),
            };

            let opt = match resolve_long(name) {
                Ok(opt) => opt,
                Err(LongError::Unknown) => {
                    eprint!("error: unknown option `{name}'\n{USAGE_SHORT}");
                    return Ok(ExitCode::from(129));
                }
                // git splits this one across the streams: the diagnostic on
                // stderr, the usage block on stdout.
                Err(LongError::Ambiguous(first, second)) => {
                    crate::fatal::write_report(
                        "error: ",
                        &format!("ambiguous option: {name} (could be --{first} or --{second})"),
                    );
                    return Ok(super::help_error(USAGE_SHORT));
                }
            };

            // Only `--timeout` takes a value, and its negated form does not.
            if opt.index != OPT_TIMEOUT || opt.negated {
                if inline.is_some() {
                    crate::fatal::write_report("error: ", &format!("option `{}' takes no value", opt.name()));
                    return Ok(ExitCode::from(129));
                }
                if opt.index == OPT_STRICT {
                    strict = !opt.negated;
                }
                i += 1;
                continue;
            }

            let value = match inline {
                Some(v) => v,
                None => match args.get(i + 1) {
                    Some(v) => {
                        i += 1;
                        v.as_str()
                    }
                    None => {
                        crate::fatal::write_report("error: ", &format!("option `{}' requires a value", opt.name()));
                        return Ok(ExitCode::from(129));
                    }
                },
            };
            // The value is parsed for its diagnostics only; nothing here can
            // time out, because nothing here reads from the transport.
            if let Err(msg) = parse_timeout(value, &opt.name()) {
                eprintln!("{msg}");
                return Ok(ExitCode::from(129));
            }
            i += 1;
            continue;
        }

        // A short switch cluster. `upload-pack` defines none of its own, so the
        // only one that resolves is parse-options' built-in `-h`.
        // Either way the first letter of the cluster decides, so the rest is
        // never reached.
        if let Some(c) = a.strip_prefix('-').and_then(|s| s.chars().next()) {
            if c == 'h' {
                return Ok(super::show_usage(USAGE_SHORT));
            }
            eprint!("error: unknown switch `{c}'\n{USAGE_SHORT}");
            return Ok(ExitCode::from(129));
        }

        directories.push(a);
        i += 1;
    }

    // Exactly one `<directory>` is required; anything else is the command's own
    // `usage_with_options()` call, which prints the longer block to stderr.
    if directories.len() != 1 {
        eprint!("{USAGE_FULL}");
        return Ok(ExitCode::from(129));
    }
    let directory = directories[0];

    // Resolution mirrors git's `enter_repo()`: `~` is expanded, and unless
    // `--strict` was given the suffix list is tried in order, so a worktree wins
    // over a sibling bare repository of the same name.
    let expanded = match expand_tilde(directory) {
        Ok(p) => p,
        Err(msg) => crate::git_fatal!("{msg}"),
    };
    let candidates: Vec<PathBuf> = if strict {
        vec![expanded]
    } else {
        let base = expanded.as_os_str().to_owned();
        ["/.git", "", ".git/.git", ".git"]
            .iter()
            .map(|suffix| {
                let mut p = base.clone();
                p.push(suffix);
                PathBuf::from(p)
            })
            .collect()
    };

    // `enter_repo()` reads the candidate it settles on with the dying spelling of
    // `read_gitfile()`, so an operand naming a plain file that is not a gitfile
    // ends there rather than at the "does not appear to be a git repository" line
    // below.
    if let Some(code) = crate::setup::enter_repo_gitfile_gate(&candidates) {
        return Ok(code);
    }

    // `open_path_as_is` keeps gix from silently appending `/.git` itself, which
    // would make `--strict` accept a worktree root that git rejects.
    let options = gix::open::Options::default().open_path_as_is(true);
    let repo = candidates
        .into_iter()
        .find_map(|c| gix::open_opts(c, options.clone()).ok());

    let Some(mut repo) = repo else {
        crate::fatal::write_report("fatal: ", &format!("'{directory}' does not appear to be a git repository"));
        return Ok(ExitCode::from(128));
    };

    // `GIT_NAMESPACE` applies here and at almost nowhere else — upload-pack is one
    // of the three programs git namespaces (see [`crate::namespace`]). Installing
    // it on the ref store reproduces all of git's namespace behaviour in this
    // command at once: `for_each_namespaced_ref_1()`'s
    // `opts.namespace = get_git_namespace()` restricts `advertisement()`'s
    // iteration to the namespace (`upload-pack.c:892`), `strip_namespace()` takes
    // the prefix back off each advertised name (`upload-pack.c:1200,1220`), and
    // `refs_head_ref_namespaced()` makes `repo.head()` resolve
    // `refs/namespaces/<ns>/HEAD` (`upload-pack.c:1090-1107`, `refs.c:1053`).
    //
    // Refs outside the namespace disappear from the advertisement as a direct
    // consequence, which is the point: "git-upload-pack and git-receive-pack will
    // ignore all references outside the specified namespace"
    // (`Documentation/gitnamespaces.adoc`).
    crate::namespace::apply(&mut repo)?;
    let repo = repo;

    // `--advertise-refs`/`--http-backend-info-refs` write the advertisement and exit
    // (the smart-HTTP info/refs half); the bidirectional local/ssh path negotiates.
    let advertise_only = args
        .iter()
        .any(|a| a == "--advertise-refs" || a == "--http-backend-info-refs");
    // git's want policy differs under `--stateless-rpc`: a smart-HTTP client may
    // have chosen its wants from an advertisement a *different* process wrote, so
    // a non-tip want is checked for reachability instead of refused outright.
    let stateless_rpc = args.iter().any(|a| a == "--stateless-rpc");

    // `cmd_upload_pack()`'s version switch (builtin/upload-pack.c:63-81). v1 is
    // v0 with a `version 1` pkt-line in front of the advertisement, and that
    // line is written on exactly the paths that go on to write one.
    match protocol_version_from_env() {
        2 => {
            if advertise_only {
                write_v2_advertisement(&repo)
            } else {
                serve_v2(&repo, stateless_rpc)
            }
        }
        1 => {
            if advertise_only || !stateless_rpc {
                let mut out = std::io::stdout().lock();
                write_pkt(&mut out, b"version 1\n")?;
                out.flush()?;
            }
            serve(&repo, advertise_only, stateless_rpc)
        }
        _ => serve(&repo, advertise_only, stateless_rpc),
    }
}

/// `determine_protocol_version_server()` (protocol.c:49-84): the greatest
/// `version=<n>` the client listed in `GIT_PROTOCOL`, which is a `:`-separated
/// key list. An unparseable or absent value means v0.
pub(crate) fn protocol_version_from_env() -> u8 {
    match std::env::var("GIT_PROTOCOL") {
        Ok(value) => protocol_version_of(&value),
        Err(_) => 0,
    }
}

/// The parse behind [`protocol_version_from_env`], split out so it can be
/// exercised without touching this process's environment.
fn protocol_version_of(value: &str) -> u8 {
    value
        .split(':')
        .filter_map(|item| item.strip_prefix("version="))
        .filter_map(|v| match v {
            "0" => Some(0),
            "1" => Some(1),
            "2" => Some(2),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Serving half: advertise refs, negotiate want/have, stream the pack.
// ---------------------------------------------------------------------------

/// Serve a fetch/clone: write the ref advertisement, run the `want`/`have` v0
/// negotiation, then build and stream the pack of everything the client wants and
/// does not already have. Enough for a local (`file://`) or ssh clone/fetch served
/// by this binary. `advertise_only` (smart-HTTP info/refs) writes the advertisement
/// and stops. Shallow/deepen and object filters are not negotiated (ignored).
fn serve(repo: &gix::Repository, advertise_only: bool, stateless_rpc: bool) -> Result<ExitCode> {
    // `upload_pack()` reads its configuration before a byte of the advertisement
    // (upload-pack.c:1408); v1's `version 1` line is already out by then.
    if let Err(rejection) = crate::cmd_config::validate_upload_pack(repo) {
        return Ok(die_on_rejection(rejection));
    }
    // Every failure inside `upload-pack` is a `die()` in git: a truncated
    // request stream, a bad pkt-line length, a filter the policy bans. All of
    // them print `fatal: <reason>` and exit 128, so the error must not escape to
    // the dispatcher — which would report it as a zvcs-level failure with exit 1
    // and tell a client waiting on the far end nothing useful about the code.
    match serve_inner(repo, advertise_only, stateless_rpc) {
        Ok(code) => Ok(code),
        Err(err) => {
            // A write into a pipe the client already closed — the advertisement
            // outrunning a client that hung up — is `write_or_die()`'s
            // `check_pipe()` in git: death by `SIGPIPE`, nothing on stderr. It is
            // the same event the v2 serve loop's `Die` conversion handles.
            if crate::sigpipe::is_broken_pipe(err.as_ref()) {
                crate::sigpipe::exit_broken_pipe();
            }
            crate::fatal::write_report("fatal: ", &err.to_string());
            Ok(ExitCode::from(128))
        }
    }
}

/// The body of [`serve`], written the way git writes it: anything that goes
/// wrong is an error return, and the caller turns that into git's `die`.
fn serve_inner(repo: &gix::Repository, advertise_only: bool, stateless_rpc: bool) -> Result<ExitCode> {
    let policy = WantPolicy::from_config(repo);
    // `if (advertise_refs || !data.stateless_rpc)` (upload-pack.c:1418): a
    // smart-HTTP POST body starts at the `want` lines, so writing an
    // advertisement there would corrupt the response.
    if advertise_only || !stateless_rpc {
        // `if (advertise_refs) data.no_done = 1;` (upload-pack.c:1420-1421).
        let adv = advertisement(repo, policy, advertise_only)?;
        let mut out = std::io::stdout().lock();
        out.write_all(&adv)?;
        out.flush()?;
    }
    if advertise_only {
        return Ok(ExitCode::SUCCESS);
    }

    let mut stdin = std::io::stdin().lock();

    // --- wants (until flush); the first `want` carries the client's caps ---------
    let mut wants: Vec<ObjectId> = Vec::new();
    let mut want_caps: Vec<u8> = Vec::new();
    // `data->filter_capability_requested` and `data->filter_options`. The first
    // `want` carries the client's caps, and only a client that asked for
    // `filter` there may send a `filter` line (upload-pack.c:1143-1145).
    let mut filter_requested = false;
    let mut filter_spec: Option<String> = None;
    // `data->shallows` and `data->depth`/`deepen_*` — collected here, answered
    // after the flush that ends the want section.
    let mut shallow_req = crate::shallow_serve::Request::default();
    while let Some(line) = read_pkt(&mut stdin)? {
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end();
        if let Some(rest) = text.strip_prefix("want ") {
            let mut it = rest.splitn(2, ' ');
            if let Some(hex) = it.next() {
                if let Ok(id) = ObjectId::from_hex(hex.as_bytes()) {
                    wants.push(id);
                }
            }
            if want_caps.is_empty() {
                if let Some(caps) = it.next() {
                    want_caps = caps.as_bytes().to_vec();
                    filter_requested = policy.filter && cap_present(&want_caps, b"filter");
                }
            }
            continue;
        }
        // `filter <spec>` (upload-pack.c:1109-1116).
        if let Some(spec) = text.strip_prefix("filter ") {
            if !filter_requested {
                crate::git_fatal!("git upload-pack: filtering capability not negotiated");
            }
            // `list_objects_filter_die_if_populated()`.
            if filter_spec.is_some() {
                crate::git_fatal!("multiple filter-specs cannot be combined");
            }
            let refusal = match filter_refusal(repo, spec) {
                Ok(refusal) => refusal,
                Err(message) => crate::git_fatal!("{message}"),
            };
            if let Some(err) = refusal {
                // `send_err_and_die()`: the reason reaches the client as an
                // `ERR` pkt-line before the command dies.
                let mut out = std::io::stdout().lock();
                write_pkt(&mut out, format!("ERR {err}").as_bytes())?;
                out.flush()?;
                crate::git_fatal!("{err}");
            }
            filter_spec = Some(spec.to_string());
            continue;
        }
        // `process_deepen_not()` runs before the line reaches the rest of the
        // shallow parser, and dies bare — see [`deepen_not_refused`].
        if let Some(message) = deepen_not_refused(repo, text) {
            crate::git_fatal!("{message}");
        }
        // `shallow <oid>` and the four `deepen*` tokens (upload-pack.c:1046-1104).
        match shallow_req.absorb(text) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(message) => {
                let mut out = std::io::stdout().lock();
                write_pkt(&mut out, format!("ERR {message}").as_bytes())?;
                out.flush()?;
                crate::git_fatal!("{message}");
            }
        }
    }
    if wants.is_empty() {
        return Ok(ExitCode::SUCCESS); // client hung up after the advertisement (ls-remote)
    }

    // `receive_needs`: every `want` must be one this server is willing to serve.
    if let Some(refused) = policy.refuse(repo, &wants, stateless_rpc)? {
        let mut out = std::io::stdout().lock();
        // git reports the refusal twice: an `ERR` pkt-line so the client sees a
        // protocol-level reason, and the same text on stderr for the server log.
        // The stderr half is `die()`, not `error()` — `check_non_tip()` writes the
        // packet and then dies with the same sentence (upload-pack.c), so the line
        // carries git's `fatal: ` prefix.
        write_pkt(&mut out, format!("ERR upload-pack: not our ref {refused}").as_bytes())?;
        out.flush()?;
        crate::fatal::write_report("fatal: ", &format!("git upload-pack: not our ref {refused}"));
        return Ok(ExitCode::from(128));
    }

    // `if (data->depth > 0 || data->deepen_rev_list)` (upload-pack.c:1106-1119):
    // a deepening request is answered with the new boundary and a flush, right
    // here, before the have loop starts. A request carrying only `shallow` lines
    // and no `deepen*` says nothing more than where the client's history stops —
    // git registers those as grafts and writes nothing back, and so does this: the
    // pack's walk stops at them.
    if let Some(message) = deepen_conflict(&shallow_req) {
        crate::git_fatal!("{message}");
    }
    let deepening = shallow_req.deepen.requested();
    let boundary = deepening.then(|| crate::shallow_serve::compute(repo, &wants, &shallow_req));
    if let Some(message) = empty_shallow_window(&shallow_req, boundary.as_ref()) {
        crate::git_fatal!("{message}");
    }
    if let Some(boundary) = &boundary {
        let mut out = std::io::stdout().lock();
        for id in &boundary.shallow {
            write_pkt(&mut out, format!("shallow {}\n", id.to_hex()).as_bytes())?;
        }
        for id in &boundary.unshallow {
            write_pkt(&mut out, format!("unshallow {}\n", id.to_hex()).as_bytes())?;
        }
        write_flush(&mut out)?;
        out.flush()?;
    }

    // Which acknowledgement dialect the client picked, and whether it wants to be
    // allowed to skip its final `done` (upload-pack.c:1125-1130).
    let multi_ack = MultiAck::from_caps(&want_caps);
    let no_done = cap_present(&want_caps, b"no-done");
    // git's `sent_ready`, set when it answers `ACK <oid> ready` because
    // `ok_to_give_up()` found the wants already reachable from the haves. This
    // server has no such early cut-off — it negotiates to the client's `done` and
    // then packs — so nothing sets it, and the `no-done` shortcut below is
    // consequently never taken. That is a shortcut the *server* may take, so a
    // client that asked for `no-done` and is not offered it simply sends its
    // `done` as usual; the capability stays truthful either way.
    let sent_ready = false;

    // --- haves until `done`, ACK/NAK per round -----------------------------------
    // Every `have` this server can answer, in arrival order; its last element is
    // git's `last_hex`.
    let mut common: Vec<ObjectId> = Vec::new();
    // `got_oid()`'s two pieces of state (upload-pack.c:551-577). `THEY_HAVE` is
    // set on each accepted have *and on its parents*, and `have_obj` only grows
    // for a have that did not already carry the flag. The distinction is what
    // makes `data->have_obj.nr == 1` stay true across a run of haves that walk
    // straight down one ancestry — which is the condition the bare `ACK` is
    // gated on when no multi-ack dialect was negotiated.
    let mut they_have: std::collections::HashSet<ObjectId> = std::collections::HashSet::new();
    let mut have_obj_nr = 0usize;
    // Whether the negotiation already closed with its final acknowledgement, as
    // the `no-done` shortcut does when it takes the pack path early.
    let mut acked = false;
    let mut out = std::io::stdout().lock();
    loop {
        match read_pkt(&mut stdin)? {
            // A flush ends a have batch without `done`. `get_common_commits`
            // (upload-pack.c:587-606) answers NAK when nothing is common yet or
            // when a multi-ack dialect is in force, then reads the next batch.
            None => {
                if have_obj_nr == 0 || multi_ack != MultiAck::None {
                    write_pkt(&mut out, b"NAK\n")?;
                    out.flush()?;
                }
                // `if (data->no_done && sent_ready)` (upload-pack.c:598-601):
                // acknowledge and go straight to the pack without waiting for
                // the client's `done`.
                if no_done && sent_ready {
                    if let Some(id) = common.last() {
                        write_pkt(&mut out, format!("ACK {}\n", id.to_hex()).as_bytes())?;
                        out.flush()?;
                    }
                    acked = true;
                    break;
                }
            }
            Some(line) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end();
                if text == "done" {
                    break;
                }
                if let Some(hex) = text.strip_prefix("have ") {
                    if let Ok(id) = ObjectId::from_hex(hex.as_bytes()) {
                        if repo.find_object(id).is_ok() {
                            // `got_oid()`: mark the commit and its parents, and
                            // count it only if it was not already marked.
                            if they_have.insert(id) {
                                have_obj_nr += 1;
                            }
                            if let Ok(commit) = repo.find_commit(id) {
                                for parent in commit.parent_ids() {
                                    they_have.insert(parent.detach());
                                }
                            }
                            common.push(id);
                            let hex = id.to_hex();
                            // The `default:` arm of `get_common_commits`
                            // (upload-pack.c:622-631): `common` under
                            // multi_ack_detailed, `continue` under multi_ack, and
                            // a bare ACK while `have_obj.nr` is still 1 when
                            // neither was negotiated.
                            let ack = match multi_ack {
                                MultiAck::Detailed => Some(format!("ACK {hex} common\n")),
                                MultiAck::Plain => Some(format!("ACK {hex} continue\n")),
                                MultiAck::None if have_obj_nr == 1 => Some(format!("ACK {hex}\n")),
                                MultiAck::None => None,
                            };
                            if let Some(ack) = ack {
                                write_pkt(&mut out, ack.as_bytes())?;
                                out.flush()?;
                            }
                        }
                    }
                }
            }
        }
    }
    // `if (!strcmp(reader->line, "done"))` (upload-pack.c:635-642): the final ACK
    // names the last common object and is sent only under a multi-ack dialect —
    // without one the per-have ACK above was already the answer.
    if !acked {
        match common.last() {
            Some(id) if multi_ack != MultiAck::None => {
                write_pkt(&mut out, format!("ACK {}\n", id.to_hex()).as_bytes())?
            }
            Some(_) => {}
            None => write_pkt(&mut out, b"NAK\n")?,
        }
        out.flush()?;
    }

    // --- build + stream the pack -------------------------------------------------
    // Under a deepening request the pack is the window, not the full ancestry:
    // sending anything behind the boundary would contradict the `shallow` lines
    // just written.
    // `data->use_sideband` (upload-pack.c:1135-1138) is the packet size the
    // selected band carries, not a flag: `LARGE_PACKET_MAX` for `side-band-64k`
    // and `DEFAULT_PACKET_MAX` for plain `side-band`. `send_sideband()` chunks at
    // that size minus the 4-byte length and the 1-byte band, so a client that
    // asked for the 1000-byte dialect must not be handed 65 KiB packets.
    let use_sideband = if cap_present(&want_caps, b"side-band-64k") {
        Some(LARGE_PACKET_MAX - 5)
    } else if cap_present(&want_caps, b"side-band") {
        Some(DEFAULT_PACKET_MAX - 5)
    } else {
        None
    };
    let plan = PackPlan {
        wants: &wants,
        haves: &common,
        boundary: boundary.as_ref(),
        client_shallow: &shallow_req.client_shallow,
        filter: filter_spec.as_deref(),
        include_tag: cap_present(&want_caps, b"include-tag"),
        thin: cap_present(&want_caps, b"thin-pack"),
        ofs_delta: cap_present(&want_caps, b"ofs-delta"),
        progress: !cap_present(&want_caps, b"no-progress"),
    };
    // What the child writes to its stderr goes to band 2 under a side-band, else
    // to this process's own stderr (`send_client_data()`, upload-pack.c:182-198).
    let packed = if use_sideband.is_some() {
        crate::progress::with_relay(relay_on_band_2, || plan.generate(repo))
    } else {
        plan.generate(repo)
    };
    let Some(pack) = packed else {
        match use_sideband {
            Some(_) => write_band(&mut out, 3, PACK_ABORTED.as_bytes())?,
            None => eprint!("{PACK_ABORTED}"),
        }
        out.flush()?;
        crate::git_fatal!("git upload-pack: {PACK_ABORTED}");
    };
    if let Some(band_max) = use_sideband {
        // Multiplex the pack on band 1, then a flush closes the side-band stream.
        //
        // `relay_pack_data()` (upload-pack.c:221-296) "keeps the last byte to
        // itself in case we detect broken rev-list, so that we can leave the
        // stream corrupted", and only lets go of it once the pack source has
        // reached EOF. The pack here is already complete in memory, so the whole
        // of that mechanism shows up as one thing on the wire: the final byte
        // always travels in a packet of its own.
        let (body, tail) = pack.split_at(pack.len().saturating_sub(1));
        for chunk in body
            .chunks(band_max)
            .chain((!tail.is_empty()).then_some(tail))
        {
            write_band(&mut out, 1, chunk)?;
        }
        write_flush(&mut out)?;
    } else {
        out.write_all(&pack)?; // raw, self-delimiting
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// The fetch ref advertisement: `HEAD` first (carrying the caps and the
/// `symref=HEAD:<target>` so the client checks out the right branch), then every
/// ref in name order, each annotated tag followed by its peeled `^{}` line, then a
/// flush. Mirrors git's `send_ref`/`upload-pack` advertisement shape.
fn advertisement(repo: &gix::Repository, policy: WantPolicy, no_done: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    // `upload-pack` filters its ref list through `ref_is_hidden()` exactly as
    // `receive-pack` does, off `uploadpack.hideRefs` plus the shared
    // `transfer.hideRefs`.
    let hidden = super::receive_pack::hide_ref_patterns(repo, "uploadpack");
    let head_target = repo
        .head_ref()
        .ok()
        .flatten()
        .map(|r| r.name().as_bstr().to_string());
    let caps = capabilities(head_target.as_deref(), policy, no_done, repo.object_hash());
    let mut sent_caps = false;

    // HEAD first, when it resolves to an object. `refs_head_ref_namespaced()`
    // hands it to the same `send_ref` every other ref goes through
    // (upload-pack.c:1380), so `mark_our_ref()` — and with it `uploadpack.hideRefs`
    // — applies to `HEAD` as well as to the branches it names.
    if !super::receive_pack::ref_is_hidden(&hidden, "HEAD") {
        if let Ok(mut head) = repo.head() {
            if let Ok(Some(id)) = head.try_peel_to_id() {
                pkt_line(
                    &mut out,
                    format!("{} HEAD\0{caps}\n", id.detach().to_hex()).as_bytes(),
                );
                sent_caps = true;
            }
        }
    }

    for reference in repo.references()?.all()? {
        let Ok(mut reference) = reference else { continue };
        let name = reference.name().as_bstr().to_string();
        if super::receive_pack::ref_is_hidden(&hidden, &name) {
            continue;
        }
        let Ok(id) = reference.follow_to_object() else { continue };
        let oid = id.detach();
        let line = if sent_caps {
            format!("{} {name}\n", oid.to_hex())
        } else {
            sent_caps = true;
            format!("{} {name}\0{caps}\n", oid.to_hex())
        };
        pkt_line(&mut out, line.as_bytes());
        // ```c
        // if (!reference_get_peeled_oid(the_repository, ref, &peeled))
        //         packet_fwrite_fmt(stdout, "%s %s^{}\n", oid_to_hex(&peeled), refname_nons);
        // ```
        //
        // (`write_v0_ref()`, upload-pack.c:1230-1231.) The peel unwraps tag
        // objects until it reaches something that is not a tag — *whatever* that
        // is. A tag on a blob or on a tree gets a `^{}` line naming that blob or
        // tree, so peeling only to a commit drops the line entirely for those.
        if let Ok(obj) = repo.find_object(oid) {
            if let Ok(peeled) = obj.peel_tags_to_end() {
                if peeled.id != oid {
                    pkt_line(&mut out, format!("{} {name}^{{}}\n", peeled.id.to_hex()).as_bytes());
                }
            }
        }
    }

    if !sent_caps {
        // Empty repository: advertise the capabilities on the synthetic line.
        let null = repo.object_hash().null();
        pkt_line(&mut out, format!("{} capabilities^{{}}\0{caps}\n", null.to_hex()).as_bytes());
    }

    if let Ok(Some(commits)) = repo.shallow_commits() {
        for id in commits.iter() {
            pkt_line(&mut out, format!("shallow {}\n", id.to_hex()).as_bytes());
        }
    }
    flush_pkt(&mut out);
    Ok(out)
}

/// `LARGE_PACKET_MAX` (pkt-line.h): the packet size `side-band-64k` carries.
const LARGE_PACKET_MAX: usize = 65520;

/// `DEFAULT_PACKET_MAX` (pkt-line.h): the packet size plain `side-band` carries.
const DEFAULT_PACKET_MAX: usize = 1000;

/// Which acknowledgement dialect the client selected in its first `want` line —
/// git's `data->multi_ack`, whose three states change what `get_common_commits`
/// writes for every `have` (upload-pack.c:1125-1128).
#[derive(PartialEq, Clone, Copy)]
enum MultiAck {
    /// Neither capability requested: one bare `ACK <oid>` for the first common
    /// object and nothing after it.
    None,
    /// `multi_ack`: `ACK <oid> continue` per common object.
    Plain,
    /// `multi_ack_detailed`: `ACK <oid> common` per common object.
    Detailed,
}

impl MultiAck {
    /// `parse_feature_request(features, "multi_ack_detailed")` first, then
    /// `"multi_ack"` — the detailed dialect wins when both are offered.
    fn from_caps(caps: &[u8]) -> Self {
        if cap_present(caps, b"multi_ack_detailed") {
            Self::Detailed
        } else if cap_present(caps, b"multi_ack") {
            Self::Plain
        } else {
            Self::None
        }
    }
}

/// The fixed part of `write_v0_ref()`'s capability string (upload-pack.c:1235).
/// Every token here is one this server honours on the v0 path:
///
///   * `multi_ack` / `multi_ack_detailed` — both acknowledgement dialects are
///     driven by [`MultiAck`] in the have loop.
///   * `thin-pack` / `no-progress` — permissions, not obligations. A client that
///     sends them asks this server to be *allowed* to accept a thin pack and to
///     skip progress; a pack that is not thin and carries no progress satisfies
///     both, which is why git advertises them from a fixed string regardless of
///     what `pack-objects` will produce.
///   * `ofs-delta` — a permission this server *takes*, as git does. A client
///     that sends it sets `data->use_ofs_delta`, which becomes
///     `--delta-base-offset` on `pack-objects`' command line
///     (`create_pack_file()`), so every delta names its base by a backwards
///     pack offset instead of spending a full object id on it. Not taking it
///     costs 18 bytes per delta and makes the pack — and therefore its name —
///     differ from git's for the same object set.
///   * `side-band` / `side-band-64k` — [`serve`] frames the pack at whichever
///     of the two the client selects, with the packet cap that goes with it.
///   * `include-tag` — [`add_included_tags`] adds the tags pointing into the
///     pack; a client that omits it gets no extra tags.
///
///   * `shallow` and the three `deepen-*` tokens — the client's `shallow` lines
///     and its `deepen`, `deepen-since`, `deepen-not` and `deepen-relative`
///     requests are answered by [`crate::shallow_serve`], which computes the
///     boundary, writes the `shallow`/`unshallow` lines the client records, and
///     limits the pack to the window.
const V0_CAPABILITIES: &str =
    "multi_ack thin-pack side-band side-band-64k ofs-delta shallow deepen-since \
     deepen-not deepen-relative no-progress include-tag multi_ack_detailed";

/// The upload-pack capability list. `symref=HEAD:<target>` tells the client which
/// branch HEAD follows so a clone checks it out. The two `allow-*-sha1-in-want`
/// tokens are emitted exactly when the matching bit of [`WantPolicy`] is set, as
/// `write_v0_ref()` does off `data->allow_uor`.
///
/// `no-done` follows `data->no_done`, which `cmd_main` sets only under
/// `--advertise-refs` (upload-pack.c:1420-1421) — see [`serve`] for the branch
/// that honours a client asking for it back.
fn capabilities(
    head_target: Option<&str>,
    policy: WantPolicy,
    no_done: bool,
    object_format: gix::hash::Kind,
) -> String {
    let mut caps = String::from(V0_CAPABILITIES);
    if policy.tip {
        caps.push_str(" allow-tip-sha1-in-want");
    }
    if policy.reachable {
        caps.push_str(" allow-reachable-sha1-in-want");
    }
    if no_done {
        caps.push_str(" no-done");
    }
    if let Some(t) = head_target {
        caps.push_str(&format!(" symref=HEAD:{t}"));
    }
    // `data->allow_filter ? " filter" : ""`, which `write_v0_ref()` places right
    // after the symref info and before `object-format=` (upload-pack.c:1249-1261).
    if policy.filter {
        caps.push_str(" filter");
    }
    // One agent string for both servers: `git_user_agent_sanitized()`, ported in
    // `version::user_agent_sanitized` — `$GIT_USER_AGENT` when set, else
    // `git/<version>-<uname -s>`. Deriving it keeps `upload-pack` and
    // `receive-pack` from disagreeing about what this binary is, and keeps the
    // platform suffix honest off Darwin, which a literal cannot do.
    // `object-format=%s` is filled with `the_hash_algo->name`
    // (`upload-pack.c:1249-1261`), so it names the *repository being served*.
    // A literal `sha1` here told every protocol-v0 client that a SHA-256
    // repository was SHA-1 — the v2 advertisement (`serve.c`) and
    // `receive-pack` both already derived it, so the same server contradicted
    // itself depending on which protocol the client spoke.
    caps.push_str(&format!(
        " object-format={object_format} agent={}",
        super::version::user_agent_sanitized()
    ));
    caps
}

/// Which filter specs this server runs: `parse_object_filter_config()`'s share of
/// `struct upload_pack_data` (upload-pack.c:1262-1297).
struct FilterPolicy {
    /// `data->allow_filter_fallback`.
    fallback: bool,
    /// `data->allowed_filters`, keyed on [`FilterOptions::config_name`].
    allowed: std::collections::HashMap<String, bool>,
    /// `data->tree_filter_max_depth`.
    tree_max_depth: u64,
}

impl Default for FilterPolicy {
    /// `upload_pack_data_init()` (upload-pack.c:150-152): everything, at any depth.
    fn default() -> Self {
        FilterPolicy { fallback: true, allowed: Default::default(), tree_max_depth: u64::MAX }
    }
}

impl FilterPolicy {
    /// The values in configuration order, the last one winning. `tree.maxDepth` also allows
    /// `tree`, so it undoes an earlier `tree.allow=false` and yields to a later one. Values git
    /// refuses were reported by `crate::cmd_config` before this runs.
    fn from_config<'a>(values: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Self {
        let mut policy = FilterPolicy::default();
        for (key, value) in values {
            let Some(rest) = key.strip_prefix("uploadpackfilter.") else { continue };
            let allow = || value.is_none_or(|v| crate::optint::maybe_bool(v).unwrap_or(false));
            match rest.rsplit_once('.') {
                None if rest == "allow" => policy.fallback = allow(),
                Some((filter, "allow")) => {
                    policy.allowed.insert(filter.to_owned(), allow());
                }
                Some(("tree", "maxdepth")) => {
                    if let Some(Ok(depth)) = value.map(crate::config::parse_config_ulong) {
                        policy.allowed.insert("tree".to_owned(), true);
                        policy.tree_max_depth = depth;
                    }
                }
                _ => {}
            }
        }
        policy
    }

    /// `check_filter_recurse()` (upload-pack.c:1006-1041): why `filter` is refused, if it is. A
    /// `combine` has to be allowed itself, and so does each of its parts.
    fn refusal(&self, filter: &FilterOptions) -> Option<String> {
        let key = filter.config_name();
        if !self.allowed.get(key).copied().unwrap_or(self.fallback) {
            return Some(format!("filter '{key}' not supported"));
        }
        match filter {
            FilterOptions::TreeDepth(depth) if *depth > self.tree_max_depth => {
                Some(format!("tree filter allows max depth {}, but got {depth}", self.tree_max_depth))
            }
            FilterOptions::Combine(subs) => subs.iter().find_map(|sub| self.refusal(sub)),
            _ => None,
        }
    }
}

/// `parse_list_objects_filter()` and `die_if_using_banned_filter()` (upload-pack.c:1077-1079,
/// :1616-1618) for a `filter <spec>` line. `Err` is the `die()` of a spec that does not parse,
/// which the client is not told about; `Ok(Some(_))` is the refusal it gets as an `ERR` pkt-line.
fn filter_refusal(repo: &gix::Repository, spec: &str) -> std::result::Result<Option<String>, String> {
    let filter = gently_parse_list_objects_filter(spec.as_bytes(), false)?;
    let values = crate::config::walk_config(repo);
    let policy = FilterPolicy::from_config(values.iter().map(|v| (v.key.as_str(), v.value.as_deref())));
    Ok(policy.refusal(&filter))
}

/// git's `allow_uor` bitset: which object ids a client may name in a `want` line
/// beyond the ref tips this server advertised.
///
/// Ported from `upload_pack_config()` (upload-pack.c): `uploadpack.allowAnySHA1InWant`
/// is `ALLOW_ANY_SHA1`, which is defined as *implying* the other two, so setting it
/// also lights up both `allow-*-sha1-in-want` advertisement tokens.
#[derive(Clone, Copy, Default)]
struct WantPolicy {
    /// `uploadpack.allowTipSHA1InWant` — a want may be the tip of *any* ref,
    /// including one hidden from the advertisement.
    tip: bool,
    /// `uploadpack.allowReachableSHA1InWant` — a want may be any object reachable
    /// from a ref.
    reachable: bool,
    /// `uploadpack.allowAnySHA1InWant` — a want may be any object in the repository.
    any: bool,
    /// `uploadpack.allowFilter` — advertise `filter` and honour a `filter <spec>`
    /// line by leaving the filtered objects out of the pack.
    filter: bool,
}

impl WantPolicy {
    /// Read the three `uploadpack.allow*SHA1InWant` booleans, applying git's
    /// "any implies tip and reachable" relation.
    fn from_config(repo: &gix::Repository) -> Self {
        let config = repo.config_snapshot();
        let any = config.boolean("uploadpack.allowAnySHA1InWant").unwrap_or(false);
        WantPolicy {
            tip: any || config.boolean("uploadpack.allowTipSHA1InWant").unwrap_or(false),
            reachable: any
                || config
                    .boolean("uploadpack.allowReachableSHA1InWant")
                    .unwrap_or(false),
            any,
            filter: config.boolean("uploadpack.allowFilter").unwrap_or(false),
        }
    }

    /// git's `allow_hidden_refs()`: whether hidden refs are left out of the set of
    /// "our refs" a want is matched against. They are, unless exactly one of the
    /// tip/reachable relaxations is in play without `allowAnySHA1InWant`.
    fn hides_hidden_refs(self) -> bool {
        self.any || !(self.tip || self.reachable)
    }

    /// The object ids a `want` may name for free — `mark_our_ref()`'s `OUR_REF`
    /// set: every ref tip, minus the ones hidden from the advertisement when
    /// [`hides_hidden_refs`][Self::hides_hidden_refs] says so.
    fn our_refs(self, repo: &gix::Repository) -> Result<Vec<ObjectId>> {
        let hidden = super::receive_pack::hide_ref_patterns(repo, "uploadpack");
        let skip_hidden = self.hides_hidden_refs();
        let mut out = Vec::new();
        for reference in repo.references()?.all()? {
            let Ok(mut reference) = reference else { continue };
            let name = reference.name().as_bstr().to_string();
            if skip_hidden && super::receive_pack::ref_is_hidden(&hidden, &name) {
                continue;
            }
            if let Ok(id) = reference.follow_to_object() {
                out.push(id.detach());
            }
        }
        Ok(out)
    }

    /// The first `want` this server refuses to serve, or `None` when all of them
    /// are acceptable. Ports `receive_needs()`'s want loop plus `check_non_tip()`:
    /// an object that is not present at all is always refused; otherwise a want
    /// outside the "our refs" set is refused unless `allowAnySHA1InWant` is on, or
    /// it is reachable from one of them and either `allowReachableSHA1InWant` is on
    /// or we are answering a stateless RPC.
    fn refuse(
        self,
        repo: &gix::Repository,
        wants: &[ObjectId],
        stateless_rpc: bool,
    ) -> Result<Option<ObjectId>> {
        if let Some(missing) = wants.iter().find(|id| repo.find_object(**id).is_err()) {
            return Ok(Some(*missing));
        }
        if self.any {
            return Ok(None);
        }
        let ours = self.our_refs(repo)?;
        let non_tip: Vec<ObjectId> = wants.iter().copied().filter(|id| !ours.contains(id)).collect();
        if non_tip.is_empty() {
            return Ok(None);
        }
        // `check_non_tip()` refuses immediately unless the reachability check is
        // allowed to run at all.
        if !stateless_rpc && !self.reachable {
            return Ok(Some(non_tip[0]));
        }
        // `has_unreachable()`: `rev-list --stdin` with every "our ref" negated. A
        // want that survives that walk is not an ancestor of anything we advertised.
        let tips: Vec<ObjectId> = ours
            .iter()
            .filter_map(|id| peel_to_commit(repo, *id))
            .collect();
        for want in non_tip {
            let Some(commit) = peel_to_commit(repo, want) else {
                // `rev-list` dies on a want that is not commit-ish, which
                // `has_unreachable()` turns into "unreachable".
                return Ok(Some(want));
            };
            let reachable = repo
                .merge_bases_many(commit, &tips)
                .map(|bases| bases.iter().any(|base| base.detach() == commit))
                .unwrap_or(false);
            if !reachable {
                return Ok(Some(want));
            }
        }
        Ok(None)
    }
}

/// Peel `id` to the commit it names, or `None` when it names no commit — the
/// distinction `rev-list` makes between a commit-ish argument and any other object.
fn peel_to_commit(repo: &gix::Repository, id: ObjectId) -> Option<ObjectId> {
    let object = repo.find_object(id).ok()?;
    object.peel_to_kind(gix::objs::Kind::Commit).ok().map(|c| c.id)
}

/// Whether the client advertised capability `want` (a whole space-separated token).
fn cap_present(caps: &[u8], want: &[u8]) -> bool {
    caps.split(|&b| b == b' ' || b == b'\n' || b == 0).any(|tok| tok == want)
}

/// Append a pkt-line (four-hex length header covering itself, then the payload),
/// traced as `packet_buf_write()` traces it (pkt-line.c:161).
fn pkt_line(out: &mut Vec<u8>, payload: &[u8]) {
    crate::trace::packet_trace(payload, true);
    frame(out, payload);
}

/// Frame a pkt-line without tracing it, as `send_sideband()` writes (sideband.c:443-470).
fn frame(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend_from_slice(format!("{:04x}", payload.len() + 4).as_bytes());
    out.extend_from_slice(payload);
}

/// Append a flush packet, `packet_buf_flush()` (pkt-line.c:122-126).
fn flush_pkt(out: &mut Vec<u8>) {
    crate::trace::packet_trace(b"0000", true);
    out.extend_from_slice(b"0000");
}

/// `packet_flush()` (pkt-line.c:93-98).
fn write_flush(out: &mut impl Write) -> std::io::Result<()> {
    crate::trace::packet_trace(b"0000", true);
    out.write_all(b"0000")
}

/// One band of a side-band stream: `send_sideband()` (sideband.c:443-470), which
/// does not trace.
fn write_band(out: &mut impl Write, band: u8, data: &[u8]) -> std::io::Result<()> {
    let mut framed = Vec::with_capacity(data.len() + 5);
    framed.extend_from_slice(format!("{:04x}", data.len() + 5).as_bytes());
    framed.push(band);
    framed.extend_from_slice(data);
    out.write_all(&framed)
}

/// Write one pkt-line to a stream.
fn write_pkt(out: &mut impl Write, payload: &[u8]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(payload.len() + 4);
    pkt_line(&mut buf, payload);
    out.write_all(&buf)
}

/// The `pack-objects` child's stderr, as `create_pack_file()` forwards it:
/// read in `char progress[128]` pieces and each sent at once with
/// `send_client_data(2, progress, sz, …)` (upload-pack.c:303, 441-445).
/// `send_sideband()` writes with `write_or_die()`; a client that has gone away
/// surfaces on the pack's band-1 write that follows.
fn relay_on_band_2(bytes: &[u8]) {
    let mut out = std::io::stdout().lock();
    for piece in bytes.chunks(128) {
        let _ = write_band(&mut out, 2, piece);
    }
    let _ = out.flush();
}

/// Read one pkt-line: `None` on flush (`0000`), else its payload with the header
/// stripped. A missing/short header or a non-hex length is a protocol error.
fn read_pkt(r: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut hdr = [0u8; 4];
    read_exact(r, &mut hdr).map_err(|_| anyhow::anyhow!("the remote end hung up unexpectedly"))?;
    let len = u16::from_str_radix(
        std::str::from_utf8(&hdr).map_err(|_| anyhow::anyhow!("protocol error: bad line length character"))?,
        16,
    )
    .map_err(|_| anyhow::anyhow!("protocol error: bad line length character"))?;
    // `packet_read_with_status()` traces what it read (pkt-line.c:434-445, :502-505).
    match len {
        0 => {
            crate::trace::packet_trace(b"0000", false);
            Ok(None)
        }
        1..=4 => {
            match len {
                1 => crate::trace::packet_trace(b"0001", false),
                2 => crate::trace::packet_trace(b"0002", false),
                4 => crate::trace::packet_trace(b"", false),
                _ => {}
            }
            Ok(Some(Vec::new()))
        }
        _ => {
            let mut buf = vec![0u8; len as usize - 4];
            read_exact(r, &mut buf)?;
            crate::trace::packet_trace(&buf, false);
            Ok(Some(buf))
        }
    }
}

fn read_exact(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<()> {
    let mut off = 0;
    while off < buf.len() {
        match r.read(&mut buf[off..])? {
            0 => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof")),
            n => off += n,
        }
    }
    Ok(())
}

/// Why a long option could not be resolved to a single table entry.
enum LongError {
    /// No entry matched, even as an abbreviation.
    Unknown,
    /// Two or more matched. Carries the two git names in its message, which are
    /// the *last* two matches in table order — that is what git's
    /// `abbrev_option`/`ambiguous_option` pair ends up holding.
    Ambiguous(String, String),
}

/// Resolve the text after `--` (with any `=value` already split off) against the
/// option table, honouring exact matches, `no-` negation, and unique-prefix
/// abbreviation.
///
/// Each entry is tried plain first and then negated, matching the order git
/// scans in; an exact match returns immediately, so a later exact spelling wins
/// over an earlier abbreviation.
fn resolve_long(name: &str) -> Result<Resolved, LongError> {
    let mut matches: Vec<Resolved> = Vec::new();

    for (index, long) in LONG_OPTS.iter().enumerate() {
        for negated in [false, true] {
            let spelling = if negated {
                format!("no-{long}")
            } else {
                (*long).to_owned()
            };
            if spelling == name {
                return Ok(Resolved { index, negated });
            }
            if !name.is_empty() && spelling.starts_with(name) {
                matches.push(Resolved { index, negated });
            }
        }
    }

    match matches.len() {
        0 => Err(LongError::Unknown),
        1 => Ok(matches[0]),
        n => Err(LongError::Ambiguous(
            matches[n - 2].name(),
            matches[n - 1].name(),
        )),
    }
}

/// Validate a `--timeout` value the way git's `git_parse_int` does, returning
/// the diagnostic line git would print on failure.
///
/// Accepted: optional leading whitespace, an optional sign, a base-0 integer
/// (so `0x10` is hex and `010` is octal), and an optional `k`/`m`/`g` magnitude
/// suffix. The result must fit in an `i32`.
fn parse_timeout(value: &str, name: &str) -> Result<i32, String> {
    if value.is_empty() {
        return Err(format!("error: option `{name}' expects a numerical value"));
    }
    let invalid =
        || format!("error: option `{name}' expects an integer value with an optional k/m/g suffix");

    let rest = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (negative, rest) = match rest.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, rest.strip_prefix('+').unwrap_or(rest)),
    };

    // Base 0, exactly as strtoimax reads it.
    let (radix, digits) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X"))
    {
        (16, r)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (8, &rest[1..])
    } else {
        (10, rest)
    };

    let split = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    let (number, tail) = digits.split_at(split);
    if number.is_empty() {
        return Err(invalid());
    }
    let mut magnitude: i128 = match i128::from_str_radix(number, radix) {
        Ok(v) => v,
        // Longer than an i128 can hold; git reports this as out of range.
        Err(_) => return Err(range_error(value, name)),
    };

    // At most one magnitude suffix, and nothing may follow it.
    if !tail.is_empty() {
        let mut chars = tail.chars();
        let suffix = chars.next().expect("tail is non-empty");
        let Some((_, factor)) = MAGNITUDES.iter().find(|(c, _)| *c == suffix) else {
            return Err(invalid());
        };
        if chars.next().is_some() {
            return Err(invalid());
        }
        magnitude *= factor;
    }

    if negative {
        magnitude = -magnitude;
    }
    i32::try_from(magnitude).map_err(|_| range_error(value, name))
}

/// git's out-of-range diagnostic, which quotes the value exactly as written,
/// magnitude suffix included.
fn range_error(value: &str, name: &str) -> String {
    format!(
        "error: value {value} for option `{name}' not in range [{},{}]",
        i32::MIN,
        i32::MAX
    )
}

/// Expand a leading `~` against `$HOME`, as `enter_repo()` does.
///
/// `~<user>` needs a passwd lookup that the vendored crates do not provide, so
/// it is refused rather than passed through unexpanded — silently treating it as
/// a literal path would report "not a git repository" for a directory that
/// exists.
fn expand_tilde(path: &str) -> Result<PathBuf, String> {
    let Some(rest) = path.strip_prefix('~') else {
        return Ok(PathBuf::from(path));
    };
    if !rest.is_empty() && !rest.starts_with('/') {
        return Err(format!(
            "~<user> expansion in {path:?} is not ported: it needs a passwd-database lookup that \
             the vendored crates do not provide"
        ));
    }
    let Some(home) = std::env::var_os("HOME") else {
        return Ok(PathBuf::from(path));
    };
    let mut out = PathBuf::from(home);
    if let Some(tail) = rest.strip_prefix('/') {
        out.push(tail);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Protocol v2: serve.c, ls-refs.c, protocol-caps.c and upload-pack.c's v2 half.
// ---------------------------------------------------------------------------

/// git's `die()` inside the v2 serve loop: the reason, which the caller reports
/// as `fatal: <reason>` on stderr before exiting 128. Any `ERR` pkt-line the
/// client is owed has already been written by then, exactly as
/// `packet_writer_error()` + `die()` pair up in upload-pack.c.
struct Die(String);

impl From<std::io::Error> for Die {
    fn from(e: std::io::Error) -> Self {
        // A client that stopped reading is not a protocol error. Stock
        // `git upload-pack` leaves `SIGPIPE` at its default disposition and is
        // killed by the signal the moment it writes into the closed pipe, so it
        // says nothing at all; the Rust runtime sets `SIGPIPE` to `SIG_IGN`
        // before `main`, which turns the same event into `EPIPE` here and used to
        // reach the caller as `fatal: Broken pipe (os error 32)`.
        //
        // It is the *server* side of an ordinary `git fetch --dry-run`: the
        // client takes the advertisement, decides it wants no pack and hangs up,
        // and the stray line landed on the user's terminal ahead of the fetch's
        // own summary. [`crate::sigpipe::exit_broken_pipe`] stages git's death
        // instead — signal 13, nothing on stderr.
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            crate::sigpipe::exit_broken_pipe();
        }
        Die(e.to_string())
    }
}

/// `die!` with `format!` syntax, for the many one-line protocol errors.
macro_rules! die {
    ($($arg:tt)*) => { return Err(Die(format!($($arg)*))) };
}

/// One pkt-line as `packet_reader_read()` classifies it.
#[derive(PartialEq, Eq)]
enum Pkt {
    /// A normal line, with the trailing newline chomped
    /// (`PACKET_READ_CHOMP_NEWLINE`).
    Line(Vec<u8>),
    /// `0000`.
    Flush,
    /// `0001`.
    Delim,
    /// `0002`.
    ResponseEnd,
    /// The peer closed the connection (`PACKET_READ_EOF`).
    Eof,
}

/// A one-packet-lookahead reader, the shape `packet_reader_peek()` /
/// `packet_reader_read()` give the v2 serve loop: `process_request` has to look
/// at a flush without consuming it, so the command that follows sees the same
/// terminator it would have seen after a delim.
struct PktReader<R: Read> {
    inner: R,
    peeked: Option<Pkt>,
}

impl<R: Read> PktReader<R> {
    fn new(inner: R) -> Self {
        PktReader { inner, peeked: None }
    }

    fn peek(&mut self) -> Result<&Pkt, Die> {
        if self.peeked.is_none() {
            self.peeked = Some(self.read_raw()?);
        }
        Ok(self.peeked.as_ref().expect("just filled"))
    }

    fn read(&mut self) -> Result<Pkt, Die> {
        match self.peeked.take() {
            Some(p) => Ok(p),
            None => self.read_raw(),
        }
    }

    fn read_raw(&mut self) -> Result<Pkt, Die> {
        let mut hdr = [0u8; 4];
        let mut off = 0;
        while off < 4 {
            match self.inner.read(&mut hdr[off..])? {
                // A clean EOF only at a packet boundary is `PACKET_READ_EOF`.
                0 if off == 0 => return Ok(Pkt::Eof),
                0 => die!("protocol error: bad line length character: {}", String::from_utf8_lossy(&hdr[..off])),
                n => off += n,
            }
        }
        let text = std::str::from_utf8(&hdr)
            .map_err(|_| Die("protocol error: bad line length character".into()))?;
        let len = u16::from_str_radix(text, 16)
            .map_err(|_| Die(format!("protocol error: bad line length character: {text}")))?;
        // `packet_read_with_status()` traces what it read (pkt-line.c:434-445, :502-505).
        match len {
            0 => {
                crate::trace::packet_trace(b"0000", false);
                Ok(Pkt::Flush)
            }
            1 => {
                crate::trace::packet_trace(b"0001", false);
                Ok(Pkt::Delim)
            }
            2 => {
                crate::trace::packet_trace(b"0002", false);
                Ok(Pkt::ResponseEnd)
            }
            3 => die!("protocol error: bad line length 3"),
            4 => {
                crate::trace::packet_trace(b"", false);
                Ok(Pkt::Line(Vec::new()))
            }
            _ => {
                let mut buf = vec![0u8; len as usize - 4];
                read_exact(&mut self.inner, &mut buf)?;
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                }
                crate::trace::packet_trace(&buf, false);
                Ok(Pkt::Line(buf))
            }
        }
    }
}

/// `struct packet_writer`: every v2 response line goes through here so that a
/// client which negotiated `sideband-all` gets the whole exchange multiplexed —
/// section headers on band 1 and errors on band 3 — instead of only the pack.
struct PktWriter<W: Write> {
    out: W,
    /// `writer->use_sideband`, set by the `sideband-all` fetch argument.
    sideband: bool,
}

impl<W: Write> PktWriter<W> {
    /// `packet_writer_write()`. The caller supplies the trailing newline, as
    /// git's format strings do.
    fn write(&mut self, line: &str) -> Result<(), Die> {
        let mut payload = Vec::with_capacity(line.len() + 1);
        if self.sideband {
            payload.push(1);
        }
        payload.extend_from_slice(line.as_bytes());
        write_pkt(&mut self.out, &payload)?;
        Ok(())
    }

    /// `packet_writer_error()`: `ERR ` in front, or band 3 under `sideband-all`.
    fn error(&mut self, msg: &str) -> Result<(), Die> {
        let mut payload = Vec::with_capacity(msg.len() + 4);
        if self.sideband {
            payload.push(3);
        } else {
            payload.extend_from_slice(b"ERR ");
        }
        payload.extend_from_slice(msg.as_bytes());
        write_pkt(&mut self.out, &payload)?;
        self.out.flush()?;
        Ok(())
    }

    /// One raw band of pack data. Never routed through `sideband`: in v2 the
    /// pack is always multiplexed, `sideband-all` or not
    /// (`data.use_sideband = LARGE_PACKET_MAX`, upload-pack.c:1778).
    fn band(&mut self, band: u8, data: &[u8]) -> Result<(), Die> {
        write_band(&mut self.out, band, data)?;
        Ok(())
    }

    /// `packet_delim()` (pkt-line.c:100-105).
    fn delim(&mut self) -> Result<(), Die> {
        crate::trace::packet_trace(b"0001", true);
        self.out.write_all(b"0001")?;
        Ok(())
    }

    fn flush_pkt(&mut self) -> Result<(), Die> {
        write_flush(&mut self.out)?;
        self.out.flush()?;
        Ok(())
    }
}

/// `lsrefs.unborn` (ls-refs.c:16-42).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unborn {
    /// Neither advertised nor honoured.
    Ignore,
    /// Honoured when the client asks, but not advertised.
    Allow,
    /// Honoured and advertised as `ls-refs=unborn`. The default.
    Advertise,
}

/// The v2 capability set this server advertises, and the config behind it.
///
/// Every entry is a capability whose honouring code is in this module. One of
/// git's is deliberately withheld:
///
///   * **`packfile-uris`** (`uploadpack.blobPackfileURI`), which needs
///     `pack-objects` to emit URI lines ahead of the pack; the pack here is one
///     finished `Vec<u8>`.
struct V2Config {
    /// `lsrefs.unborn`.
    unborn: Unborn,
    /// The v0 want policy, reused for `uploadpack.allowFilter`. The three
    /// `allow*SHA1InWant` bits it also carries are v0-only: git's `check_non_tip`
    /// is called from `receive_needs()` alone (upload-pack.c:1181), so a v2
    /// `want` is accepted for any object the repository has.
    policy: WantPolicy,
    /// `uploadpack.allowRefInWant` — accept `want-ref <ref>` and answer with a
    /// `wanted-refs` section.
    ref_in_want: bool,
    /// `uploadpack.allowSidebandAll` — accept `sideband-all` and multiplex the
    /// whole response, not just the pack.
    sideband_all: bool,
    /// `transfer.advertiseSID` — advertise this process's trace2 session id, and
    /// accept the client's.
    session_id: Option<String>,
    /// `transfer.advertiseObjectInfo` — advertise and serve `object-info`.
    object_info: bool,
    /// The `<pr-info>` of the `promisor-remote` capability, from
    /// `promisor.advertise` and `promisor.sendFields` (`promisor_remote_info()`).
    /// `None` withholds the capability entirely, which is git's default.
    promisor_info: Option<String>,
    /// `uploadpack.advertiseBundleURIs` — advertise and serve `bundle-uri`
    /// (`bundle_uri_advertise()`, bundle-uri.c:929-941: a `maybe_bool` read
    /// once, defaulting to off).
    bundle_uri: bool,
    /// The repository's hash algorithm, which the client must agree with.
    object_format: String,
}

impl V2Config {
    fn from_repo(repo: &gix::Repository) -> Self {
        let config = repo.config_snapshot();
        let unborn = match config.string("lsrefs.unborn").map(|v| v.to_string()).as_deref() {
            Some("allow") => Unborn::Allow,
            Some("ignore") => Unborn::Ignore,
            // Missing, `advertise`, or — where git dies on a misconfigured
            // server — anything else.
            _ => Unborn::Advertise,
        };
        V2Config {
            unborn,
            policy: WantPolicy::from_config(repo),
            ref_in_want: config.boolean("uploadpack.allowRefInWant").unwrap_or(false),
            sideband_all: config.boolean("uploadpack.allowSidebandAll").unwrap_or(false),
            session_id: config
                .boolean("transfer.advertiseSID")
                .unwrap_or(false)
                .then(|| crate::trace2::session_id().to_owned()),
            object_info: config.boolean("transfer.advertiseObjectInfo").unwrap_or(false),
            promisor_info: gix::promisor::remote_info(repo),
            bundle_uri: config
                .boolean("uploadpack.advertiseBundleURIs")
                .unwrap_or(false),
            object_format: repo.object_hash().to_string(),
        }
    }

    /// The values of the `fetch=` capability, in git's order
    /// (`upload_pack_advertise()`, upload-pack.c:1843-1857) minus the withheld
    /// `packfile-uris`. `shallow` leads, as it does in git, and is unconditional:
    /// the boundary computation behind it needs no config.
    fn fetch_values(&self) -> String {
        let mut v = String::from("shallow wait-for-done");
        if self.policy.filter {
            v.push_str(" filter");
        }
        if self.ref_in_want {
            v.push_str(" ref-in-want");
        }
        if self.sideband_all {
            v.push_str(" sideband-all");
        }
        v
    }
}

/// `die()` on a refused `upload_pack_config()` value: any `error:` lines, then
/// the `fatal:` line, exit 128.
fn die_on_rejection(rejection: crate::default_config::Rejection) -> ExitCode {
    let fatal = rejection.into_fatal();
    if !fatal.is_empty() {
        crate::fatal::write_report("fatal: ", &fatal);
    }
    ExitCode::from(128)
}

/// Write [`v2_advertisement`] to stdout. A refused configuration value still
/// lets the capabilities ahead of `fetch` out, as git's per-line writes do.
fn write_v2_advertisement(repo: &gix::Repository) -> Result<ExitCode> {
    let (adv, refused) = v2_advertisement(repo)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&adv)?;
    out.flush()?;
    Ok(refused.map_or(ExitCode::SUCCESS, die_on_rejection))
}

/// `protocol_v2_advertise_capabilities()` (serve.c:186-216): `version 2`, then
/// one pkt-line per advertised capability in table order, then a flush.
///
/// `fetch`'s advertise callback is `upload_pack_advertise()`, which runs
/// `get_upload_pack_config()` (upload-pack.c:1835-1841); a value it refuses
/// dies after `version 2`, `agent` and `ls-refs` have been written. That is the
/// `Some` half of the return, with the buffer cut where git stopped.
fn v2_advertisement(
    repo: &gix::Repository,
) -> Result<(Vec<u8>, Option<crate::default_config::Rejection>)> {
    let cfg = V2Config::from_repo(repo);
    let mut out = Vec::new();
    pkt_line(&mut out, b"version 2\n");
    pkt_line(&mut out, format!("agent={}\n", super::version::user_agent_sanitized()).as_bytes());
    match cfg.unborn {
        Unborn::Advertise => pkt_line(&mut out, b"ls-refs=unborn\n"),
        _ => pkt_line(&mut out, b"ls-refs\n"),
    }
    if let Err(rejection) = crate::cmd_config::validate_upload_pack(repo) {
        return Ok((out, Some(rejection)));
    }
    pkt_line(&mut out, format!("fetch={}\n", cfg.fetch_values()).as_bytes());
    pkt_line(&mut out, b"server-option\n");
    pkt_line(&mut out, format!("object-format={}\n", cfg.object_format).as_bytes());
    if let Some(sid) = &cfg.session_id {
        pkt_line(&mut out, format!("session-id={sid}\n").as_bytes());
    }
    // `object_info_advertise()` (serve.c:95-107, git 2.56) names the attributes
    // `cap_object_info()` can answer.
    if cfg.object_info {
        pkt_line(&mut out, b"object-info=size type\n");
    }
    // `bundle-uri` sits between `object-info` and `promisor-remote` in git's
    // `capabilities[]` table (serve.c:170-183) and is advertised only when
    // `uploadpack.advertiseBundleURIs` says so.
    if cfg.bundle_uri {
        pkt_line(&mut out, b"bundle-uri\n");
    }
    // Last in git's `capabilities[]` table (serve.c:180-183).
    if let Some(info) = &cfg.promisor_info {
        pkt_line(&mut out, format!("promisor-remote={info}\n").as_bytes());
    }
    flush_pkt(&mut out);
    Ok((out, None))
}

/// `protocol_v2_serve_loop()` (serve.c:356-372): advertise unless this is a
/// stateless RPC, then serve one request (stateless) or requests until the
/// client closes the connection.
fn serve_v2(repo: &gix::Repository, stateless_rpc: bool) -> Result<ExitCode> {
    if !stateless_rpc {
        let code = write_v2_advertisement(repo)?;
        if code != ExitCode::SUCCESS {
            return Ok(code);
        }
    }
    let cfg = V2Config::from_repo(repo);
    let mut reader = PktReader::new(std::io::stdin());
    let result = if stateless_rpc {
        process_request(repo, &cfg, &mut reader).map(|_| ())
    } else {
        loop {
            match process_request(repo, &cfg, &mut reader) {
                Ok(true) => break Ok(()),
                Ok(false) => continue,
                Err(e) => break Err(e),
            }
        }
    };
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(Die(msg)) => {
            crate::fatal::write_report("fatal: ", &msg);
            Ok(ExitCode::from(128))
        }
    }
}

/// Which command a request selected.
#[derive(Clone, Copy)]
enum V2Command {
    LsRefs,
    Fetch,
    ObjectInfo,
    BundleUri,
}

/// `process_request()` (serve.c:280-354): read `command=<name>` and the client's
/// capability lines up to the delim (or flush), then run the command. Returns
/// `true` when the client is done with the connection.
fn process_request(
    repo: &gix::Repository,
    cfg: &V2Config,
    reader: &mut PktReader<std::io::Stdin>,
) -> Result<bool, Die> {
    if matches!(reader.peek()?, Pkt::Eof) {
        return Ok(true);
    }

    let mut command: Option<V2Command> = None;
    let mut seen_capability_or_command = false;
    // `client_hash_algo` starts at SHA-1, so a client that says nothing is held
    // to it (serve.c:17).
    let mut client_hash = String::from("sha1");

    loop {
        match reader.peek()? {
            Pkt::Eof => die!("unexpected end of request"),
            Pkt::Line(_) => {
                let Pkt::Line(line) = reader.read()? else {
                    unreachable!("just peeked a line")
                };
                let key = String::from_utf8_lossy(&line).into_owned();
                if let Some(name) = key.strip_prefix("command=") {
                    if command.is_some() {
                        die!("command '{name}' requested after already requesting a command");
                    }
                    command = Some(match name {
                        "ls-refs" => V2Command::LsRefs,
                        "fetch" => V2Command::Fetch,
                        "object-info" if cfg.object_info => V2Command::ObjectInfo,
                        "bundle-uri" if cfg.bundle_uri => V2Command::BundleUri,
                        _ => die!("invalid command '{name}'"),
                    });
                } else if !receive_client_capability(repo, cfg, &key, &mut client_hash)? {
                    die!("unknown capability '{key}'");
                }
                seen_capability_or_command = true;
            }
            // Not consumed: the command's own argument loop reads it as its
            // terminating flush (serve.c:322-329).
            Pkt::Flush => {
                if !seen_capability_or_command {
                    return Ok(true);
                }
                break;
            }
            Pkt::Delim => {
                reader.read()?;
                break;
            }
            Pkt::ResponseEnd => die!("unexpected response end packet"),
        }
    }

    let Some(command) = command else {
        die!("no command requested");
    };
    if client_hash != cfg.object_format {
        die!(
            "mismatched object format: server {}; client {client_hash}",
            cfg.object_format
        );
    }

    let mut writer = PktWriter { out: std::io::stdout(), sideband: false };
    match command {
        V2Command::LsRefs => ls_refs_command(repo, cfg, reader, &mut writer)?,
        V2Command::Fetch => fetch_command(repo, cfg, reader, &mut writer)?,
        V2Command::ObjectInfo => object_info_command(repo, reader, &mut writer)?,
        V2Command::BundleUri => bundle_uri_command(repo, reader, &mut writer)?,
    }
    Ok(false)
}

/// `receive_client_capability()` (serve.c:241-252): accept a non-command
/// capability the server advertised, or report that it is unknown. `agent` and
/// `server-option` carry no server-side effect; `object-format` picks the hash
/// the client will be held to; `session-id` is only accepted when it was
/// advertised.
///
/// `promisor-remote` is likewise only accepted when it was advertised, and its
/// value — the `;`-joined names the client picked out of the advertisement — is
/// handed to `mark_promisor_remotes_as_accepted()`, which warns about every name
/// that is not one of this repository's promisor remotes. What git does with the
/// accepted set afterwards is pass `--missing=allow-promisor` to the
/// `pack-objects` child (upload-pack.c:338), which stops that child dying on an
/// object the repository does not have. This server spawns no such child: it
/// builds the pack in process from `push_proto::reachable_objects`, which drops
/// a tip it cannot find and falls back rather than failing, so there is no
/// second knob for the accepted set to turn.
fn receive_client_capability(
    repo: &gix::Repository,
    cfg: &V2Config,
    key: &str,
    client_hash: &mut String,
) -> Result<bool, Die> {
    let (name, value) = match key.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (key, None),
    };
    Ok(match name {
        "agent" | "server-option" => true,
        "object-format" => {
            if let Some(v) = value {
                v.clone_into(client_hash);
            }
            true
        }
        // git logs the client's id via trace2; there is nothing else to do with
        // it, and it is refused outright when `transfer.advertiseSID` is off.
        "session-id" => cfg.session_id.is_some(),
        // Unlike `session-id`, this one is *not* gated on having advertised it:
        // `receive_client_capability()` admits a capability whose
        // `advertise(r, NULL)` returns non-zero, and `promisor_remote_advertise()`
        // returns 1 unconditionally when asked with a NULL buffer (serve.c:33-44) —
        // it only consults `promisor.advertise` when actually building the value.
        // Verified against stock 2.55.0, which answers a `promisor-remote=` sent to
        // a server with `promisor.advertise=false` normally rather than dying.
        // A valueless `promisor-remote` is refused since 2.56 (serve.c:49-50);
        // before, `mark_promisor_remotes_as_accepted()` dereferenced the NULL.
        "promisor-remote" => match value {
            Some(names) => {
                gix::promisor::accept_reply(repo, names);
                true
            }
            None => die!("promisor-remote capability requires an argument"),
        },
        _ => false,
    })
}

/// `ls_refs()` (ls-refs.c:161-216): HEAD (possibly unborn) first, then every ref
/// that survives `uploadpack.hideRefs` and the client's `ref-prefix` filters.
fn ls_refs_command(
    repo: &gix::Repository,
    cfg: &V2Config,
    reader: &mut PktReader<std::io::Stdin>,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<(), Die> {
    /// `TOO_MANY_PREFIXES` (ls-refs.c:48): past this the prefix list can no
    /// longer be the comprehensive list it is meant to be, so it is dropped.
    const TOO_MANY_PREFIXES: usize = 65536;

    // `repo_config(the_repository, ls_refs_config, &data)` comes before the
    // argument loop (ls-refs.c:171). Its only callback is
    // `parse_hide_refs_config()`, so a valueless hideRefs is the one refusal.
    let hidden = match super::receive_pack::hide_ref_patterns_checked(
        crate::config::walk_config_after_enter_repo(repo),
        "uploadpack",
    ) {
        Ok(hidden) => hidden,
        Err(entry) => {
            crate::fatal::write_report("error: ", &format!("missing value for '{}'", entry.key));
            return Err(Die(entry.origin.die_linenr(&entry.key)));
        }
    };

    let mut peel = false;
    let mut symrefs = false;
    let mut unborn = false;
    let mut prefixes: Vec<String> = Vec::new();

    loop {
        match reader.read()? {
            Pkt::Line(line) => {
                let arg = String::from_utf8_lossy(&line).into_owned();
                match arg.as_str() {
                    "peel" => peel = true,
                    "symrefs" => symrefs = true,
                    "unborn" => unborn = cfg.unborn != Unborn::Ignore,
                    _ => match arg.strip_prefix("ref-prefix ") {
                        Some(p) if prefixes.len() < TOO_MANY_PREFIXES => prefixes.push(p.to_owned()),
                        Some(_) => {}
                        None => die!("unexpected line: '{arg}'"),
                    },
                }
            }
            Pkt::Flush => break,
            _ => die!("expected flush after ls-refs arguments"),
        }
    }
    if prefixes.len() >= TOO_MANY_PREFIXES {
        prefixes.clear();
    }

    let matches = |name: &str| {
        !super::receive_pack::ref_is_hidden(&hidden, name)
            && (prefixes.is_empty() || prefixes.iter().any(|p| name.starts_with(p)))
    };

    // `send_possibly_unborn_head()` (ls-refs.c:123-146). An unborn HEAD is only
    // reported when the client asked for both `unborn` and `symrefs`, because
    // the target is the only useful part of that line.
    if matches("HEAD") {
        match repo.head().map(|h| h.kind) {
            Ok(gix::head::Kind::Symbolic(r)) => {
                let target = r.name.as_bstr().to_string();
                let oid = repo
                    .find_reference(r.name.as_ref())
                    .ok()
                    .and_then(|mut r| r.follow_to_object().ok())
                    .map(|id| id.detach());
                if let Some(oid) = oid {
                    let peeled = peel.then(|| peeled_oid(repo, oid)).flatten();
                    send_v2_ref(writer, Some(oid), "HEAD", symrefs.then_some(target.as_str()), peeled)?;
                }
            }
            Ok(gix::head::Kind::Detached { target, .. }) => {
                let peeled = peel.then(|| peeled_oid(repo, target)).flatten();
                send_v2_ref(writer, Some(target), "HEAD", None, peeled)?;
            }
            Ok(gix::head::Kind::Unborn(name)) => {
                if unborn && symrefs {
                    let target = name.as_bstr().to_string();
                    send_v2_ref(writer, None, "HEAD", Some(target.as_str()), None)?;
                }
            }
            Err(_) => {}
        }
    }

    let platform = repo.references().map_err(|e| Die(e.to_string()))?;
    for reference in platform.all().map_err(|e| Die(e.to_string()))? {
        let Ok(mut reference) = reference else { continue };
        let name = reference.name().as_bstr().to_string();
        if !matches(&name) {
            continue;
        }
        let symref_target = match reference.target() {
            gix::refs::TargetRef::Symbolic(target) => Some(target.as_bstr().to_string()),
            gix::refs::TargetRef::Object(_) => None,
        };
        let Ok(id) = reference.follow_to_object() else { continue };
        let oid = id.detach();
        let peeled = peel.then(|| peeled_oid(repo, oid)).flatten();
        send_v2_ref(
            writer,
            Some(oid),
            &name,
            symrefs.then(|| symref_target.as_deref()).flatten(),
            peeled,
        )?;
    }

    writer.flush_pkt()?;
    Ok(())
}

/// `send_ref()`'s line format (ls-refs.c:78-121).
fn send_v2_ref(
    writer: &mut PktWriter<std::io::Stdout>,
    oid: Option<ObjectId>,
    name: &str,
    symref_target: Option<&str>,
    peeled: Option<ObjectId>,
) -> Result<(), Die> {
    let mut line = match oid {
        Some(oid) => format!("{} {name}", oid.to_hex()),
        None => format!("unborn {name}"),
    };
    if let Some(target) = symref_target {
        line.push_str(&format!(" symref-target:{target}"));
    }
    if let Some(peeled) = peeled {
        line.push_str(&format!(" peeled:{}", peeled.to_hex()));
    }
    line.push('\n');
    writer.write(&line)
}

/// `reference_get_peeled_oid()`: the object a tag chain finally names, or `None`
/// when `oid` is not a tag and so does not peel.
fn peeled_oid(repo: &gix::Repository, oid: ObjectId) -> Option<ObjectId> {
    let object = repo.find_object(oid).ok()?;
    if object.kind != gix::objs::Kind::Tag {
        return None;
    }
    object.peel_tags_to_end().ok().map(|o| o.id)
}

/// Everything one `command=fetch` request asked for (`process_args()`,
/// upload-pack.c:1590-1684).
#[derive(Default)]
struct FetchArgs {
    /// `want <oid>` and the ids behind `want-ref`.
    wants: Vec<ObjectId>,
    /// `want-ref <ref>`, answered with a `wanted-refs` section.
    wanted_refs: Vec<(String, ObjectId)>,
    /// git's `have_obj`, which is what gets ACKed: the `have` ids this repository
    /// has and that no earlier have had already marked `THEY_HAVE`. A `have` for
    /// an object we lack is counted but not kept.
    haves: Vec<ObjectId>,
    /// `data->seen_haves`: whether any `have` line arrived at all, however
    /// useless, which is what decides between the ack round and the pack.
    seen_haves: bool,
    done: bool,
    wait_for_done: bool,
    include_tag: bool,
    /// `data->use_thin_pack`, set by the `thin-pack` argument.
    thin: bool,
    /// `data->use_ofs_delta`, set by the `ofs-delta` argument. It reaches
    /// `pack-objects` as `--delta-base-offset` in `create_pack_file()`, so the
    /// deltas name their base by pack offset rather than by object id.
    ofs_delta: bool,
    /// `data->no_progress`, set by the `no-progress` argument: it suppresses the
    /// `progress` option `create_pack_file()` would otherwise pass to the pack
    /// generator, and with it the `Total …` line relayed on band 2.
    no_progress: bool,
    filter: Option<String>,
    /// `data->shallows` plus the `deepen*` request, answered by the
    /// `shallow-info` section in [`send_pack_section`].
    shallow: crate::shallow_serve::Request,
}

/// `upload_pack_v2()` (upload-pack.c:1770-1833): read the arguments, then run
/// the three-state machine — no wants means nothing to do, `have` lines mean an
/// acknowledgment round first, otherwise go straight to the pack.
fn fetch_command(
    repo: &gix::Repository,
    cfg: &V2Config,
    reader: &mut PktReader<std::io::Stdin>,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<(), Die> {
    // `upload_pack_v2()` reads the configuration before the arguments
    // (upload-pack.c:1779).
    if let Err(rejection) = crate::cmd_config::validate_upload_pack(repo) {
        return Err(Die(rejection.into_fatal()));
    }
    let args = process_fetch_args(repo, cfg, reader, writer)?;

    if args.wants.is_empty() && !args.wait_for_done {
        return Ok(());
    }
    if args.seen_haves && !process_haves_and_send_acks(repo, &args, writer)? {
        return Ok(());
    }
    send_pack_section(repo, &args, writer)
}

/// `process_args()`. An argument this server did not advertise support for is a
/// protocol error, not something to ignore: a client that sent `deepen` and got
/// a full pack back would record a shallow boundary it never received.
fn process_fetch_args(
    repo: &gix::Repository,
    cfg: &V2Config,
    reader: &mut PktReader<std::io::Stdin>,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<FetchArgs, Die> {
    let mut args = FetchArgs::default();
    let hidden = super::receive_pack::hide_ref_patterns(repo, "uploadpack");

    loop {
        let line = match reader.read()? {
            Pkt::Line(line) => line,
            Pkt::Flush => break,
            _ => die!("expected flush after fetch arguments"),
        };
        let arg = String::from_utf8_lossy(&line).into_owned();

        // `parse_want()`: an oid we do not have is refused before anything else.
        if let Some(hex) = arg.strip_prefix("want ") {
            let Ok(id) = ObjectId::from_hex(hex.as_bytes()) else {
                die!("git upload-pack: protocol error, expected to get oid, not '{arg}'");
            };
            if repo.find_object(id).is_err() {
                writer.error(&format!("upload-pack: not our ref {}", id.to_hex()))?;
                die!("git upload-pack: not our ref {}", id.to_hex());
            }
            if !args.wants.contains(&id) {
                args.wants.push(id);
            }
            continue;
        }

        // `parse_want_ref()`, gated on `uploadpack.allowRefInWant`.
        if cfg.ref_in_want {
            if let Some(name) = arg.strip_prefix("want-ref ") {
                let resolved = (!super::receive_pack::ref_is_hidden(&hidden, name))
                    .then(|| repo.find_reference(name).ok())
                    .flatten()
                    .and_then(|mut r| r.follow_to_object().ok())
                    .map(|id| id.detach());
                let Some(oid) = resolved else {
                    writer.error(&format!("unknown ref {name}"))?;
                    die!("unknown ref {name}");
                };
                if args.wanted_refs.iter().any(|(r, _)| r == name) {
                    writer.error(&format!("duplicate want-ref {name}"))?;
                    die!("duplicate want-ref {name}");
                }
                args.wanted_refs.push((name.to_owned(), oid));
                if !args.wants.contains(&oid) {
                    args.wants.push(oid);
                }
                continue;
            }
        }

        // `parse_have()`: any `have` line sets `seen_haves`, and `got_oid()`
        // puts an id we have in `have_obj` unless an earlier have already
        // marked it `THEY_HAVE` — as the parent of that have, or itself.
        if let Some(hex) = arg.strip_prefix("have ") {
            args.seen_haves = true;
            if let Ok(id) = ObjectId::from_hex(hex.as_bytes()) {
                if repo.find_object(id).is_ok() && do_got_oid(repo, id) {
                    args.haves.push(id);
                }
            }
            continue;
        }

        match arg.as_str() {
            "thin-pack" => {
                args.thin = true;
                continue;
            }
            // `if (!strcmp(arg, "ofs-delta")) { data->use_ofs_delta = 1; ... }`
            // (`process_args()`). Unlike `thin-pack` this one is acted on: it is
            // what puts `--delta-base-offset` on `pack-objects`' command line.
            "ofs-delta" => {
                args.ofs_delta = true;
                continue;
            }
            // `if (!strcmp(arg, "no-progress")) { data->no_progress = 1; continue; }`
            // (`process_args()`, upload-pack.c:1690).
            "no-progress" => {
                args.no_progress = true;
                continue;
            }
            "include-tag" => {
                args.include_tag = true;
                continue;
            }
            "done" => {
                args.done = true;
                continue;
            }
            "wait-for-done" => {
                args.wait_for_done = true;
                continue;
            }
            "sideband-all" if cfg.sideband_all => {
                writer.sideband = true;
                continue;
            }
            _ => {}
        }

        // `process_deepen_not()` again, with the same bare `die()` — v2 routes the
        // line through the identical helper (upload-pack.c:1662).
        if let Some(message) = deepen_not_refused(repo, &arg) {
            die!("{message}");
        }
        // `shallow <oid>` and the `deepen*` tokens, gated on the `shallow` fetch
        // capability this server advertises.
        match args.shallow.absorb(&arg) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(message) => {
                writer.error(&message)?;
                die!("{message}");
            }
        }

        if cfg.policy.filter {
            if let Some(spec) = arg.strip_prefix("filter ") {
                if args.filter.is_some() {
                    die!("multiple filter-specs cannot be combined");
                }
                let refusal = match filter_refusal(repo, spec) {
                    Ok(refusal) => refusal,
                    Err(message) => die!("{message}"),
                };
                if let Some(err) = refusal {
                    writer.error(&err)?;
                    die!("{err}");
                }
                args.filter = Some(spec.to_owned());
                continue;
            }
        }

        die!("unexpected line: '{arg}'");
    }

    Ok(args)
}

/// `process_haves_and_send_acks()` (upload-pack.c:1710-1726). `true` means go on
/// to the pack, `false` means this round ends with a flush and the client will
/// come back with more `have`s.
fn process_haves_and_send_acks(
    repo: &gix::Repository,
    args: &FetchArgs,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<bool, Die> {
    if args.done {
        return Ok(true);
    }
    // `send_acks()`.
    writer.write("acknowledgments\n")?;
    if args.haves.is_empty() {
        writer.write("NAK\n")?;
    }
    for id in &args.haves {
        writer.write(&format!("ACK {}\n", id.to_hex()))?;
    }
    if !args.wait_for_done && ok_to_give_up(repo, args) {
        writer.write("ready\n")?;
        writer.delim()?;
        return Ok(true);
    }
    writer.flush_pkt()?;
    Ok(false)
}

std::thread_local! {
    /// The objects carrying git's `THEY_HAVE` flag. Object flags live as long as
    /// the process, so the marks one `command=fetch` request left are still set
    /// when the next request on the same connection arrives.
    static THEY_HAVE: std::cell::RefCell<std::collections::HashSet<ObjectId>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// `do_got_oid()` (upload-pack.c:522-549): mark a commit's parents `THEY_HAVE`,
/// then report whether the have itself was not yet marked — the only case in
/// which it joins `have_obj` and is ACKed.
fn do_got_oid(repo: &gix::Repository, id: ObjectId) -> bool {
    THEY_HAVE.with(|set| {
        let mut set = set.borrow_mut();
        if let Ok(commit) = repo.find_commit(id) {
            for parent in commit.parent_ids() {
                set.insert(parent.detach());
            }
        }
        set.insert(id)
    })
}

/// `ok_to_give_up()` (upload-pack.c:561-571): negotiation can stop once every
/// `want` can reach one of the objects the client said it has, i.e. once the
/// common history is deep enough to cut the pack at.
fn ok_to_give_up(repo: &gix::Repository, args: &FetchArgs) -> bool {
    if args.haves.is_empty() {
        return false;
    }
    // `can_all_from_reach_with_flag(&data->want_obj, THEY_HAVE, ...)`: any object
    // carrying the flag will do, not only the ones that were ACKed.
    let they_have: Vec<ObjectId> = THEY_HAVE.with(|set| set.borrow().iter().copied().collect());
    args.wants.iter().all(|want| {
        let Some(want) = peel_to_commit(repo, *want) else {
            return false;
        };
        they_have.iter().any(|have| {
            // `have` is an ancestor of `want` exactly when it is their merge base.
            repo.merge_base(want, *have)
                .map(|base| base.detach() == *have)
                .unwrap_or(false)
        })
    })
}

/// `abort_msg` (upload-pack.c:306-307).
const PACK_ABORTED: &str = "aborting due to possible repository corruption on the remote side.";

/// What `create_pack_file()` (upload-pack.c:299-341) hands to
/// `odb_generate_pack()`, which runs `pack-objects --revs --stdout` with it.
struct PackPlan<'a> {
    wants: &'a [ObjectId],
    haves: &'a [ObjectId],
    /// The window a deepening request computed.
    boundary: Option<&'a crate::shallow_serve::Boundary>,
    client_shallow: &'a [ObjectId],
    /// `--filter=<spec>`.
    filter: Option<&'a str>,
    /// `--include-tag`.
    include_tag: bool,
    /// `--thin`.
    thin: bool,
    /// `--delta-base-offset`: off until the client asks, because a receiver that
    /// predates offset deltas cannot read them.
    ofs_delta: bool,
    /// `--progress`, unless the client sent `no-progress`.
    progress: bool,
}

impl PackPlan<'_> {
    /// Run the child's work. A `die()` of its own goes where its stderr does, and
    /// this process reports the child's death (upload-pack.c:466-469): `None`, for
    /// the caller to close the stream with [`PACK_ABORTED`] on band 3 and die.
    fn generate(&self, repo: &gix::Repository) -> Option<Vec<u8>> {
        gix::promisor::set_warning_sink(|line| crate::progress::write_stderr(line.as_bytes()));
        match self.pack(repo) {
            Ok(pack) => Some(pack),
            Err(message) => {
                crate::progress::write_stderr(format!("fatal: {message}\n").as_bytes());
                crate::fatal::write_report("error: ", "git upload-pack: git-pack-objects died with error.");
                None
            }
        }
    }

    fn pack(&self, repo: &gix::Repository) -> std::result::Result<Vec<u8>, String> {
        let mut wants = self.wants.to_vec();
        let mut haves = self.haves.to_vec();
        // `data->shallow_nr`: a `shallow` line in either direction hands the child the
        // whole graft list (upload-pack.c:312-315) — this repository's own cutoffs, the
        // ones `send_shallow()` registered and the client's (:787-834, :905-914).
        let mut shallows: Vec<ObjectId> = self.client_shallow.to_vec();
        if let Some(boundary) = self.boundary {
            shallows.extend_from_slice(&boundary.shallow);
            // `send_unshallow()` (:802-834): the parents behind a cutoff that went away
            // are wanted, and the commit itself joins `extra_edge_obj`, which follows
            // the haves (:322-324).
            for id in &boundary.unshallow {
                let commit = repo.find_commit(*id).map_err(|_| format!("unable to parse commit {id}"))?;
                wants.extend(commit.parent_ids().map(|parent| parent.detach()));
                haves.push(*id);
            }
        }
        if !shallows.is_empty() {
            shallows.extend(repo.shallow_commits().ok().flatten().iter().flat_map(|own| own.iter().copied()));
        }
        let filter = match self.filter {
            Some(spec) => Some(gently_parse_list_objects_filter(spec.as_bytes(), false)?),
            None => None,
        };
        let request = super::pack_objects::PackRequest {
            wants: &wants,
            haves: &haves,
            shallows: &shallows,
            shallow: !shallows.is_empty(),
            filter: filter.as_ref(),
            thin: self.thin,
        };
        let mut listing = super::pack_objects::list_for_pack(repo, &request)?;
        // A shallow clone depends on `include-tag`: its tags are never `want`ed, so a
        // tag whose target landed inside the window arrives only if the pack carries
        // it (`write_followtags()`, clone.c:686-700).
        if self.include_tag {
            add_included_tags(repo, &mut listing.objects);
        }
        super::pack_objects::pack_for_upload(&listing, self.ofs_delta, self.progress).map_err(|e| format!("{e:#}"))
    }
}

/// The `UPLOAD_SEND_PACK` state: the optional `wanted-refs` and `shallow-info`
/// sections, then `packfile` and the pack itself multiplexed on band 1.
fn send_pack_section(
    repo: &gix::Repository,
    args: &FetchArgs,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<(), Die> {
    // `send_wanted_ref_info()` (upload-pack.c:1728-1745).
    if !args.wanted_refs.is_empty() {
        writer.write("wanted-refs\n")?;
        for (name, oid) in &args.wanted_refs {
            writer.write(&format!("{} {name}\n", oid.to_hex()))?;
        }
        writer.delim()?;
    }

    // `send_shallow_info()` (upload-pack.c:1747-1761): the section is written when
    // a deepening was asked for, when the client declared a boundary of its own,
    // or when this repository is itself shallow — and it is skipped entirely
    // otherwise, so an ordinary fetch sees no shallow-info at all.
    if let Some(message) = deepen_conflict(&args.shallow) {
        die!("{message}");
    }
    let deepening = args.shallow.deepen.requested();
    let boundary = deepening.then(|| crate::shallow_serve::compute(repo, &args.wants, &args.shallow));
    if let Some(message) = empty_shallow_window(&args.shallow, boundary.as_ref()) {
        die!("{message}");
    }
    let own: Vec<ObjectId> = repo
        .shallow_commits()
        .ok()
        .flatten()
        .map(|c| c.iter().copied().collect())
        .unwrap_or_default();
    match &boundary {
        Some(boundary) => {
            writer.write("shallow-info\n")?;
            for id in &boundary.shallow {
                writer.write(&format!("shallow {}\n", id.to_hex()))?;
            }
            for id in &boundary.unshallow {
                writer.write(&format!("unshallow {}\n", id.to_hex()))?;
            }
            writer.delim()?;
        }
        // Serving an already-shallow repository: the client is told where this
        // server's own history stops, which is the boundary it inherits.
        None if !own.is_empty() => {
            writer.write("shallow-info\n")?;
            for id in &own {
                writer.write(&format!("shallow {}\n", id.to_hex()))?;
            }
            writer.delim()?;
        }
        None => {}
    }

    writer.write("packfile\n")?;

    let plan = PackPlan {
        wants: &args.wants,
        haves: &args.haves,
        boundary: boundary.as_ref(),
        client_shallow: &args.shallow.client_shallow,
        filter: args.filter.as_deref(),
        include_tag: args.include_tag,
        thin: args.thin,
        ofs_delta: args.ofs_delta,
        progress: !args.no_progress,
    };
    // The pack is always multiplexed in v2, so what `create_pack_file()` relays
    // from the `pack-objects` child always goes to band 2.
    writer.out.flush()?;
    let Some(pack) = crate::progress::with_relay(relay_on_band_2, || plan.generate(repo)) else {
        writer.band(3, PACK_ABORTED.as_bytes())?;
        writer.out.flush()?;
        die!("git upload-pack: {PACK_ABORTED}");
    };
    // The band byte eats one of the 65516 payload bytes a pkt-line can carry,
    // and `relay_pack_data()` holds the pack's last byte back until EOF, so it
    // always arrives in a packet of its own.
    let (body, tail) = pack.split_at(pack.len().saturating_sub(1));
    for chunk in body.chunks(65515).chain((!tail.is_empty()).then_some(tail)) {
        writer.band(1, chunk)?;
    }
    writer.flush_pkt()?;
    Ok(())
}

/// `pack-objects --include-tag`: an annotated tag whose target is already in the
/// pack rides along, so the client ends up with the tag object it will need when
/// it writes `refs/tags/*`. Hidden tags are left out, as they are everywhere else.
fn add_included_tags(repo: &gix::Repository, objects: &mut Vec<ObjectId>) {
    use std::collections::HashSet;
    let present: HashSet<ObjectId> = objects.iter().copied().collect();
    let hidden = super::receive_pack::hide_ref_patterns(repo, "uploadpack");
    let Ok(refs) = repo.references() else { return };
    let Ok(tags) = refs.prefixed("refs/tags/") else { return };
    for reference in tags {
        let Ok(reference) = reference else { continue };
        let name = reference.name().as_bstr().to_string();
        if super::receive_pack::ref_is_hidden(&hidden, &name) {
            continue;
        }
        let gix::refs::TargetRef::Object(oid) = reference.target() else { continue };
        let oid = oid.to_owned();
        if present.contains(&oid) {
            continue;
        }
        // Only a tag *object* is worth adding; a lightweight tag names the
        // commit directly and is already covered by the reachability walk.
        match peeled_oid(repo, oid) {
            Some(peeled) if present.contains(&peeled) => objects.push(oid),
            _ => {}
        }
    }
}

/// `bundle_uri_command()` (bundle-uri.c:954-975): the command takes no
/// arguments, and the whole answer is this repository's `bundle.*` configuration
/// relayed as `key=value` pkt-lines.
///
/// ```c
/// while (packet_reader_read(request) == PACKET_READ_NORMAL)
///         die(_("bundle-uri: unexpected argument: '%s'"), request->line);
/// if (request->status != PACKET_READ_FLUSH)
///         die(_("bundle-uri: expected flush after arguments"));
/// repo_config(r, config_to_packet_line, &writer);
/// packet_writer_flush(&writer);
/// ```
///
/// `config_to_packet_line()` (bundle-uri.c:945-957, v2.56.0) filters on the
/// `bundle.` prefix and writes the key exactly as the configuration file spelled
/// it — lowercased section and variable, subsection verbatim — so a repository
/// with no `bundle.*` keys answers with a bare flush. Every entry is visited in
/// file order, a multi-valued key once per value:
///
/// ```c
/// if (starts_with(key, "bundle.")) {
///         if (value && *value)
///                 packet_write_fmt(writer->fd, "%s=%s", key, value);
///         else
///                 warning(_("config '%s' has no value"), key);
/// }
/// ```
///
/// 2.56 stopped sending a valueless (`[bundle] flag`) or empty (`flag =`) entry,
/// which a client cannot parse, and warns about it instead.
fn bundle_uri_command(
    repo: &gix::Repository,
    reader: &mut PktReader<std::io::Stdin>,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<(), Die> {
    loop {
        match reader.read()? {
            Pkt::Line(line) => {
                die!(
                    "bundle-uri: unexpected argument: '{}'",
                    String::from_utf8_lossy(&line)
                )
            }
            Pkt::Flush => break,
            _ => die!("bundle-uri: expected flush after arguments"),
        }
    }
    let config = repo.config_snapshot();
    for section in config.sections_by_name("bundle").into_iter().flatten() {
        let prefix = match section.header().subsection_name() {
            Some(sub) => format!("bundle.{sub}."),
            None => "bundle.".to_owned(),
        };
        // `value_names()` yields every occurrence in order; the n-th occurrence
        // of a name pairs with the n-th of its `values_implicit()`.
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for name in section.value_names() {
            let nth = seen.entry(name.to_ascii_lowercase()).or_default();
            let value = section.values_implicit(&name).into_iter().nth(*nth).flatten();
            *nth += 1;
            let key = format!("{prefix}{}", name.to_ascii_lowercase());
            match value {
                Some(value) if !value.is_empty() => writer.write(&format!("{key}={value}"))?,
                _ => crate::fatal::write_report("warning: ", &format!("config '{key}' has no value")),
            }
        }
    }
    writer.flush_pkt()?;
    Ok(())
}

/// `cap_object_info()` (protocol-caps.c:121-155, git 2.56): answer `size` and/or
/// `type` for each `oid` the client listed. An oid this repository does not have
/// is answered with the oid and a single space, whatever was asked for
/// (`send_info()`, :64-118).
fn object_info_command(
    repo: &gix::Repository,
    reader: &mut PktReader<std::io::Stdin>,
    writer: &mut PktWriter<std::io::Stdout>,
) -> Result<(), Die> {
    let mut want_size = false;
    let mut want_type = false;
    let mut oids: Vec<String> = Vec::new();
    loop {
        match reader.read()? {
            Pkt::Line(line) => {
                let arg = String::from_utf8_lossy(&line).into_owned();
                if arg == "size" {
                    want_size = true;
                } else if arg == "type" {
                    want_type = true;
                } else if let Some(oid) = arg.strip_prefix("oid ") {
                    oids.push(oid.to_owned());
                } else {
                    writer.error(&format!("object-info: unexpected line: '{arg}'"))?;
                }
            }
            Pkt::Flush => break,
            _ => {
                writer.error("object-info: expected flush after arguments")?;
                die!("object-info: expected flush after arguments");
            }
        }
    }

    if !oids.is_empty() {
        if want_size {
            writer.write("size")?;
        }
        if want_type {
            writer.write("type")?;
        }
        for text in &oids {
            let Ok(id) = ObjectId::from_hex(text.as_bytes()) else {
                writer.error(&format!(
                    "object-info: protocol error, expected to get oid, not '{text}'"
                ))?;
                continue;
            };
            let mut line = text.clone();
            // `get_object_info()`: the header alone, no fetch, replacements applied.
            match repo.find_header(id) {
                Ok(header) => {
                    if want_size {
                        line.push_str(&format!(" {}", header.size()));
                    }
                    if want_type {
                        line.push_str(&format!(" {}", header.kind()));
                    }
                }
                Err(_) => line.push(' '),
            }
            writer.write(&line)?;
        }
    }
    writer.flush_pkt()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(config: &[(&str, Option<&str>)], spec: &str) -> Option<String> {
        let filter = gently_parse_list_objects_filter(spec.as_bytes(), false).unwrap();
        FilterPolicy::from_config(config.iter().copied()).refusal(&filter)
    }

    /// Without `uploadpackfilter.*` every spec that parses is served (upload-pack.c:150-152).
    #[test]
    fn every_filter_spec_is_accepted_by_default() {
        for spec in [
            "blob:none",
            "blob:limit=1k",
            "tree:0",
            "tree:1",
            "tree:18446744073709551615",
            "object:type=blob",
            "sparse:oid=main:paths",
            "combine:blob:none+tree:3",
        ] {
            assert_eq!(refusal(&[], spec), None, "{spec}");
        }
        for spec in ["nonsense", "tree:notanumber", "blob:limit=nonsense", "object:type=nonsense", "combine:", "auto"] {
            assert!(gently_parse_list_objects_filter(spec.as_bytes(), false).is_err(), "{spec}");
        }
    }

    /// `check_filter_recurse()` asks about the `combine` first and then about each part.
    #[test]
    fn a_combined_filter_needs_every_part_allowed() {
        let none = ("uploadpackfilter.allow", Some("false"));
        let combine = ("uploadpackfilter.combine.allow", Some("true"));
        let blobs = ("uploadpackfilter.blob:none.allow", None);
        let spec = "combine:blob:none+tree:1";
        let refused = |key: &str| Some(format!("filter '{key}' not supported"));
        assert_eq!(refusal(&[none], spec), refused("combine"));
        assert_eq!(refusal(&[none, combine], spec), refused("blob:none"));
        assert_eq!(refusal(&[none, combine, blobs], spec), refused("tree"));
        let depth = ("uploadpackfilter.tree.maxdepth", Some("0"));
        assert_eq!(
            refusal(&[none, combine, blobs, depth], spec).as_deref(),
            Some("tree filter allows max depth 0, but got 1")
        );
    }

    /// `uploadpackfilter.tree.maxDepth` inserts `tree` as allowed, so the later of it and
    /// `tree.allow` decides (upload-pack.c:1281-1292).
    #[test]
    fn a_tree_depth_limit_also_allows_trees() {
        let off = ("uploadpackfilter.tree.allow", Some("false"));
        let depth = ("uploadpackfilter.tree.maxdepth", Some("1k"));
        assert_eq!(refusal(&[off, depth], "tree:1024"), None);
        assert!(refusal(&[off, depth], "tree:1025").is_some());
        assert_eq!(refusal(&[depth, off], "tree:0").as_deref(), Some("filter 'tree' not supported"));
    }

    /// The ban key drops the parameter, as `list_object_filter_config_name()`
    /// does, so `uploadpackfilter.blob:limit.allow` covers every limit.
    #[test]
    fn filter_ban_key_drops_the_parameter() {
        for (spec, key) in [
            ("blob:limit=1k", "blob:limit"),
            ("object:type=blob", "object:type"),
            ("tree:0", "tree"),
            ("blob:none", "blob:none"),
            ("sparse:oid=main:paths", "sparse:oid"),
            ("combine:blob:none", "combine"),
        ] {
            assert_eq!(gently_parse_list_objects_filter(spec.as_bytes(), false).unwrap().config_name(), key);
        }
    }

    /// `filter` is advertised exactly when `uploadpack.allowFilter` is on, and
    /// `write_v0_ref()` puts it after the symref info and before
    /// `object-format=` (upload-pack.c:1249-1261).
    #[test]
    fn filter_capability_is_gated_and_positioned() {
        let sha1 = gix::hash::Kind::Sha1;
        let off = capabilities(Some("refs/heads/main"), WantPolicy::default(), false, sha1);
        assert!(!off.contains(" filter"), "{off}");

        let policy = WantPolicy { filter: true, ..WantPolicy::default() };
        let on = capabilities(Some("refs/heads/main"), policy, false, sha1);
        assert!(on.contains(" symref=HEAD:refs/heads/main filter object-format=sha1 "), "{on}");
    }

    /// `no-done` is `data->no_done`, which `cmd_main` sets only on the
    /// `--advertise-refs` path, and `write_v0_ref()` emits it after the
    /// `allow-*-sha1-in-want` pair and before the symref info
    /// (upload-pack.c:1252-1257). Advertising it on the bidirectional path would
    /// promise a shortcut in an exchange stock git never offers it in.
    #[test]
    fn no_done_is_advertised_only_for_advertise_refs() {
        let policy = WantPolicy::default();
        let sha1 = gix::hash::Kind::Sha1;
        assert!(!capabilities(Some("refs/heads/main"), policy, false, sha1).contains(" no-done"));
        let adv = capabilities(Some("refs/heads/main"), policy, true, sha1);
        assert!(adv.contains(" no-done symref=HEAD:refs/heads/main "), "{adv}");
    }

    /// Every token of the fixed capability string is one this server acts on.
    /// The four shallow/deepen tokens are advertised because the boundary is
    /// computed: a client that sees `shallow` sends `deepen` lines and must get
    /// `shallow`/`unshallow` back plus a pack cut at the boundary, which is what
    /// [`crate::shallow_serve`] produces.
    #[test]
    fn advertised_capabilities_are_the_honoured_ones() {
        let caps = capabilities(None, WantPolicy::default(), true, gix::hash::Kind::Sha1);
        for present in [
            "multi_ack",
            "multi_ack_detailed",
            "side-band",
            "side-band-64k",
            "thin-pack",
            "ofs-delta",
            "no-progress",
            "include-tag",
            "shallow",
            "deepen-since",
            "deepen-not",
            "deepen-relative",
        ] {
            assert!(caps.split(' ').any(|tok| tok == present), "{present} missing: {caps}");
        }
    }

    /// `object-format=%s` takes `the_hash_algo->name` (upload-pack.c:1249-1261),
    /// so the token names the repository being served rather than a compiled-in
    /// default. Measured against stock 2.55.0 serving an
    /// `init --object-format=sha256` repository, whose v0 advertisement ends
    /// `… symref=HEAD:refs/heads/main object-format=sha256 agent=…`.
    #[test]
    fn object_format_names_the_served_repository() {
        let sha1 = capabilities(None, WantPolicy::default(), false, gix::hash::Kind::Sha1);
        assert!(sha1.contains(" object-format=sha1 agent="), "{sha1}");
        let sha256 = capabilities(None, WantPolicy::default(), false, gix::hash::Kind::Sha256);
        assert!(sha256.contains(" object-format=sha256 agent="), "{sha256}");
    }

    /// The dialect is picked off the client's first `want` line, and
    /// `multi_ack_detailed` wins over `multi_ack` when a client offers both —
    /// git tests the detailed spelling first (upload-pack.c:1125-1128). A
    /// substring match here would read `multi_ack` out of `multi_ack_detailed`
    /// and answer `continue` where the client expects `common`.
    #[test]
    fn multi_ack_dialect_is_selected_by_exact_token() {
        assert!(MultiAck::from_caps(b"multi_ack_detailed side-band-64k") == MultiAck::Detailed);
        assert!(MultiAck::from_caps(b"multi_ack side-band-64k") == MultiAck::Plain);
        assert!(MultiAck::from_caps(b"multi_ack multi_ack_detailed") == MultiAck::Detailed);
        assert!(MultiAck::from_caps(b"side-band-64k ofs-delta") == MultiAck::None);
        // A capability that merely starts with the token is not the token.
        assert!(MultiAck::from_caps(b"multi_ack_detailedx") == MultiAck::None);
    }

    /// `determine_protocol_version_server()` takes the *greatest* version the
    /// client listed, across a `:`-separated key list that may also carry keys
    /// that are not versions at all. Getting this wrong either strands every
    /// client on v0 or answers v2 to a client that only offered v0.
    #[test]
    fn git_protocol_env_selects_the_greatest_version_offered() {
        assert_eq!(protocol_version_of("version=2"), 2);
        assert_eq!(protocol_version_of("version=0"), 0);
        assert_eq!(protocol_version_of("version=1"), 1);
        // Multiple offers: the greatest wins regardless of the order they came in.
        assert_eq!(protocol_version_of("version=0:version=2:version=1"), 2);
        assert_eq!(protocol_version_of("version=2:version=1"), 2);
        // Non-version keys are skipped, not treated as a version.
        assert_eq!(protocol_version_of("key=value:version=2"), 2);
        assert_eq!(protocol_version_of("key=value"), 0);
        // Anything unparseable is v0, never a higher guess.
        assert_eq!(protocol_version_of(""), 0);
        assert_eq!(protocol_version_of("version=3"), 0);
        assert_eq!(protocol_version_of("version=two"), 0);
        assert_eq!(protocol_version_of("2"), 0);
    }

    /// The values of the v2 `fetch=` capability are the contract for what the
    /// client may then send. Every token here has honouring code in
    /// [`process_fetch_args`]; `packfile-uris` is absent because its is not
    /// written, and a regression that added it back would make clients send
    /// `packfile-uris` lines this server can only reject.
    #[test]
    fn v2_fetch_capability_lists_only_honoured_tokens() {
        let base = V2Config {
            unborn: Unborn::Advertise,
            policy: WantPolicy::default(),
            ref_in_want: false,
            sideband_all: false,
            session_id: None,
            object_info: false,
            promisor_info: None,
            bundle_uri: false,
            object_format: "sha1".into(),
        };
        assert_eq!(base.fetch_values(), "shallow wait-for-done");

        let all = V2Config {
            policy: WantPolicy { filter: true, ..WantPolicy::default() },
            ref_in_want: true,
            sideband_all: true,
            ..base
        };
        // git's own order: filter, then ref-in-want, then sideband-all
        // (`upload_pack_advertise()`, upload-pack.c:1843-1857).
        assert_eq!(all.fetch_values(), "shallow wait-for-done filter ref-in-want sideband-all");
        assert!(!all.fetch_values().contains("packfile-uris"), "{}", all.fetch_values());
    }
}

/// `expand_ref()` (refs.c): how many `ref_rev_parse_rules` spellings of `name`
/// resolve for reading.
///
/// ```c
/// for (p = ref_rev_parse_rules; *p; p++) {
///         strbuf_addf(&fullref, *p, len, str);
///         r = refs_resolve_ref_unsafe(refs, fullref.buf, RESOLVE_REF_READING, …);
///         if (r) {
///                 if (!refs_found++)
///                         *ref = xstrdup(r);
///                 if (!warn_ambiguous_refs)
///                         break;
///         }
/// }
/// ```
///
/// The early `break` is why the count can never exceed one with
/// `core.warnAmbiguousRefs` off, and therefore why the ambiguity `die()` below is
/// unreachable in that configuration.
fn expand_ref_count(repo: &gix::Repository, name: &str) -> usize {
    let mut found = 0usize;
    for rule in [
        "",
        "refs/",
        "refs/tags/",
        "refs/heads/",
        "refs/remotes/",
        "refs/remotes/\u{0}/HEAD",
    ] {
        let candidate = match rule.split_once('\u{0}') {
            Some((head, tail)) => format!("{head}{name}{tail}"),
            None => format!("{rule}{name}"),
        };
        if crate::refname::resolve_ref_reading(repo, &candidate).is_some() {
            found += 1;
            if !crate::refname::warn_ambiguous_refs(repo) {
                break;
            }
        }
    }
    found
}

/// `process_deepen_not()` (upload-pack.c:1028-1046): the half of a `deepen-not`
/// line that needs the repository, which the transport-agnostic
/// [`crate::shallow_serve::Request::absorb`] cannot do.
///
/// ```c
/// cnt = expand_ref(the_repository, arg, strlen(arg), &oid, &ref);
/// if (cnt > 1)
///         die("git upload-pack: ambiguous deepen-not: %s", line);
/// if (cnt < 1)
///         die("git upload-pack: deepen-not is not a ref: %s", line);
/// ```
///
/// Both are bare `die()`s: unlike the `filter` refusals nearby, no `ERR` pkt-line
/// precedes them, so the client sees this process's stderr and then end-of-file.
/// Returns the message to die with, or `None` when the line is not a `deepen-not`
/// or names exactly one ref.
fn deepen_not_refused(repo: &gix::Repository, line: &str) -> Option<String> {
    let arg = line.strip_prefix("deepen-not ")?.trim_end();
    match expand_ref_count(repo, arg) {
        1 => None,
        0 => Some(format!("git upload-pack: deepen-not is not a ref: {line}")),
        _ => Some(format!("git upload-pack: ambiguous deepen-not: {line}")),
    }
}

/// `deepen_by_rev_list()`'s refusal (shallow.c:241-242):
///
/// ```c
/// traverse_commit_list(&revs, show_commit, NULL, &not_shallow_list);
/// if (!not_shallow_list)
///         die("no commits selected for shallow requests");
/// ```
///
/// It guards the `deepen-since`/`deepen-not` arm alone — the `--depth` arm goes
/// through `deepen()`, which has no such check — so a `deepen-since` in the future
/// or a `deepen-not` that excludes everything ends the request rather than
/// producing an empty window.
fn empty_shallow_window(
    request: &crate::shallow_serve::Request,
    boundary: Option<&crate::shallow_serve::Boundary>,
) -> Option<String> {
    let deepen_rev_list = request.deepen.since.is_some() || !request.deepen.not.is_empty();
    let boundary = boundary?;
    (deepen_rev_list && boundary.commits.is_empty())
        .then(|| "no commits selected for shallow requests".to_owned())
}

/// `send_shallow_list()` (upload-pack.c:889-890): a `deepen <n>` window is
/// counted in hops and a `deepen-since`/`deepen-not` window is cut by a
/// predicate, so git refuses to be told both at once and dies before either is
/// computed:
///
/// ```text
/// if (data->depth > 0 && data->deepen_rev_list)
///         die("git upload-pack: deepen and deepen-since (or deepen-not) cannot be used together");
/// ```
///
/// `deepen_rev_list` is what `process_deepen_since()` (upload-pack.c:976) and
/// `process_deepen_not()` (upload-pack.c:992) set, which is exactly "a since or
/// a not was named". Both protocol paths funnel through `send_shallow_list()`
/// — v0's `receive_needs()` (upload-pack.c:1159) and v2's `send_shallow_info()`
/// (upload-pack.c:1688) — so both ask this first.
fn deepen_conflict(request: &crate::shallow_serve::Request) -> Option<&'static str> {
    let deepen_rev_list = request.deepen.since.is_some() || !request.deepen.not.is_empty();
    (request.deepen.depth.is_some() && deepen_rev_list).then_some(
        "git upload-pack: deepen and deepen-since (or deepen-not) cannot be used together",
    )
}
