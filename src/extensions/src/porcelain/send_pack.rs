//! `git send-pack` — push objects over the git protocol.
//!
//! Port of `cmd_send_pack` (`builtin/send-pack.c`): parse the arguments, resolve
//! the destination, match the `<ref>` arguments against the local refs, hand the
//! result to the receive-pack client in [`super::push_proto`], and print the
//! status block `transport_print_push_status()` prints.
//!
//! The wire half is shared with `git push` rather than reimplemented:
//! [`push_proto::send_pack`] is the port of `send_pack()` itself — capability
//! negotiation, the `<old> <new> <ref>` command list, the push certificate, the
//! pack, and the `report-status` / `report-status-v2` parser. This module is the
//! `builtin/` layer on top of it, which is the same split git has.
//!
//! The argument surface is covered in full:
//! ```text
//!   * `-h` → git's 1472-byte usage block on stdout, exit 0
//!   * git's parse-options behaviour for every option in the table, including
//!     unambiguous long-option abbreviation (`--sign` → `--signed`), `--no-`
//!     negations, `=value` vs. separate-argv values, and the `-v`/`-q`/`-n`/`-f`
//!     short switches (clustered as well as separate)
//!   * the parse-options diagnostics, each byte-for-byte: `unknown option`,
//!     `unknown switch`, `ambiguous option`, `takes no value`, and `requires a
//!     value`
//!   * the value callbacks git runs *during* parsing, in argv order:
//!     `--signed=<value>` (git's `git_parse_maybe_bool` grammar plus the
//!     `if-asked` special case, `die`ing with `bad signed argument: <value>`),
//!     and `--force-with-lease=<ref>:<expect>` (whose `<expect>` is resolved as
//!     a revision, reporting `cannot parse expected object name '<expect>'`)
//!   * the two post-parse usage checks: a missing `<directory>`, and git's
//!     rule that `--all` and `--mirror` are mutually exclusive and that neither
//!     may be combined with explicit `<ref>` arguments
//! ```
//! (all checked against git 2.55.0.)
//!
//! Not covered:
//!
//!   * **`--stateless-rpc` past the ref advertisement.** The flag itself is
//!     honoured: `cmd_send_pack` skips `git_connect()` for it and reads the
//!     advertisement off descriptor 0 (send-pack.c:273-276), which is what this
//!     does, including the `--stdin` pkt-line spelling of the refspec list. A
//!     hang-up there is git's `die_initial_contact(0)`. What is missing is the
//!     rest of the conversation over descriptors 0 and 1: the wire layer opens
//!     its own connection from the remote's URL and cannot be handed a pair of
//!     streams, so an advertisement that really arrives is refused rather than
//!     silently redirected to `<directory>`.
//!   * **`--force-with-lease=<ref>:<expect>`** resolves `<expect>` through
//!     gitoxide's `rev_parse_single` rather than git's `repo_get_oid`; the two
//!     accept the same everyday spellings but are not proven byte-identical on
//!     exotic ones.

use anyhow::{bail, Context, Result};
use gix::remote::Direction;
use gix::ObjectId;
use std::io::BufRead;
use std::process::ExitCode;

use super::push_proto::{self, Request};

/// Stock git's `send-pack` usage block, byte-for-byte (1472 bytes, git 2.55.0),
/// including the trailing blank line. Printed on `-h` (stdout), after the
/// `unknown option` / `unknown switch` diagnostics (stderr), on stdout after the
/// `ambiguous option` diagnostic, and on stderr on its own for the two
/// post-parse usage checks.
const USAGE: &str = r#"usage: git send-pack [--mirror] [--dry-run] [--force]
                     [--receive-pack=<git-receive-pack>]
                     [--verbose] [--thin] [--atomic]
                     [--[no-]signed | --signed=(true|false|if-asked)]
                     [<host>:]<directory> (--all | <ref>...)

    -v, --[no-]verbose    be more verbose
    -q, --[no-]quiet      be more quiet
    --[no-]receive-pack <receive-pack>
                          receive pack program
    --[no-]exec <receive-pack>
                          receive pack program
    --[no-]remote <remote>
                          remote name
    --[no-]all            push all refs
    -n, --[no-]dry-run    dry run
    --[no-]mirror         mirror all refs
    -f, --[no-]force      force updates
    --[no-]signed[=(yes|no|if-asked)]
                          GPG sign the push
    --[no-]push-option <server-specific>
                          option to transmit
    --[no-]progress       force progress reporting
    --[no-]thin           use thin pack
    --[no-]atomic         request atomic transaction on remote side
    --[no-]stateless-rpc  use stateless RPC protocol
    --[no-]stdin          read refs from stdin
    --[no-]helper-status  print status from remote helper
    --[no-]force-with-lease[=<refname>:<expect>]
                          require old value of ref to be at this value
    --[no-]force-if-includes
                          require remote updates to be integrated locally

"#;

/// How an option consumes (and validates) its value.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// `OPT_BOOL`/`OPT_SET_INT`: no value; `--opt=x` is an error.
    Bool,
    /// `OPT_STRING`/`OPT_CALLBACK`: any value, from `=` or the next argv entry.
    Str,
    /// `PARSE_OPT_OPTARG`: value only ever comes from `=`, and may be absent.
    OptStr,
}

/// One entry of git's `send-pack` option table. Every option in this table is
/// negatable — the usage block spells all nineteen with `--[no-]`.
struct OptDef {
    long: &'static str,
    kind: Kind,
}

/// The long-option table **in git's declaration order**, which is the order the
/// usage block lists them in. The order is load-bearing: parse-options resolves
/// an ambiguous abbreviation by reporting the last two matches it walked past,
/// so reordering this array changes the text of `ambiguous option` diagnostics
/// (`--s` names `--stateless-rpc` and `--stdin`, not `--signed`).
const OPTS: &[OptDef] = &[
    OptDef { long: "verbose", kind: Kind::Bool },
    OptDef { long: "quiet", kind: Kind::Bool },
    OptDef { long: "receive-pack", kind: Kind::Str },
    OptDef { long: "exec", kind: Kind::Str },
    OptDef { long: "remote", kind: Kind::Str },
    OptDef { long: "all", kind: Kind::Bool },
    OptDef { long: "dry-run", kind: Kind::Bool },
    OptDef { long: "mirror", kind: Kind::Bool },
    OptDef { long: "force", kind: Kind::Bool },
    OptDef { long: "signed", kind: Kind::OptStr },
    OptDef { long: "push-option", kind: Kind::Str },
    OptDef { long: "progress", kind: Kind::Bool },
    OptDef { long: "thin", kind: Kind::Bool },
    OptDef { long: "atomic", kind: Kind::Bool },
    OptDef { long: "stateless-rpc", kind: Kind::Bool },
    OptDef { long: "stdin", kind: Kind::Bool },
    OptDef { long: "helper-status", kind: Kind::Bool },
    OptDef { long: "force-with-lease", kind: Kind::OptStr },
    OptDef { long: "force-if-includes", kind: Kind::Bool },
];

/// Everything `cmd_send_pack` carries out of `parse_options` into the push
/// itself, plus the two counters its post-parse usage checks consult.
#[derive(Default)]
struct State {
    send_all: bool,
    send_mirror: bool,
    force: bool,
    dry_run: bool,
    verbose: bool,
    atomic: bool,
    /// `--progress`: forced on, `--no-progress` off, unset follows `isatty(2)`
    /// on stderr — `send_pack()`'s `args.progress`, which reaches `pack-objects`
    /// and is what makes it print its `Total …` summary.
    progress: Option<bool>,
    /// `--thin`: `args.use_thin_pack` (builtin/send-pack.c:176, :202, :235), off
    /// unless given.
    thin: bool,
    /// `--stdin`: read the refspec list from stdin instead of argv.
    from_stdin: bool,
    /// `--stateless-rpc`: the smart-HTTP framing. `cmd_send_pack` skips
    /// `git_connect()` entirely for it and drives the conversation over the
    /// process's own descriptors — `fd[0] = 0; fd[1] = 1` (send-pack.c:273-276).
    stateless_rpc: bool,
    /// `--helper-status`: the `remote-helper` status block on **stdout** in
    /// place of the human-readable one on stderr.
    helper_status: bool,
    /// `--signed` / `push.gpgsign`.
    signed: push_proto::Signed,
    /// `-o`/`--push-option` values, in argv order.
    push_options: Vec<String>,
    /// `--receive-pack` / `--exec`, git's `receivepack` (default
    /// `git-receive-pack`, which is what leaving it unset means here).
    receive_pack: Option<String>,
    /// `--remote <name>`: the configured remote whose tracking refs the push
    /// updates, checked to actually carry `<directory>` as one of its URLs.
    remote_name: Option<String>,
    /// `--force-with-lease[=<ref>:<expect>]`, kept as written so the wire layer
    /// can resolve the expected value.
    lease: Option<Option<String>>,
    force_if_includes: bool,
    /// `<directory>`, the first non-option argument.
    dest: Option<String>,
    /// The `<ref>` arguments after `<directory>`.
    refspecs: Vec<String>,
    /// Non-option arguments: the first is `<directory>`, the rest are `<ref>`s.
    positionals: usize,
}

/// The outcome of parsing: either a fully-formed request, or a diagnostic that
/// has already decided the exit code.
enum Parsed {
    Ok(State),
    Exit(ExitCode),
}

/// `git send-pack` — port of `cmd_send_pack` (`builtin/send-pack.c`).
///
/// Returns 0 with git's own output for `-h`; 129 for every malformed invocation,
/// for a missing `<directory>`, and for the `--all`/`--mirror`/`<ref>` conflict;
/// 128 for the `--signed` value git rejects during parsing. Otherwise it runs
/// the push and returns `send_pack()`'s status: 0 when every ref ended `OK`,
/// `UPTODATE` or `NONE`, and `ERROR_SEND_PACK_BAD_REF_STATUS` (1) when any did
/// not (send-pack.c:795-805).
pub fn send_pack(args: &[String]) -> Result<ExitCode> {
    // Dispatch includes the verb at index 0. `send-pack` does take positionals
    // (the destination and the refs), so the leading verb must be dropped rather
    // than counted as one.
    let args = match args.first().map(String::as_str) {
        Some("send-pack") => &args[1..],
        _ => args,
    };

    let mut state = match parse(args) {
        Parsed::Exit(code) => return Ok(code),
        Parsed::Ok(state) => state,
    };

    // `if (from_stdin)`: the refspec list continues on stdin, one per line
    // (send-pack.c:238-249):
    //
    // ```c
    // if (from_stdin) {
    //         if (args.stateless_rpc) {
    //                 const char *buf;
    //                 while ((buf = packet_read_line(0, NULL)))
    //                         refspec_append(&rs, buf);
    //         } else {
    //                 struct strbuf line = STRBUF_INIT;
    //                 while (strbuf_getline(&line, stdin) != EOF)
    //                         refspec_append(&rs, line.buf);
    //         }
    // }
    // ```
    //
    // Under `--stateless-rpc` the same list arrives as pkt-lines, and the loop
    // ends at the first flush packet rather than at end of file — the rest of
    // stdin is the ref advertisement the transport still has to read.
    if state.from_stdin {
        if state.stateless_rpc {
            let mut stdin = std::io::stdin().lock();
            while let Pkt::Line(line) = read_pkt_line(&mut stdin)? {
                state.refspecs.push(String::from_utf8_lossy(&line).into_owned());
                state.positionals += 1;
            }
        } else {
            for line in std::io::stdin().lock().lines() {
                let line = line?;
                if !line.is_empty() {
                    state.refspecs.push(line);
                    state.positionals += 1;
                }
            }
        }
    }

    if let Some(code) = preflight(&state) {
        return Ok(code);
    }

    push(&state)
}

/// Everything `cmd_send_pack` does once the arguments are accepted: open the
/// repository, resolve the destination, match the refspecs against the local
/// refs, run the push, and print the status block.
fn push(st: &State) -> Result<ExitCode> {
    let dest = st.dest.as_deref().unwrap_or_default();
    let repo = crate::setup::discover()?;

    // `refspec_appendn(&rs, argv + 1, argc - 1)` and the `--stdin` `refspec_append()`s
    // (builtin/send-pack.c:222, :245, :249) parse every refspec before the remote is
    // looked up or connected to, and `refspec_item_init_or_die()` dies on the first
    // one `parse_refspec()` refuses (refspec.c:205-209).
    let hex_len = repo.object_hash().len_in_hex();
    if let Some(bad) = st.refspecs.iter().find(|s| !super::push::push_refspec_is_valid(s, hex_len)) {
        crate::git_fatal!("invalid refspec '{bad}'");
    }

    // `if (remote_name) { remote = remote_get(...); if (!remote_has_url(...)) die(...) }`
    // (send-pack.c:259-265). Only a named remote gets its tracking refs updated
    // afterwards, which is why the destination has to be one of its URLs.
    let remote = match &st.remote_name {
        Some(name) => {
            let configured = repo.find_remote(name.as_str())?;
            let has_url = [Direction::Push, Direction::Fetch]
                .iter()
                .filter_map(|d| configured.url(*d))
                .any(|u| u.to_bstring() == dest);
            if !has_url {
                crate::git_fatal!("Destination {dest} is not a uri for {name}");
            }
            configured
        }
        None => repo.remote_at(dest)?,
    };

    // `if (args.stateless_rpc) { conn = NULL; fd[0] = 0; fd[1] = 1; }`
    // (send-pack.c:273-276), then:
    //
    // ```c
    // packet_reader_init(&reader, fd[0], NULL, 0, ...);
    // switch (discover_version(&reader)) { ... }
    // ```
    //
    // There is nothing to connect to: the smart-HTTP caller has already put the
    // `git-receive-pack` advertisement on this process's stdin and expects the
    // request body back on its stdout, so the destination is only ever a label.
    // `discover_version()` therefore reads the very first packet off descriptor
    // 0, and a hang-up before any response at all is `die_initial_contact(0)`
    // (connect.c:130-142), which is what an unconnected `--stateless-rpc`
    // invocation always ends in.
    if st.stateless_rpc {
        let mut stdin = std::io::stdin().lock();
        return match read_pkt_line(&mut stdin)? {
            Pkt::Eof => Ok(crate::transport_err::initial_contact_fatal()),
            // An advertisement really is on stdin. Driving the rest of the
            // conversation over descriptors 0 and 1 needs the wire layer to
            // accept a caller-supplied pair of streams, which it does not: it
            // opens its own connection from the remote's URL. Say so rather than
            // pushing to `<directory>` behind the caller's back, which is what
            // ignoring the flag amounted to.
            _ => bail!(
                "--stateless-rpc is not ported past the ref advertisement: the vendored \
                 transport connects by URL and cannot be handed this process's stdin and stdout"
            ),
        };
    }

    // `if (match_push_refs(...)) { ret = -1; goto cleanup; }` (builtin/send-pack.c:309-312):
    // every refspec whose source names nothing is an `error()` of its own and the
    // whole push is abandoned, even when other refspecs were fine. The match runs
    // after `git_connect()` and the advertisement, so the wire layer connects first
    // and fails the match there ([`push_proto::SendOptions::send_pack_match`]).
    let mut matching = None;
    let (mut requests, missing) = build_requests(&repo, st, &mut matching)?;

    // ```c
    // if (!is_empty_cas(&cas))
    //         apply_push_cas(&cas, remote, remote_refs);
    // if (!is_empty_cas(&cas) && force_if_includes)
    //         cas.use_force_if_includes = 1;
    // ```
    //
    // (send-pack.c:313-317.) The lease turns into each ref's expected old value
    // before `send_pack()` sees the list; the wire layer then compares it against
    // the advertisement and reports `(stale info)` without sending anything.
    // `remote` is only ever non-NULL for `--remote=<name>` (send-pack.c:158-265),
    // and it is the only source of the tracking refs the valueless forms lease
    // against.
    //
    // `State::lease` is `Option<Option<String>>` because the option and its value
    // are separately optional: the outer `None` is "never given" (`is_empty_cas()`
    // — nothing to apply), the inner `None` is a bare `--force-with-lease`.
    if let Some(arg) = &st.lease {
        let cas = push_proto::parse_cas(&repo, arg.as_deref())?;
        let named = st.remote_name.is_some().then_some(&remote);
        for req in &mut requests {
            let (expected, check_reachable) =
                push_proto::apply_cas(&repo, named, &cas, &req.name, st.force_if_includes);
            req.expected = expected;
            req.check_reachable = check_reachable;
        }
    }

    let opts = push_proto::SendOptions {
        recurse_only: false,
        atomic: st.atomic,
        push_options: st.push_options.clone(),
        // `--mirror` is `MATCH_REFS_MIRROR`, whose other half is deleting every
        // advertised ref this repository no longer has. Only the wire layer has
        // the advertisement, so the decision is handed down with it.
        delete_scope: st.send_mirror.then_some(push_proto::DeleteScope::All),
        local_refs: requests.iter().map(|r| r.name.clone()).collect(),
        signed: st.signed,
        receive_pack: st.receive_pack.clone(),
        // A `:` among the refspecs; `--all`/`--mirror` are wholesale modes of
        // their own and never reach it.
        matching,
        progress: st.progress.unwrap_or_else(|| {
            use std::io::IsTerminal;
            std::io::stderr().is_terminal()
        }),
        thin: st.thin,
        // `git send-pack` talks to `git_connect()` itself, so no transport helper is handed a verbosity.
        verbosity: 0,
        // `cmd_send_pack()` never sets `args.negotiation_include` or `args.negotiation_restrict`
        // (builtin/send-pack.c:27), so `push.negotiate` restricts to the pushed tips alone.
        negotiation_include: Vec::new(),
        negotiation_restrict: Vec::new(),
        send_pack_match: Some(missing),
    };

    // `git_connect()` for a local destination runs `git-receive-pack '<dest>'`,
    // which dies with git's `enter_repo` message when the path is not a
    // repository; the parent then cannot read the advertisement and dies through
    // `die_initial_contact()` (connect.c). Both lines, and the 128, are
    // reproduced here because the vendored transport reports a single Rust-level
    // metadata error instead.
    if let Some(bad) = local_dest_that_is_not_a_repository(dest, crate::setup::setup_cwd(&repo).as_deref()) {
        return Ok(crate::transport_err::enter_repo_fatal(&bad));
    }

    // Everything `send_pack()` can fail on is a `die()` in git — a refused
    // capability, a broken connection, an unreadable advertisement — so the
    // status is 128 rather than the dispatcher's 1.
    let outcome = match push_proto::send_pack(&repo, &remote, &requests, st.dry_run, &opts, None) {
        Ok(outcome) => outcome,
        // A `die()` whose only line is already out.
        Err(err) if err.downcast_ref::<crate::fatal::Silent>().is_some() => return Err(err),
        Err(err) => {
            eprintln!("fatal: {err}");
            return Ok(ExitCode::from(128));
        }
    };
    // `ret |= finish_connect(conn)` (builtin/send-pack.c:330): the receive-pack that read EOF
    // where its command list belonged exited 128, and with no refs there is no status to print.
    if outcome.no_refs {
        return Ok(ExitCode::from(128));
    }
    // `if (match_push_refs(...)) { ret = -1; goto cleanup; }` (send-pack.c:309-312),
    // after the `error()`s the match raised; `run_builtin()` masks the -1 to 255.
    if outcome.match_failed {
        for s in &outcome.statuses {
            if let Err(reason) = &s.result {
                eprintln!("error: {reason}");
            }
        }
        return Ok(ExitCode::from(255));
    }

    // `receive_unpack_status()`'s `error(_("remote unpack failed: %s"), ...)` comes out of
    // `receive_status()` inside `send_pack()`, ahead of any status block (send-pack.c:744-746).
    if let Err(reason) = &outcome.unpack {
        eprintln!("error: remote unpack failed: {reason}");
    }
    if st.helper_status {
        print_helper_status(&outcome);
    } else {
        print_push_status(&repo, &outcome, st.verbose);
    }

    // `if (!ret && !transport_refs_pushed(remote_refs))` (send-pack.c:341-343):
    // a ref that ended `NONE` or `UPTODATE` did not move, and if none of them
    // did the run reports so. Stable plumbing output; not localized.
    let bad = outcome.unpack.is_err() || outcome.statuses.iter().any(|s| s.result.is_err());
    let pushed = outcome.statuses.iter().any(|s| !s.up_to_date && s.result.is_ok());
    if !bad && !pushed {
        eprintln!("Everything up-to-date");
    }

    // A failed unpack is `receive_status()`'s -1, which `send_pack()` returns as it is
    // (send-pack.c:744-760) and `run_builtin()` masks to 255; a rejected ref is
    // `ERROR_SEND_PACK_BAD_REF_STATUS`, 1.
    Ok(match (outcome.unpack.is_err(), bad) {
        (true, _) => ExitCode::from(255),
        (false, true) => ExitCode::from(1),
        (false, false) => ExitCode::SUCCESS,
    })
}

/// One packet as `packet_read()` sees it under `PACKET_READ_GENTLE_ON_EOF`
/// (pkt-line.c): a normal line, one of the three control packets, or the end of
/// the stream. The control packets are not told apart here — no caller in this
/// module needs to — but end-of-stream is, because it is the one `discover_version()`
/// turns into `die_initial_contact(0)`.
enum Pkt {
    /// `PACKET_READ_EOF`: the peer hung up before writing a length header.
    Eof,
    /// `PACKET_READ_FLUSH`/`DELIM`/`RESPONSE_END`: a length of 0, 1 or 2.
    Control,
    /// `PACKET_READ_NORMAL`, with the 4-byte length header already stripped and
    /// the trailing newline chomped (`PACKET_READ_CHOMP_NEWLINE`).
    Line(Vec<u8>),
}

/// Read one pkt-line off `r`, git's `packet_read_line()` framing: four hex
/// digits of total length, then `length - 4` payload bytes.
///
/// A short or absent header is [`Pkt::Eof`] rather than an error, which is what
/// `PACKET_READ_GENTLE_ON_EOF` asks for; the caller decides what a hang-up means.
fn read_pkt_line(r: &mut impl std::io::Read) -> Result<Pkt> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        match r.read(&mut header[filled..])? {
            0 => return Ok(Pkt::Eof),
            n => filled += n,
        }
    }
    let len = std::str::from_utf8(&header)
        .ok()
        .and_then(|h| usize::from_str_radix(h, 16).ok())
        .with_context(|| {
            format!("protocol error: bad line length character: {}", String::from_utf8_lossy(&header))
        })?;
    if len < 4 {
        return Ok(Pkt::Control);
    }
    let mut payload = vec![0u8; len - 4];
    r.read_exact(&mut payload)?;
    // `PACKET_READ_CHOMP_NEWLINE`.
    if payload.last() == Some(&b'\n') {
        payload.pop();
    }
    Ok(Pkt::Line(payload))
}

/// The `die()` text of the `upload-pack`/`receive-pack` child `git_connect()`
/// starts for `dest`, when `dest` is a local path its `enter_repo()` refuses —
/// `'<path>' does not appear to be a git repository`, or the `read_gitfile()`
/// refusal of a plain file the suffix scan settled on. `None` for anything it
/// enters, and for any destination that is not a local path, whose failures
/// belong to the transport that owns them.
///
/// The child is started in git's current directory, `cwd` — the top of the work
/// tree once setup has moved there — so a relative `dest` is looked for from it.
/// `None` is this process's current directory. See
/// [`crate::transport_err::enter_repo_refusal`] and
/// [`crate::transport_err::connect_path`].
pub(crate) fn local_dest_that_is_not_a_repository(
    dest: &str,
    cwd: Option<&std::path::Path>,
) -> Option<String> {
    let url = gix::url::parse(dest.into()).ok()?;
    if url.scheme != gix::url::Scheme::File {
        return None;
    }
    let path = crate::transport_err::connect_path(&url);
    crate::transport_err::enter_repo_refusal(&path, cwd)
}

/// `match_push_refs()` reduced to what `send-pack` can ask of it: `--all` and
/// `--mirror` take local refs wholesale, and otherwise each `<ref>` argument is
/// one `[+]<src>[:<dst>]` refspec, a pattern refspec, or the matching refspec `:`
/// (handed back through `matching` for the wire layer to expand).
///
/// `get_local_heads()` (remote.c) is `for_each_ref`, so the candidate set is
/// every ref — but `get_ref_match()` narrows it back down for the *matching*
/// refspec that `--all` stands for:
///
/// ```c
/// if (pat->matching) {
///         if (!send_mirror && !starts_with(ref->name, "refs/heads/"))
///                 return NULL;
///         name = xstrdup(ref->name);
/// }
/// ```
///
/// So `--all` is `refs/heads/*` and only `--mirror` reaches tags and
/// remote-tracking refs. Neither implies force: `--mirror` is `MATCH_REFS_MIRROR`,
/// a *matching* flag, and the update's `force` still comes from the refspec's
/// own `+` or from `args.force_update` (`--force`).
fn build_requests(
    repo: &gix::Repository,
    st: &State,
    matching: &mut Option<push_proto::Matching>,
) -> Result<(Vec<Request>, Vec<(usize, String)>)> {
    let mut requests = Vec::new();
    // The `error()` of every source `match_explicit_lhs()` refused, in argv order,
    // each with the number of requests built before it: its place in the refspec walk.
    // `match_explicit_refs()` reports every one of them rather than stopping at the
    // first (remote.c:1351-1358).
    let mut missing = Vec::new();
    // `get_local_heads()` (remote.c), the candidates `count_refspec_match()` walks.
    let local_refs = super::push::local_head_names(repo);

    if st.send_all || st.send_mirror {
        for r in repo.references()?.all()? {
            let Ok(r) = r else { continue };
            let name = r.name().as_bstr().to_string();
            if !name.starts_with("refs/") {
                continue;
            }
            if !st.send_mirror && !name.starts_with("refs/heads/") {
                continue;
            }
            if let Some(id) = r.try_id() {
                requests.push(Request {
                    src: Some(name.clone()),
                    name,
                    new: id.detach(),
                    force: st.force,
                    expected: None,
                    only_if_absent: false,
                    check_reachable: None,
                explicit_delete: false,
                unqualified_dst: None,
                explicit: false,
                });
            }
        }
        return Ok((requests, missing));
    }

    let null = ObjectId::null(repo.object_hash());
    for spec in &st.refspecs {
        let (forced, body) = match spec.strip_prefix('+') {
            Some(rest) => (true, rest),
            None => (false, spec.as_str()),
        };
        // `:` is not an empty source and destination but the *matching* refspec
        // (refspec.c:73-76): every local branch the remote already carries,
        // expanded against the advertisement one layer down.
        if body == ":" {
            *matching = Some(push_proto::Matching {
                force: forced || st.force,
                branches: super::push::local_branch_tips(repo),
            });
            continue;
        }
        // A pattern refspec expands over the local refs as `match_push_refs()`'s
        // glob half does — the expansion `git push` uses.
        if body.contains('*') {
            requests.extend(super::push::expand_pattern_refspec(repo, spec, st.force)?);
            continue;
        }
        let (src, dst) = match body.split_once(':') {
            Some((s, d)) => (s, d),
            None => (body, body),
        };
        let force = forced || st.force;

        // An empty source is a deletion: `:refs/heads/gone`. `match_explicit()` makes
        // an unadvertised `refs/`-qualified destination a linked ref and refuses an
        // unqualified one with `unable to delete '<dst>': remote ref does not exist`
        // (remote.c:1302-1310).
        if src.is_empty() {
            requests.push(Request {
                name: full_ref_name(repo, dst),
                src: None,
                new: null,
                force,
                expected: None,
                only_if_absent: false,
                check_reachable: None,
                explicit_delete: !dst.starts_with("refs/"),
                unqualified_dst: None,
                explicit: true,
            });
            continue;
        }

        // `parse_refspec()` reads a lone `@` as `HEAD` (refspec.c:70-71).
        let src = if src == "@" { "HEAD" } else { src };
        // `match_explicit_lhs()` (remote.c:1181-1204): one local ref matching by
        // `count_refspec_match()` is the source; none falls back to
        // `try_explicit_object_name()` (remote.c:1130-1149), where anything
        // `repo_get_oid()` resolves is pushed under the name the user wrote; more
        // than one is refused. The matched ref carries the oid `one_local_ref()`
        // stored for it, unpeeled, so an annotated tag is pushed as the tag.
        let (src_name, new) = match crate::refname::count_refspec_match(src, &local_refs) {
            (1, Some(name)) => (name.clone(), repo.rev_parse_single(name.as_str())?.detach()),
            // `repo_get_oid()` takes a full-length hex without asking the object
            // store (`get_oid_basic()`, object-name.c), so an absent object is
            // still a source.
            (0, _) => match crate::objname::full_hex(repo, src)
                .or_else(|| repo.rev_parse_single(src).ok().map(|id| id.detach()))
            {
                Some(id) => (src.to_owned(), id),
                None => {
                    missing.push((requests.len(), format!("src refspec {src} does not match any")));
                    continue;
                }
            },
            _ => {
                missing.push((requests.len(), format!("src refspec {src} matches more than one")));
                continue;
            }
        };
        // An explicit `<dst>` outside `refs/` is placed against the advertisement by
        // `match_explicit()` (remote.c:1302-1331), which the wire layer does; a bare
        // `<src>` takes its destination from the source and is never matched.
        let unqualified_dst = (body.contains(':') && !dst.is_empty() && !dst.starts_with("refs/"))
            .then(|| push_proto::UnqualifiedDst { dst: dst.to_owned(), src_name: src_name.clone() });
        requests.push(Request {
            name: full_ref_name(repo, dst),
            src: Some(src_name.clone()),
            new,
            force,
            expected: None,
            only_if_absent: false,
            check_reachable: None,
            explicit_delete: false,
            unqualified_dst,
            explicit: true,
        });
    }
    Ok((requests, missing))
}

/// The destination side of a refspec as a full ref name. A `<dst>` that is
/// already qualified is used as written; a short one is resolved against the
/// *local* refs first (so `main` reaches `refs/heads/main`) and falls back to
/// `refs/heads/<dst>`, which is what `match_push_refs` settles on for a name
/// the remote does not carry yet.
fn full_ref_name(repo: &gix::Repository, dst: &str) -> String {
    if dst.starts_with("refs/") {
        return dst.to_string();
    }
    match repo.find_reference(dst) {
        Ok(r) => r.name().as_bstr().to_string(),
        Err(_) => format!("refs/heads/{dst}"),
    }
}

/// `transport_print_push_status()` (transport.c:850-899) in its non-porcelain
/// form: `To <dest>` once, then the up-to-date refs under `-v`, then the ones
/// that moved, then the ones that did not.
fn print_push_status(repo: &gix::Repository, outcome: &push_proto::Outcome, verbose: bool) {
    // `int summary_width = transport_summary_width(refs);` (transport.c:900).
    let width = push_proto::summary_width(repo, outcome);
    let mut printed = 0usize;

    let mut emit = |flag: char, summary: String, from: Option<&str>, to: &str, msg: Option<&str>| {
        if printed == 0 {
            eprintln!("To {}", outcome.url);
        }
        printed += 1;
        let refs = match from {
            Some(f) => format!("{} -> {}", prettify(f), prettify(to)),
            None => prettify(to).to_string(),
        };
        let msg = msg.map(|m| format!(" ({m})")).unwrap_or_default();
        eprintln!(" {flag} {summary:<width$} {refs}{msg}");
    };

    let short = |oid: &ObjectId| push_proto::quickref_abbrev(repo, oid);

    for pass in 0..3 {
        for s in &outcome.statuses {
            let up_to_date = s.up_to_date && s.result.is_ok();
            let ok = !up_to_date && s.result.is_ok();
            match pass {
                0 if !(up_to_date && verbose) => continue,
                1 if !ok => continue,
                2 if up_to_date || ok => continue,
                _ => {}
            }
            let to = s.report_name.as_deref().unwrap_or(&s.name);
            let from = s.src.as_deref();
            match &s.result {
                // `case REF_STATUS_REMOTE_REJECT: print_ref_status('!', "[remote
                // rejected]", …)` (transport.c) — a refusal the server sent back as an
                // `ng` line is not the same summary as one this side decided.
                Err(reason) => {
                    // `case REF_STATUS_EXPECTING_REPORT: print_ref_status('!',
                    // "[remote failure]", …)` (transport.c:793-798) is its own
                    // summary: the command was sent, and the report ended before
                    // answering it.
                    let summary = match (s.missing_report, s.remote_rejected) {
                        (true, _) => "[remote failure]",
                        (false, true) => "[remote rejected]",
                        (false, false) => "[rejected]",
                    };
                    emit('!', summary.into(), s.rejected_from(), to, Some(reason))
                }
                Ok(()) if up_to_date => emit('=', "[up to date]".into(), from, to, None),
                Ok(()) if s.new.is_null() => emit('-', "[deleted]".into(), None, to, None),
                Ok(()) if s.old.is_null() => {
                    let kind = if to.starts_with("refs/tags/") {
                        "[new tag]"
                    } else if to.starts_with("refs/heads/") {
                        "[new branch]"
                    } else {
                        "[new reference]"
                    };
                    emit('*', kind.into(), from, to, None);
                }
                Ok(()) => {
                    // `print_ok_ref_status`: `...` and a `+` flag for a forced
                    // update, `..` and a blank flag otherwise.
                    let (flag, sep, msg) = if s.forced {
                        ('+', "...", Some("forced update"))
                    } else {
                        (' ', "..", None)
                    };
                    emit(flag, format!("{}{sep}{}", short(&s.old), short(&s.new)), from, to, msg);
                }
            }
        }
    }
}

/// `prettify_refname()`: drop the namespace prefix from a full ref name.
fn prettify(name: &str) -> &str {
    for prefix in ["refs/heads/", "refs/tags/", "refs/remotes/"] {
        if let Some(short) = name.strip_prefix(prefix) {
            return short;
        }
    }
    name
}

/// `print_helper_status()` (send-pack.c:28-126): one machine-readable line per
/// ref on **stdout**, for a remote helper to parse.
///
/// It walks `remote_refs` — the remote's advertisement with each update's verdict
/// filled in by `match_push_refs()` — so every advertised ref appears, and the
/// ones no refspec matched are still reported, as `REF_STATUS_NONE`:
///
/// ```c
/// case REF_STATUS_NONE:  res = "error"; msg = "no match"; break;
/// case REF_STATUS_OK:    res = "ok";    break;
/// case REF_STATUS_UPTODATE: res = "ok"; msg = "up to date"; break;
/// case REF_STATUS_REJECT_NONFASTFORWARD: res = "error"; msg = "non-fast forward"; break;
/// ```
///
/// Note `non-fast forward`: the helper vocabulary is its own, spelled without the
/// second hyphen that the human-readable `To <url>` block uses. Newly created refs
/// come last, in the order `match_push_refs()` appended them. There is no trailing
/// blank line — each ref writes its own line and the loop ends.
fn print_helper_status(outcome: &push_proto::Outcome) {
    let line = |s: &push_proto::RefStatus| {
        let name = s.report_name.as_deref().unwrap_or(&s.name);
        match &s.result {
            Ok(()) if s.up_to_date => println!("ok {name} up to date"),
            Ok(()) => println!("ok {name}"),
            // `case REF_STATUS_EXPECTING_REPORT: res = "error"; msg = "expecting
            // report";` (builtin/send-pack.c:89-92) — the helper spelling has
            // nothing in common with the human one.
            Err(_) if s.missing_report => println!("error {name} expecting report"),
            // `REF_STATUS_REJECT_NONFASTFORWARD`'s helper spelling.
            Err(reason) if reason == "non-fast-forward" => println!("error {name} non-fast forward"),
            Err(reason) => println!("error {name} {reason}"),
        }
    };
    for name in &outcome.advertised {
        match outcome.statuses.iter().find(|s| &s.name == name) {
            Some(s) => line(s),
            None => println!("error {name} no match"),
        }
    }
    for s in &outcome.statuses {
        if !outcome.advertised.contains(&s.name) {
            line(s);
        }
    }
}

/// Walk `args` exactly the way git's parse-options walks them, emitting git's
/// diagnostics verbatim on the first entry it rejects.
fn parse(args: &[String]) -> Parsed {
    let mut st = State::default();
    let mut end_of_opts = false;
    let mut i = 0;

    while i < args.len() {
        let a = args[i].as_str();

        if end_of_opts || !a.starts_with('-') || a == "-" {
            // `if (argc > 0) { dest = argv[0]; refspec_appendn(&rs, argv + 1, argc - 1); }`
            // — the first non-option is the destination, the rest are refspecs.
            if st.dest.is_none() {
                st.dest = Some(a.to_string());
            } else {
                st.refspecs.push(a.to_string());
            }
            st.positionals += 1;
            i += 1;
            continue;
        }

        if a == "--" {
            end_of_opts = true;
            i += 1;
            continue;
        }

        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates and never takes
        // an `=<value>`, so it is not an `OPTS` entry and `resolve_long()` never
        // sees it. This table has no `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL`
        // renders the same block `-h` prints.
        if a == "--help-all" {
            return Parsed::Exit(super::show_usage(USAGE));
        }

        if let Some(body) = a.strip_prefix("--") {
            match long_opt(body, args, &mut i, &mut st) {
                Some(code) => return Parsed::Exit(code),
                None => continue,
            }
        }

        match short_opts(&a[1..], &mut i, &mut st) {
            Some(code) => return Parsed::Exit(code),
            None => continue,
        }
    }

    Parsed::Ok(st)
}

/// Handle one `--...` entry. Advances `i` past everything it consumed, or
/// returns the exit code of a diagnostic.
fn long_opt(body: &str, args: &[String], i: &mut usize, st: &mut State) -> Option<ExitCode> {
    let (name, inline) = match body.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (body, None),
    };

    let (idx, negated) = match resolve_long(name) {
        Resolved::Unique(idx, negated) => (idx, negated),
        Resolved::Ambiguous(first, second) => {
            // `PARSE_OPT_HELP_ERROR`: the message and the block, both on stderr.
            eprintln!("error: ambiguous option: {name} (could be --{first} or --{second})");
            return Some(super::help_error(USAGE));
        }
        Resolved::Unknown => {
            // git echoes the argument as written, `=value` included.
            eprint!("error: unknown option `{body}'\n{USAGE}");
            return Some(ExitCode::from(129));
        }
    };

    let def = &OPTS[idx];
    // The diagnostics name the matched form, not the abbreviation the user typed.
    let shown = if negated {
        format!("no-{}", def.long)
    } else {
        def.long.to_string()
    };

    // A negation never takes a value, and neither does a boolean.
    if (negated || def.kind == Kind::Bool) && inline.is_some() {
        eprintln!("error: option `{shown}' takes no value");
        return Some(ExitCode::from(129));
    }

    if negated {
        set_long(def.long, false, None, st);
        *i += 1;
        return None;
    }

    let value = match def.kind {
        Kind::Bool => None,
        // `PARSE_OPT_OPTARG` only ever reads a value glued on with `=`; a bare
        // `--signed` / `--force-with-lease` passes NULL to its callback.
        Kind::OptStr => inline,
        Kind::Str => match inline {
            Some(v) => Some(v),
            None => match args.get(*i + 1) {
                Some(v) => {
                    *i += 1;
                    Some(v.as_str())
                }
                None => {
                    eprintln!("error: option `{shown}' requires a value");
                    return Some(ExitCode::from(129));
                }
            },
        },
    };

    if let Some(code) = check_value(def, value) {
        return Some(code);
    }

    set_long(def.long, true, value, st);
    *i += 1;
    None
}

/// Run the value callback for the two options that declare one. Both fire during
/// the parse walk, so they are reported in argv order and before the post-parse
/// usage checks.
fn check_value(def: &OptDef, value: Option<&str>) -> Option<ExitCode> {
    match def.long {
        // `option_parse_push_signed`: a boolean, or `if-asked`, or a `die()`.
        // A bare `--signed` (value `None`) means "always" and is accepted.
        "signed" => match value {
            Some(v) if parse_maybe_bool(v).is_none() && !v.eq_ignore_ascii_case("if-asked") => {
                eprintln!("fatal: bad signed argument: {v}");
                Some(ExitCode::from(128))
            }
            _ => None,
        },
        // `parse_push_cas_option`: `<refname>[:<expect>]`. A bare option, or one
        // whose `<expect>` is empty or absent, means "use the tracking ref" and
        // resolves nothing; otherwise `<expect>` must name an object.
        "force-with-lease" => {
            let expect = value?.split_once(':')?.1;
            if expect.is_empty() || resolve_rev(expect) {
                return None;
            }
            eprintln!("error: cannot parse expected object name '{expect}'");
            Some(ExitCode::from(129))
        }
        _ => None,
    }
}

/// git's `git_parse_maybe_bool`: the boolean words (case-insensitive), the empty
/// string as false, or any integer [`parse_int`] accepts (non-zero being true).
/// `None` for anything else, which is what makes `--signed=<value>` `die`.
fn parse_maybe_bool(v: &str) -> Option<bool> {
    if v.is_empty() {
        return Some(false);
    }
    for word in ["true", "yes", "on"] {
        if v.eq_ignore_ascii_case(word) {
            return Some(true);
        }
    }
    for word in ["false", "no", "off"] {
        if v.eq_ignore_ascii_case(word) {
            return Some(false);
        }
    }
    parse_int(v).map(|n| n != 0)
}

/// git's `git_parse_int`, i.e. C `strtoimax(value, &end, 0)` followed by
/// `get_unit_factor(end)`: optional leading whitespace and sign, then digits in
/// a base the prefix selects (`0x` hex, a leading `0` octal, otherwise decimal),
/// then an optional single `k`/`m`/`g` suffix and nothing else. No digits, a
/// trailing suffix that is not a unit, or a result outside `int` range is a
/// failure — the bound really is 32-bit, since git passes
/// `maximum_signed_value_of_type(int)` as the maximum (`--signed=2147483647` is
/// accepted, `--signed=2147483648` `die`s).
fn parse_int(v: &str) -> Option<i32> {
    let s = v.trim_start();
    let (negative, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };

    let (digits, radix) = if let Some(rest) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (rest, 16)
    } else if s.len() > 1 && s.starts_with('0') {
        (&s[1..], 8)
    } else {
        (s, 10)
    };

    let end = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }

    let factor: i64 = match &digits[end..] {
        "" => 1,
        "k" | "K" => 1024,
        "m" | "M" => 1024 * 1024,
        "g" | "G" => 1024 * 1024 * 1024,
        _ => return None,
    };
    let magnitude = i64::from_str_radix(&digits[..end], radix)
        .ok()?
        .checked_mul(factor)?;
    // The sign is applied before the range check, so `-2g` (exactly `INT_MIN`)
    // is accepted while `2g` is not.
    i32::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// Whether `spec` names an object in the current repository, i.e. whether git's
/// `repo_get_oid` would have succeeded. Failing to open a repository at all
/// counts as "unresolvable", matching git's own outcome there.
///
/// A *full-length* object name is accepted as written, whether or not the object
/// is present: `get_oid_basic()` takes the `hexsz`-digit case through
/// `get_oid_hex()` and returns it without a lookup. This is load-bearing for
/// `--force-with-lease=<ref>:<expect>`, whose `<expect>` is the remote's tip —
/// the value a lease exists to detect having changed is exactly the one a stale
/// checkout cannot resolve. Measured against git 2.55.0: a 40-digit hex naming
/// no object is accepted, a 39-digit one is rejected.
fn resolve_rev(spec: &str) -> bool {
    if ObjectId::from_hex(spec.as_bytes()).is_ok() {
        return true;
    }
    let Ok(repo) = crate::setup::discover() else {
        return false;
    };
    repo.rev_parse_single(spec).is_ok()
}

/// Record the effect of long option `long`; `on` is false for the `--no-` form,
/// and `value` is whatever the option consumed (always `None` for a boolean and
/// for a negation, which parse-options never lets carry one).
///
/// `--thin` and `--progress` are recorded: they are `args.use_thin_pack` and
/// `args.progress`, which `send_pack()` hands to `pack-objects`.
fn set_long(long: &str, on: bool, value: Option<&str>, st: &mut State) {
    match long {
        "all" => st.send_all = on,
        "mirror" => st.send_mirror = on,
        "force" => st.force = on,
        "dry-run" => st.dry_run = on,
        "verbose" => st.verbose = on,
        "quiet" => st.verbose = st.verbose && !on,
        "atomic" => st.atomic = on,
        "progress" => st.progress = Some(on),
        "thin" => st.thin = on,
        "stdin" => st.from_stdin = on,
        "stateless-rpc" => st.stateless_rpc = on,
        "helper-status" => st.helper_status = on,
        "force-if-includes" => st.force_if_includes = on,
        "receive-pack" | "exec" => st.receive_pack = on.then(|| value.unwrap_or("").to_string()),
        "remote" => st.remote_name = on.then(|| value.unwrap_or("").to_string()),
        "push-option" => {
            if on {
                st.push_options.push(value.unwrap_or("").to_string());
            } else {
                // `OPT_STRING_LIST`'s `--no-` form clears the list.
                st.push_options.clear();
            }
        }
        // `option_parse_push_signed`: a bare `--signed` is "always", `--no-signed`
        // is "never", and the value grammar was already validated by
        // [`check_value`].
        "signed" => {
            st.signed = match (on, value) {
                (false, _) => push_proto::Signed::Never,
                (true, None) => push_proto::Signed::Always,
                (true, Some(v)) if v.eq_ignore_ascii_case("if-asked") => push_proto::Signed::IfAsked,
                (true, Some(v)) => match parse_maybe_bool(v) {
                    Some(true) => push_proto::Signed::Always,
                    _ => push_proto::Signed::Never,
                },
            };
        }
        "force-with-lease" => st.lease = on.then(|| value.map(str::to_string)),
        _ => {}
    }
}

/// The result of matching a long-option name against the table.
enum Resolved {
    /// `(table index, is a `--no-` negation)`.
    Unique(usize, bool),
    /// The last two candidates walked past, in table order — the pair git names.
    Ambiguous(String, String),
    Unknown,
}

/// Resolve `name` (the text between `--` and any `=`) the way parse-options
/// does: an exact match wins outright, otherwise every prefix match is collected
/// and two or more of them is an ambiguity.
fn resolve_long(name: &str) -> Resolved {
    for (idx, o) in OPTS.iter().enumerate() {
        if o.long == name {
            return Resolved::Unique(idx, false);
        }
        if name.strip_prefix("no-") == Some(o.long) {
            return Resolved::Unique(idx, true);
        }
    }

    // git keeps only the last two matches it walked past and names those.
    let mut last: Option<(usize, bool)> = None;
    let mut prev: Option<(usize, bool)> = None;
    for (idx, o) in OPTS.iter().enumerate() {
        if o.long.starts_with(name) {
            prev = last;
            last = Some((idx, false));
        }
        if format!("no-{}", o.long).starts_with(name) {
            prev = last;
            last = Some((idx, true));
        }
    }

    let display = |(idx, neg): (usize, bool)| {
        if neg {
            format!("no-{}", OPTS[idx].long)
        } else {
            OPTS[idx].long.to_string()
        }
    };
    match (prev, last) {
        (Some(p), Some(l)) => Resolved::Ambiguous(display(p), display(l)),
        (None, Some(l)) => Resolved::Unique(l.0, l.1),
        _ => Resolved::Unknown,
    }
}

/// Handle one clustered short-switch entry (`cluster` excludes the leading `-`).
/// `send-pack` declares `-v`, `-q`, `-n` and `-f`; `-h` is parse-options' own.
fn short_opts(cluster: &str, i: &mut usize, st: &mut State) -> Option<ExitCode> {
    for c in cluster.chars() {
        match c {
            'h' => {
                return Some(super::show_usage(USAGE));
            }
            // `OPT__VERBOSITY` counts up for `-v` and down for `-q`.
            'v' => st.verbose = true,
            'q' => st.verbose = false,
            'n' => st.dry_run = true,
            'f' => st.force = true,
            other => {
                eprint!("error: unknown switch `{other}'\n{USAGE}");
                return Some(ExitCode::from(129));
            }
        }
    }
    *i += 1;
    None
}

/// The two checks stock git makes after parsing and before it connects, in git's
/// own order. Both print the bare usage block on stderr and exit 129.
fn preflight(st: &State) -> Option<ExitCode> {
    // `if (!dest) usage_with_options(...)` — the destination is the first
    // positional, so no positionals at all means no destination.
    if st.positionals == 0 {
        eprint!("{USAGE}");
        return Some(ExitCode::from(129));
    }

    // "--all and --mirror are incompatible; neither makes sense with any
    // refspecs." Refspecs are every positional past the destination.
    let refspecs = st.positionals - 1;
    if (refspecs > 0 && (st.send_all || st.send_mirror)) || (st.send_all && st.send_mirror) {
        eprint!("{USAGE}");
        return Some(ExitCode::from(129));
    }

    None
}
