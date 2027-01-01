//! `git send-pack` — push objects and ref updates over the smart transfer
//! protocol, ported from git's `send-pack.c` (`send_pack()` / `receive_status()`,
//! git 2.55.0) and bridged onto gitoxide's transport.
//!
//! # What this ports
//!
//! git's `send_pack()` drives a `git-receive-pack` conversation: it reads the
//! server's capability advertisement, builds a `report-status` capability string,
//! writes the `<old> <new> <ref>` command list (the first line carrying the
//! capabilities after a NUL), streams a pack of the objects the remote lacks, and
//! parses the server's `report-status[-v2]`. In stock git the byte stream travels
//! down `fd[1]` to `git-remote-curl`, which POSTs it as
//! `application/x-git-receive-pack-request`.
//!
//! Here the same wire bytes are produced directly and the POST is performed by
//! `gix-transport`'s HTTP client: `handshake(Service::ReceivePack)` runs the GET
//! ref advertisement (with credential-helper auth), and `request()` performs the
//! POST with the receive-pack `Content-Type`. So the protocol logic is git's; the
//! transport is gitoxide's.
//!
//! # Deliberate scope
//!
//! Faithful to the common `git push over https` path: create, fast-forward and
//! forced ref updates, deletes, and `report-status` / `report-status-v2`.
//! `side-band-64k` is requested whenever the server advertises it and the
//! multiplexed stream is demultiplexed here (git's `sideband_demux` /
//! `demultiplex_sideband`), which is what puts the server's and its hooks'
//! `remote: …` lines on stderr and keeps the connection open until the server's
//! closing flush — the one it writes only after `post-receive` and `post-update`
//! have run. Push certificates (`--signed`), `--atomic` and `push-options` ARE
//! negotiated here, each refused when the server does not advertise the
//! capability rather than silently downgraded. A shallow repository sends its
//! grafts as `shallow <oid>` lines ahead of the commands. The
//! pack is what `pack-objects --revs --stdout` writes for it (send-pack.c:61-115),
//! thin unless `--no-thin` or a `no-thin` server says otherwise, with offset
//! deltas when the server advertised `ofs-delta`.
//!
//! # Configuration
//!
//! `send_pack()` reads two keys of its own (`send-pack.c:516-527`), both after
//! the transport is open:
//!
//!   * `push.negotiate` runs `git fetch --negotiate-only` against the push URL
//!     first, with the tips being pushed as `--negotiation-restrict`, and the
//!     commits it prints join the pack's haves so the pack leaves out what the
//!     rounds proved common (`get_commons_through_negotiation()`,
//!     send-pack.c:402-475). A child that fails — a protocol v0 server, one
//!     without `wait-for-done` — earns a warning and the push goes on.
//!   * `push.useBitmaps` becomes `--no-use-bitmap-index` on the `pack-objects`
//!     child. `gix-pack` has no bitmap reader, so the value is read and
//!     validated where git reads it and then steers nothing; the count here is
//!     already the un-accelerated one.
//!
//! The *position* of the read is observable and is reproduced: a bad value is
//! fatal for an already-up-to-date push and for `--dry-run`, and is not reached
//! at all when the remote could not be contacted.

use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};

use gix::hash::ObjectId;
use gix::odb::pack;
use gix::protocol::transport::client::blocking_io::{ExtendedBufRead, Transport};
use gix::protocol::transport::client::{MessageKind, TransportWithoutIO, WriteMode};
use gix::protocol::transport::packetline::blocking_io::encode;
use gix::protocol::transport::packetline::PacketLineRef;
use gix::protocol::transport::Service;
use gix::remote::Direction;

/// A ref update requested by the caller: set `name` on the remote to `new`,
/// forcing past a non-fast-forward only when `force` is set. `new` is the null
/// oid to delete the ref.
pub struct Request {
    /// Full remote ref name, e.g. `refs/heads/main`.
    pub name: String,
    /// The full name of the LOCAL ref this update comes from — git's
    /// `ref->peer_ref->name`, which is the left-hand side of the `<from> -> <to>`
    /// the status block prints. `None` for a deletion, which git prints with no
    /// source at all (`print_ref_status(..., from = NULL, ...)`, transport.c:691).
    pub src: Option<String>,
    /// The object id to push (null oid = delete).
    pub new: ObjectId,
    /// Whether a non-fast-forward update is permitted.
    pub force: bool,
    /// `--force-with-lease`: the value the remote ref is expected to hold. When
    /// set, this is sent as the command's old-oid so the server performs a
    /// compare-and-swap, and the local fast-forward check is skipped.
    pub expected: Option<ObjectId>,
    /// `--follow-tags` semantics: push this ref only when the remote does not
    /// advertise it at all. git filters followed tags against the advertisement
    /// ("annotated tags … that are **missing from the remote**"), and only the
    /// wire layer has that advertisement, so the porcelain marks the request and
    /// the filtering happens here. Without it a local tag object that differs
    /// from the remote's would be sent, rejected non-fast-forward, and turn an
    /// otherwise clean push into a failure.
    pub only_if_absent: bool,
    /// `--force-if-includes` / `push.useForceIfIncludes`: the remote-tracking ref
    /// the lease in [`expected`][Self::expected] was read from, set only when the
    /// lease actually came from one — git's `ref->check_reachable`, which
    /// `apply_cas()` arms on exactly that branch (remote.c:2837, :2851).
    ///
    /// When set, a lease that passes is not enough: the tip the remote advertises
    /// must also be reachable from the *local* ref's reflog, proving this
    /// checkout has seen it.
    pub check_reachable: Option<String>,
    /// A deletion the user asked for by name — `-d`/`--delete <name>` or the
    /// equivalent `:<name>` refspec. `match_explicit()` fails the whole push when
    /// such a name is not advertised, before a single command line is written:
    /// stock git sends only the flush packet and reports
    /// `error: unable to delete '<name>': remote ref does not exist`.
    pub explicit_delete: bool,
    /// An explicit `<src>:<dst>` whose `<dst>` is not `refs/`-qualified. Such a
    /// destination is resolved against the advertisement by `match_explicit()`
    /// (remote.c:1302-1331), which only the wire layer has, so [`name`][Self::name]
    /// is a placeholder until then.
    pub unqualified_dst: Option<UnqualifiedDst>,
    /// The request comes from an explicit refspec — neither a pattern, the
    /// matching refspec `:`, `--all`, `--mirror`, `--tags` nor a followed tag.
    /// Only those go through `match_explicit()` (remote.c:1279-1281), which
    /// refuses a destination a second explicit refspec lands on; everything else
    /// is placed by `match_push_refs()`'s remainder pass, which skips a
    /// destination that already has a source (remote.c:1619-1622).
    pub explicit: bool,
}

/// The two halves of a refspec `match_explicit()` needs to place an unqualified
/// destination: `dst_value` as written, and `matched_src->name`, the name of the
/// local ref `match_explicit_lhs()` matched, or the source text as written when it
/// fell back to `try_explicit_object_name()` (remote.c:1130-1149).
pub struct UnqualifiedDst {
    pub dst: String,
    pub src_name: String,
}

/// Which advertised refs a push may DELETE beyond the caller's explicit
/// requests — the `--mirror` / `--prune` half of the protocol, which can only be
/// computed here because it needs the ref advertisement.
pub enum DeleteScope {
    /// `--mirror`: every advertised ref the local repository no longer has.
    All,
    /// `--mirror` under `remote.<name>.push` refspecs: every advertised ref no
    /// refspec matched. `set_ref_status_for_push()` (remote.c:1693-1698) leaves
    /// such a ref's `new_oid` null once `send_mirror` is set, which makes it a
    /// deletion whether or not the local repository still has it.
    Unmatched,
    /// `--prune`: the push refspecs, so each advertised ref can be mapped BACK
    /// through them to the local ref it would have come from.
    ///
    /// ```c
    /// src_name = get_ref_match(rs, ref, send_mirror, FROM_DST, NULL);
    /// if (src_name) {
    ///         if (!src_ref_index.nr)
    ///                 prepare_ref_index(&src_ref_index, src);
    ///         if (!string_list_has_string(&src_ref_index, src_name))
    ///                 ref->peer_ref = alloc_delete_ref();
    ///         free(src_name);
    /// }
    /// ```
    ///
    /// (`match_push_refs()`, remote.c:1669-1677.) The name tested against the
    /// local refs is the *source* the refspec implies, not the advertised name:
    /// under `+refs/tags/*:refs/heads/*` the remote's `refs/heads/main` is kept
    /// only if a local `refs/tags/main` exists. Comparing the advertised name to
    /// the local refs instead answered "the branch is still here" and pruned
    /// nothing at all.
    Prune(Vec<PruneSpec>),
}

/// One refspec, reduced to what the prune scan reads off it.
pub enum PruneSpec {
    /// The matching refspec `:` (`--all`, or a configured default). `FROM_DST`
    /// answers with the advertised name itself — restricted to `refs/heads/`
    /// unless mirroring (remote.c:1404-1406).
    Matching,
    /// A pattern refspec: both sides carry exactly one `*`.
    Pattern {
        /// Left-hand side, the local names.
        src: String,
        /// Right-hand side, the remote names — `dst_side` in `get_ref_match()`,
        /// which falls back to the source when the refspec has no destination.
        dst: String,
    },
}

impl PruneSpec {
    /// `get_ref_match(..., FROM_DST, ...)` for one refspec: the local ref name
    /// `remote_ref` would have been pushed from, if this refspec covers it.
    fn source_of(&self, remote_ref: &str) -> Option<String> {
        match self {
            PruneSpec::Matching => remote_ref
                .starts_with("refs/heads/")
                .then(|| remote_ref.to_owned()),
            PruneSpec::Pattern { src, dst } => match_name_with_pattern(dst, remote_ref, src),
        }
    }
}

/// `match_name_with_pattern()` (remote.c:815-841): does `name` match the
/// single-`*` pattern `key`, and if so what does substituting the matched middle
/// into `value` produce?
///
/// ```c
/// klen = kstar - key;
/// ksuffixlen = strlen(kstar + 1);
/// namelen = strlen(name);
/// ret = !strncmp(name, key, klen) && namelen >= klen + ksuffixlen &&
///         !memcmp(name + namelen - ksuffixlen, kstar + 1, ksuffixlen);
/// ```
fn match_name_with_pattern(key: &str, name: &str, value: &str) -> Option<String> {
    let (kprefix, ksuffix) = key.split_once('*')?;
    let (vprefix, vsuffix) = value.split_once('*')?;
    let middle = name
        .strip_prefix(kprefix)?
        .strip_suffix(ksuffix)
        .filter(|_| name.len() >= kprefix.len() + ksuffix.len())?;
    Some(format!("{vprefix}{middle}{vsuffix}"))
}

/// Put `statuses` in `remote_refs` order: the advertisement as the remote sent
/// it, then the refs `match_push_refs()` appended with `make_linked_ref()`
/// because the remote did not have them, in the order they were matched
/// (`created`). Every consumer walks that list — `transport_print_push_status()`'s
/// three passes (transport.c:850-899), `print_helper_status()`, the tracking-ref
/// updates and `set_upstreams()` — so a status list in request order printed an
/// `nf zz main` push as `nf, zz, main` where git prints `main, zz, nf`. The sort
/// is stable, which keeps a proc-receive hook's several reports for one ref in
/// the order they came.
fn remote_refs_order(statuses: &mut [RefStatus], advertised: &[String], created: &[String]) {
    statuses.sort_by_cached_key(|s| remote_refs_position(advertised, created, &s.name));
}

/// Where `name` sits in `remote_refs`: its place in the advertisement, else
/// after it in match order ([`remote_refs_order`]).
fn remote_refs_position(advertised: &[String], created: &[String], name: &str) -> usize {
    advertised
        .iter()
        .position(|a| a == name)
        .or_else(|| created.iter().position(|c| c == name).map(|i| advertised.len() + i))
        .unwrap_or(usize::MAX)
}

/// A command `send_pack()` will write: the ref, its local source, the value the
/// remote advertised and the one it is asked to take.
struct Wire {
    name: String,
    src: Option<String>,
    old: ObjectId,
    new: ObjectId,
    forced: bool,
}

/// The `pre-push` hook's stdin: every ref of `remote_refs` that has a peer, in
/// that order, except the ones that will not be pushed —
///
/// ```c
/// switch (r->status) {
/// case REF_STATUS_REJECT_NONFASTFORWARD:
/// case REF_STATUS_REJECT_REMOTE_UPDATED:
/// case REF_STATUS_REJECT_STALE:
/// case REF_STATUS_UPTODATE:
///         return 0; /* skip refs which won't be pushed */
/// ```
///
/// (`pre_push_hook_feed_stdin()`, transport.c:1349-1360.) The other refusals
/// (`already exists`, `fetch first`, `needs force`) are listed. `old` is the
/// advertised value, which is what the remote really holds.
fn pre_push_lines(
    statuses: &[RefStatus],
    wire: &[Wire],
    advertised: &[String],
    created: &[String],
) -> Vec<PrePushRef> {
    let local = |src: Option<&str>, new: ObjectId| match src {
        Some(src) if !new.is_null() => src.to_owned(),
        _ => "(delete)".to_owned(),
    };
    let mut lines: Vec<PrePushRef> = statuses
        .iter()
        .filter(|s| !s.up_to_date && !s.pre_transport)
        .filter(|s| {
            !matches!(
                s.result.as_ref().err().map(String::as_str),
                Some("non-fast-forward" | "stale info" | "remote ref updated since checkout")
            )
        })
        .map(|s| PrePushRef {
            local: local(s.src.as_deref(), s.new),
            new: s.new,
            remote: s.name.clone(),
            old: s.old,
        })
        .chain(wire.iter().map(|w| PrePushRef {
            local: local(w.src.as_deref(), w.new),
            new: w.new,
            remote: w.name.clone(),
            old: w.old,
        }))
        .collect();
    lines.sort_by_cached_key(|l| remote_refs_position(advertised, created, &l.remote));
    lines
}

/// Wire-level options that change the request itself rather than the ref list.
#[derive(Default)]
pub struct SendOptions {
    /// `--atomic`: ask the server to apply every update or none. Requires the
    /// `atomic` capability; git errors rather than silently pushing
    /// non-atomically, and so does this.
    pub atomic: bool,
    /// `-o/--push-option` values, sent as their own pkt-line section between the
    /// command list and the pack. Requires the `push-options` capability.
    pub push_options: Vec<String>,
    /// Extra deletions to synthesize from the advertisement.
    pub delete_scope: Option<DeleteScope>,
    /// Ref names the caller is pushing, used with `delete_scope` to decide which
    /// advertised refs have no local counterpart.
    pub local_refs: HashSet<String>,
    /// `--signed`: send a push certificate signed with gpg.
    pub signed: Signed,
    /// `--receive-pack=<path>` / `--exec=<path>`, else `remote.<name>.receivepack`:
    /// the program to run in place of `git-receive-pack` on the other end. git
    /// hands it to `git_connect()` for a push (`connect_setup()`, transport.c:314).
    pub receive_pack: Option<String>,
    /// The *matching* refspec, if one is in play. `None` for every push that named
    /// its refs.
    pub matching: Option<Matching>,
    /// `--progress`: `transport->progress`, which `send_pack()` forwards to its
    /// `pack-objects` child as `--progress` and which is what makes that child
    /// print its `Total …` summary.
    pub progress: bool,
    /// `args->use_thin_pack`: `push`'s `--[no-]thin` (default on, builtin/push.c:59,
    /// :380), `send-pack --thin` (default off, builtin/send-pack.c:176), and always
    /// on through a remote helper, whose `push_git()` passes `--thin` from
    /// `options.thin = 1` (remote-curl.c:1375-1376, :1573) and which never takes
    /// `TRANS_OPT_THIN` from the transport (transport-helper.c:275-280).
    pub thin: bool,
    /// The `-v`/`-q` count, which `transport_set_verbosity()` hands the transport (builtin/push.c:374).
    pub verbosity: i32,
    /// `args->negotiation_include`: `remote.<name>.negotiationInclude`, which
    /// `git_transport_push()` hands `send_pack()` (transport.c:969). Empty for
    /// `git send-pack` and for a push through a remote helper, whose `send-pack`
    /// child leaves its static `args` zeroed (builtin/send-pack.c:27).
    pub negotiation_include: Vec<String>,
    /// `args->negotiation_restrict`: `remote.<name>.negotiationRestrict`
    /// (transport.c:970), empty in the same two cases.
    pub negotiation_restrict: Vec<String>,
    /// `Some` for `git send-pack`, carrying the `error()`s its source match already raised.
    /// `cmd_send_pack()` runs `match_push_refs()` itself, after `git_connect()` and the
    /// advertisement (builtin/send-pack.c:279-312), and a failed match there is a `goto
    /// cleanup` that closes the connection without writing anything more, where `git push`
    /// ends a failed match through `transport_disconnect()`, whose `disconnect_git()`
    /// writes a flush first (transport.c:1024-1025).
    /// Each error carries the number of requests built before its refspec, which
    /// places it among the destination errors in `match_explicit_refs()`'s one walk
    /// over the refspecs (remote.c:1351-1358).
    pub send_pack_match: Option<Vec<(usize, String)>>,
}

/// `TRANSPORT_PUSH_MATCHING`: push every local branch the remote already carries.
///
/// The branch list is the caller's — `get_ref_match()`'s `refs/heads/` candidate
/// set — and the advertisement decides which of them travel, which is why the
/// expansion happens after the handshake rather than in the request builder.
pub struct Matching {
    /// `+:` rather than `:` — a matching refspec may be forced like any other.
    pub force: bool,
    /// Every local branch, as `(full ref name, tip)`.
    pub branches: Vec<(String, ObjectId)>,
}

/// `--signed=<mode>` — git's `SEND_PACK_PUSH_CERT_*`.
#[derive(Default, Clone, Copy, PartialEq)]
pub enum Signed {
    /// `--signed=false` (the default): never send a certificate.
    #[default]
    Never,
    /// `--signed=if-asked`: send one only when the server advertises a nonce.
    IfAsked,
    /// `--signed` / `--signed=true`: send one, and fail if the server cannot
    /// take it.
    Always,
}

/// The server's per-ref verdict, from `report-status`.
pub struct RefStatus {
    /// The ref the push asked to update — git's `ref->name`.
    pub name: String,
    /// The local ref this update came from ([`Request::src`]).
    pub src: Option<String>,
    /// `option refname <name>` from `report-status-v2`: the ref that really moved,
    /// which a `proc-receive` hook can make different from [`name`][Self::name].
    /// git prefers it over `ref->name` everywhere it names the destination
    /// (`print_ref_status`, `print_ok_ref_status`, `transport_update_tracking_ref`).
    pub report_name: Option<String>,
    /// The remote's value before the update (null if the ref was created), after
    /// any `option old-oid` override.
    pub old: ObjectId,
    /// The value we asked it to take (null for a delete), after any
    /// `option new-oid` override.
    pub new: ObjectId,
    /// `Ok(())` on `ok`, `Err(reason)` on `ng` or a locally-rejected update.
    pub result: Result<(), String>,
    /// True when the update overwrote a non-descendant (`--force`).
    pub forced: bool,
    /// True when the local pre-flight found nothing to do (already up to date).
    pub up_to_date: bool,
    /// Rejected during matching rather than by the server: git reports these as a
    /// bare `error: <reason>` before any transport output, so they never appear in
    /// the `To <url>` block.
    pub pre_transport: bool,
    /// `REF_STATUS_REMOTE_REJECT`: the refusal came back from the server as an
    /// `ng <ref> <reason>` line rather than being decided here, which is the
    /// difference between git's `[remote rejected]` and `[rejected]` summaries.
    pub remote_rejected: bool,
    /// `REF_STATUS_EXPECTING_REPORT`: the command was sent and the server's
    /// status report came back without a verdict for it, which happens when the
    /// report stops early (a duplicate destination refspec makes `receive-pack`
    /// abort after the first `ng`). git keeps this apart from every other
    /// refusal: `print_ref_status('!', "[remote failure]", …, "remote failed to
    /// report status")` (transport.c:793-798), not `[rejected]`.
    pub missing_report: bool,
    /// The `advise()` block a [`pre_transport`][Self::pre_transport] refusal
    /// prints under its `error:` line, already gated on its advice slot.
    pub hint: Option<String>,
}

impl RefStatus {
    /// The `from` side `print_one_push_report()` hands `print_ref_status()` for
    /// a refused ref (transport.c:742-803): the local ref (`ref->peer_ref`),
    /// which for a deletion is the placeholder `alloc_delete_ref()` names
    /// `(delete)` — except where git passes `NULL`: `REF_STATUS_REJECT_NODELETE`,
    /// and a deletion the server refused or never answered
    /// (`ref->deletion ? NULL : ref->peer_ref`). `None` prints the remote ref
    /// alone.
    pub fn rejected_from(&self) -> Option<&str> {
        if !self.new.is_null() {
            return Some(self.src.as_deref().unwrap_or(&self.name));
        }
        let nodelete = matches!(&self.result, Err(r) if r == "remote does not support deleting refs");
        match self.remote_rejected || self.missing_report || nodelete {
            true => None,
            false => Some("(delete)"),
        }
    }

    /// Which of `transport_print_push_status()`'s three walks over `remote_refs`
    /// prints this ref (transport.c:864-897): `0` for `REF_STATUS_UPTODATE`
    /// (only under `-v` or `--porcelain`), `1` for `REF_STATUS_OK`, `2` for
    /// everything else.
    pub fn print_pass(&self) -> u8 {
        match (&self.result, self.up_to_date) {
            (Ok(()), true) => 0,
            (Ok(()), false) => 1,
            (Err(_), _) => 2,
        }
    }
}

/// The outcome of a push: the resolved destination URL and every ref's verdict.
pub struct Outcome {
    pub url: String,
    pub statuses: Vec<RefStatus>,
    /// Every ref the remote advertised, in the order it sent them — git's
    /// `remote_refs` list before `match_push_refs()` fills in the updates.
    /// `send-pack --helper-status` reports one line per entry, so the ones no
    /// refspec matched have to survive to the report as `no match`.
    pub advertised: Vec<String>,
    /// The tip each of [`advertised`][Self::advertised] names, in the same order: the `old_oid` every entry of
    /// `remote_refs` carries, which `transport_summary_width()` measures whether or not a refspec matched it
    /// (transport.c:881-892).
    pub advertised_tips: Vec<ObjectId>,
    /// `unpack ok`, or the server's failure reason.
    pub unpack: Result<(), String>,
    /// `send_pack()`'s `if (!remote_refs)` return (send-pack.c:542-547): the remote advertised
    /// nothing and no refspec named anything, so no command list was written and the
    /// connection was closed without its flush. The receive-pack on the other end reads EOF
    /// and dies `the remote end hung up unexpectedly`, which is how `finish_connect()` fails
    /// the push.
    pub no_refs: bool,
    /// The `pre-push` hook refused (or the caller's hook step otherwise ended the
    /// push) with this exit status. Nothing was sent and there is no status to
    /// print; the caller has already said what went wrong.
    pub aborted: Option<std::process::ExitCode>,
    /// `match_push_refs()` failed (`transport_push()`, transport.c:1466-1467): a
    /// refspec could not be matched against the advertisement, so neither the
    /// hook nor the upload ran. [`statuses`][Self::statuses] holds only the
    /// `error()`s the match raised, in the order it raised them.
    pub match_failed: bool,
    /// send-pack died under remote-curl without a status for any ref it sent (see [`HelperEnded`]): `Some(true)`
    /// when remote-curl died first and never answers its `push` command, `Some(false)` when it answered with an
    /// empty status list and exits 128 (`parse_push()`, remote-curl.c:1430-1456). Those refs are not in
    /// [`statuses`][Self::statuses].
    pub helper_ended: Option<bool>,
}

/// One line of the `pre-push` hook's stdin, `<local ref> <local oid> <remote
/// ref> <remote oid>` (`pre_push_hook_feed_stdin()`, transport.c:1340-1375).
pub struct PrePushRef {
    /// `peer_ref->name`: the local ref, or `(delete)` for a deletion.
    pub local: String,
    /// `new_oid`, null for a deletion.
    pub new: ObjectId,
    /// `ref->name`, the remote ref.
    pub remote: String,
    /// `old_oid`: what the remote advertised, null for a ref it does not have.
    pub old: ObjectId,
}

/// The caller's `pre-push` step: handed the hook's lines, it answers `None` to
/// go on or `Some(status)` to stop.
pub type PrePush<'a> = &'a mut dyn FnMut(&[PrePushRef]) -> Result<Option<std::process::ExitCode>>;


/// The certificate's signed payload — split out from the signing so the exact
/// bytes can be asserted without a gpg key in the loop.
fn push_cert_payload(
    pusher: &str,
    url: &str,
    nonce: &str,
    commands: &[(ObjectId, ObjectId, String)],
    push_options: &[String],
) -> String {
    let mut cert = String::new();
    cert.push_str("certificate version 0.1\n");
    cert.push_str(&format!("pusher {pusher}\n"));
    cert.push_str(&format!("pushee {url}\n"));
    cert.push_str(&format!("nonce {nonce}\n"));
    for opt in push_options {
        cert.push_str(&format!("push-option {opt}\n"));
    }
    cert.push('\n');
    for (old, new, name) in commands {
        cert.push_str(&format!("{old} {new} {name}\n"));
    }
    cert
}

/// Build a signed push certificate over `wire`, ported from git's
/// `generate_push_cert` (send-pack.c).
///
/// The signed payload is exactly:
///
/// ```text
/// certificate version 0.1
/// pusher <ident> <timestamp> <tz>
/// pushee <url>
/// nonce <nonce>
/// [push-option <opt>]…
///
/// <old> <new> <ref>…
/// ```
///
/// followed by the armored detached signature. The blank line is part of the
/// signed bytes, and so is the trailing newline of every command — a certificate
/// the server cannot verify byte-for-byte is worse than no certificate, so
/// nothing here is reformatted on the way out.
///
/// The `pusher` line names the SIGNING KEY, not the committer:
/// `generate_push_cert` writes `get_signing_key_id()` followed by `datestamp()`
/// (send-pack.c:368-370). For openpgp/x509 that is `user.signingKey` when set and
/// the committer ident otherwise; for `gpg.format = ssh` it is the key's
/// `ssh-keygen -lf` fingerprint. A receiving `git receive-pack` records the line
/// verbatim, so getting it wrong misattributes every signed push.
fn build_push_cert(
    repo: &gix::Repository,
    url: &str,
    nonce: &str,
    commands: &[(ObjectId, ObjectId, String)],
    push_options: &[String],
) -> Result<Vec<u8>> {
    let signer = crate::gitsig::Signer::resolve(repo);
    let key_id = signer.signing_key_id().map_err(sign_failure)?;
    // `datestamp()` (date.c): the current time and this machine's UTC offset, in
    // the same `<seconds> <+hhmm>` shape an ident carries.
    let cert = push_cert_payload(
        &format!("{key_id} {}", crate::date::datestamp()),
        url,
        nonce,
        commands,
        push_options,
    );

    let signature = signer.sign(cert.as_bytes()).map_err(sign_failure)?;

    let mut out = cert.into_bytes();
    out.extend_from_slice(&signature);
    Ok(out)
}

/// `send-pack.c:379`: `if (sign_buffer(...)) die(_("failed to sign the push
/// certificate"))`. `sign_buffer` has already written its own `error: …` line by
/// then, so the only thing left is the `die` — unless the backend died itself, in
/// which case its message *is* the last word.
fn sign_failure(e: crate::gitsig::SignFailure) -> anyhow::Error {
    match e {
        crate::gitsig::SignFailure::Silent => {
            anyhow::Error::new(crate::fatal::Silent(crate::fatal::EXIT_FATAL))
        }
        crate::gitsig::SignFailure::Fatal(m) => crate::fatal::die(m),
        crate::gitsig::SignFailure::Error(m) => {
            eprintln!("{}", crate::gitsig::report("error: ", &m));
            crate::fatal::die("failed to sign the push certificate")
        }
    }
}

/// The `die()` `send_pack()` reaches after the advertisement and before the command
/// list (send-pack.c:564-580), once its own `fatal:` line is out.
///
/// `die()` exits with the connection half-open: nothing more is written, not even a
/// flush, so the receive-pack on the other end reads EOF where its command list belongs
/// and dies `fatal: the remote end hung up unexpectedly` on the stderr it shares with a
/// local or ssh client; a `git://` daemon keeps that line in its own log. Over smart HTTP
/// there is no such peer, and the hang-up is reported on this side.
fn die_half_open<T: gix::protocol::transport::client::blocking_io::Transport>(
    connection: &mut gix::remote::Connection<'_, '_, '_, T>,
    url: &str,
) -> anyhow::Error {
    if url.starts_with("http://") || url.starts_with("https://") {
        return crate::fatal::die("the remote end hung up unexpectedly");
    }
    connection.skip_end_of_interaction();
    anyhow::Error::new(crate::fatal::Silent(crate::fatal::EXIT_FATAL))
}

/// `strbuf_add_unique_abbrev(&quickref, oid, DEFAULT_ABBREV)` (transport.c:740, :751): the
/// abbreviation `print_ok_ref_status()` writes on each side of `..`/`...`, unique in this
/// repository from `core.abbrev` (or its automatic length) up.
pub fn quickref_abbrev(repo: &gix::Repository, oid: &ObjectId) -> String {
    crate::abbrev::default_unique_abbrev(repo, oid)
}

/// `transport_summary_width()` (transport.c:871-892): twice the widest
/// [`quickref_abbrev`] over the `old_oid` and `new_oid` of every entry of `remote_refs`,
/// plus 3 for the `...`, or `2 * FALLBACK_DEFAULT_ABBREV + 3` when the list is empty.
///
/// ```c
/// for (; refs; refs = refs->next) {
///         maxw = measure_abbrev(&refs->old_oid, maxw);
///         maxw = measure_abbrev(&refs->new_oid, maxw);
/// }
/// if (maxw < 0)
///         maxw = FALLBACK_DEFAULT_ABBREV;
/// return (2 * maxw + 3);
/// ```
///
/// `remote_refs` is the whole advertisement with the refs the push creates appended, so an
/// advertised ref no refspec matched is measured too: its `old_oid` is its advertised tip and
/// its `new_oid` is null, which measures at the starting length.
pub fn summary_width(repo: &gix::Repository, outcome: &Outcome) -> usize {
    let widest = outcome
        .advertised_tips
        .iter()
        .chain(outcome.statuses.iter().flat_map(|s| [&s.old, &s.new]))
        .map(|oid| quickref_abbrev(repo, oid).len())
        .max();
    2 * widest.unwrap_or(crate::abbrev::FALLBACK_DEFAULT_ABBREV) + 3
}

/// Push `requests` to `remote` over receive-pack, returning each ref's verdict.
///
/// Ports `send_pack()`: negotiate capabilities, emit the command list, build and
/// stream the pack, and parse `report-status`. Ref updates that fail the local
/// fast-forward check are reported rejected and excluded from the wire request,
/// exactly as git's `set_ref_status_for_push` does before the pack is sent.
pub fn send_pack(
    repo: &gix::Repository,
    remote: &gix::Remote<'_>,
    requests: &[Request],
    dry_run: bool,
    opts: &SendOptions,
    pre_push: Option<PrePush<'_>>,
) -> Result<Outcome> {
    let null = ObjectId::null(repo.object_hash());
    let url = remote
        .url(Direction::Push)
        .or_else(|| remote.url(Direction::Fetch))
        .map(|u| u.to_bstring().to_string())
        .unwrap_or_default();

    // Open the push transport and run the receive-pack handshake (the GET ref
    // advertisement), authenticating through the repository's credential helper
    // exactly as gitoxide's fetch does. `--receive-pack`/`remote.<name>.receivepack`
    // has to be handed to the connect, not to the handshake: it names the program
    // the other end runs, which only exists as a choice while the connection is
    // being made (`connect_setup()`, transport.c:310-317).
    let mut connection = remote.connect_with_options(
        Direction::Push,
        gix::remote::connect::Options {
            receive_pack: super::fetch::local_service_program(
                remote.url(Direction::Push).or_else(|| remote.url(Direction::Fetch)),
                opts.receive_pack.as_deref().map(Into::into),
                "receive-pack",
            ),
            // git has moved to the top of the work tree by now; a relative URL is read from there.
            current_dir: crate::setup::setup_cwd(repo),
            ..Default::default()
        },
    )?;
    // remote-curl authenticates through `credential_fill()` and its helpers
    // (http.c:638-667); see [`super::credential::transport_authenticate`].
    let mut authenticate =
        super::credential::transport_authenticate(repo.config_snapshot().plumbing().clone());
    let transport = connection.transport_mut();
    // Apply the repository's transport configuration (user agent, http.* options)
    // the same way gix's ref_map does before a handshake.
    if let Ok(Some(config)) = repo.transport_options(url.as_str(), None) {
        let config = super::credential::with_post_authentication(
            config,
            repo.config_snapshot().plumbing().clone(),
            url.as_str().into(),
        );
        let config = super::fetch_progress::with_helper_verbosity(config, opts.verbosity);
        transport.configure(&*config).ok();
    }

    let handshake = match gix::protocol::handshake(
        &mut *transport,
        Service::ReceivePack,
        &mut authenticate,
        Vec::new(),
        &mut gix::progress::Discard,
    ) {
        Ok(h) => h,
        Err(e) => {
            // A 401 to the retry that carried credentials: `discover_refs()` dies.
            if crate::transport_err::http_auth_fatal(url.as_str(), Some(repo), &e).is_some() {
                crate::hosted::exit(128);
            }
            // Any other refusal of the ref advertisement: `discover_refs()` dies.
            if crate::transport_err::http_get_fatal(url.as_str(), Some(repo), &e).is_some() {
                crate::hosted::exit(128);
            }
            let err = anyhow::Error::from(e).context("receive-pack handshake failed");
            // An ssh transport that never connected exits the way git's does.
            // `ssh_fatal` has already written git's block; this layer returns a
            // `Result` rather than an exit code, so the status is set directly.
            if crate::transport_err::ssh_fatal(url.as_str(), &err).is_some() {
                crate::hosted::exit(128);
            }
            // Over the local transport `git_connect()` spawns the receive-pack
            // program itself and reads the advertisement from its stdout; when
            // that read comes up empty the caller dies with
            // `die_initial_contact(0)`, which names neither the program nor the
            // path. `--receive-pack=false` is exactly that shape.
            if crate::transport_err::is_local(url.as_str()) {
                crate::transport_err::initial_contact_fatal();
                crate::hosted::exit(128);
            }
            return Err(err);
        }
    };

    // Map every advertised ref to its tip so we can fill in each update's old
    // value (git's `remote_refs`, matched against `refs->name`).
    let mut advertised: HashMap<String, ObjectId> = HashMap::new();
    // The same names again in wire order, which is the order `print_helper_status()`
    // walks `remote_refs` in.
    let mut advertised_order: Vec<String> = Vec::new();
    if let Some(refs) = &handshake.refs {
        for r in refs {
            let (name, target, _peeled) = r.unpack();
            if let (Ok(name), Some(oid)) = (std::str::from_utf8(name), target) {
                if advertised.insert(name.to_owned(), oid.to_owned()).is_none() {
                    advertised_order.push(name.to_owned());
                }
            }
        }
    }
    let advertised_tips: Vec<ObjectId> = advertised_order.iter().map(|name| advertised[name]).collect();

    // git's capability selection (send-pack.c, "Does the other end support…"):
    // prefer report-status-v2, fall back to report-status; request side-band-64k
    // whenever it is offered; advertise the hash algorithm and agent.
    let caps = &handshake.capabilities;
    let status_report = if caps.contains("report-status-v2") {
        Some(2u8)
    } else if caps.contains("report-status") {
        Some(1u8)
    } else {
        None
    };
    let allow_deleting_refs = caps.contains("delete-refs");
    // `server_supports_hash(the_hash_algo->name, &object_format_supported)`
    // (`connect.c:661-681`), whose contract is two answers from one walk of the
    // advertisement:
    //
    // ```c
    // hash = next_server_feature_value("object-format", &len, &offset);
    // if (feature_supported)
    //         *feature_supported = !!hash;
    // if (!hash) {
    //         hash = hash_algos[GIT_HASH_SHA1_LEGACY].name;
    //         len = strlen(hash);
    // }
    // while (hash) {
    //         if (!xstrncmpz(desired, hash, len))
    //                 return 1;
    //         hash = next_server_feature_value("object-format", &len, &offset);
    // }
    // return 0;
    // ```
    //
    // — `object_format_supported` is whether the server named *any* algorithm,
    // and the return is whether one of the names it gave is this repository's.
    // A server that names none is a v0 peer and can only mean `sha1`, which is
    // why the fallback is a name rather than a "yes".
    let advertised_formats: Vec<String> = caps
        .iter()
        .filter(|c| c.name() == b"object-format".as_slice())
        .filter_map(|c| c.value().map(ToString::to_string))
        .collect();
    let object_format_supported = !advertised_formats.is_empty();
    let desired_hash = repo.object_hash().to_string();
    let server_supports_hash = if advertised_formats.is_empty() {
        desired_hash == gix::hash::Kind::Sha1.to_string()
    } else {
        advertised_formats.iter().any(|h| *h == desired_hash)
    };
    // `send-pack.c:588-589`, immediately after the capability probes above and
    // before a single command line is written:
    //
    // ```c
    // if (!server_supports_hash(r->hash_algo->name, &object_format_supported))
    //         die(_("the receiving end does not support this repository's hash algorithm"));
    // ```
    //
    // Without it a SHA-256 repository pushing to a SHA-1 peer walked on into
    // `set_ref_status_for_push()`, looked the peer's 40-hex `old` values up in a
    // 32-byte object store, and aborted the process on gix-odb's
    // `debug_assert_eq!(object_hash, id.kind())` (exit 101) instead of refusing.
    if !server_supports_hash {
        crate::git_fatal!("the receiving end does not support this repository's hash algorithm");
    }

    // Resolve each requested update against the advertisement, running git's
    // pre-flight fast-forward / delete checks. Rejected updates are reported but
    // never put on the wire (send-pack.c `check_to_send_update`).
    let mut wire: Vec<Wire> = Vec::new();
    // Every matched ref's new value, whether or not the update survived the
    // pre-flight checks above. `send_pack()` filters the *command list* with
    // `check_to_send_update()` (send-pack.c:593-621) and then hands
    // `pack_objects()` the whole `remote_refs` list anyway
    // (send-pack.c:689-690), whose loop is
    //
    // ```c
    // while (refs) {
    //         if (!is_null_oid(&refs->old_oid))
    //                 feed_object(&refs->old_oid, po_in, 1);
    //         if (!is_null_oid(&refs->new_oid))
    //                 feed_object(&refs->new_oid, po_in, 0);
    //         refs = refs->next;
    // }
    // ```
    //
    // — so a ref git refused to update still contributes its tip as a `want`,
    // and the pack a `--mirror` push sends carries the objects behind every
    // rejected branch as well as the accepted ones. Building the pack from the
    // command list alone left the peer three objects short of stock's.
    let mut pack_tips: Vec<ObjectId> = Vec::new();
    let mut statuses: Vec<RefStatus> = Vec::new();
    // The refs `match_push_refs()` appends to `remote_refs` because the remote
    // does not advertise them, in the order they were matched — the tail of the
    // list every report walks. See [`remote_refs_order`].
    let mut created: Vec<String> = Vec::new();
    // Every refusal `match_explicit()` raised, with the index of its request, in the
    // order the refspecs were walked (remote.c:1351-1358).
    let mut match_errors: Vec<(usize, String, Option<String>)> = Vec::new();
    // ```c
    // if (!ref->peer_ref)
    //         continue;
    // ```
    //
    // (`match_push_refs()`, remote.c, walking the *advertised* refs for a matching
    // refspec.) The expansion runs over what the remote has, not over what this
    // repository has: a local branch the remote does not carry is simply not
    // pushed, which is the whole difference between `git push origin :` and
    // `git push origin --all`.
    let matched: Vec<Request> = match &opts.matching {
        None => Vec::new(),
        Some(matching) => matching
            .branches
            .iter()
            .filter(|(name, _)| advertised.contains_key(name))
            .map(|(name, id)| Request {
                name: name.clone(),
                src: Some(name.clone()),
                new: *id,
                force: matching.force,
                expected: None,
                only_if_absent: false,
                check_reachable: None,
                explicit_delete: false,
                unqualified_dst: None,
                explicit: false,
            })
            .collect(),
    };
    let requests: Vec<&Request> = requests.iter().chain(matched.iter()).collect();
    // `match_explicit_refs()` places every explicit refspec before
    // `match_push_refs()` picks the remainder (remote.c:1597-1625), so the
    // destinations those refspecs claim are settled first:
    //
    // ```c
    // if (matched_dst->peer_ref) {
    //         ret = error(_("dst ref %s receives from more than one src"),
    //                     matched_dst->name);
    //         goto out;
    // } else {
    //         matched_dst->peer_ref = allocated_src ?
    //                                 matched_src :
    //                                 copy_ref(matched_src);
    // ```
    //
    // (`match_explicit()`, remote.c:1337-1346.) `count_refspec_match()` walks
    // `dst`, the advertisement with every ref `make_linked_ref()` appended to it
    // so far, so `main:refs/heads/x main:x` lands twice on one linked ref. A
    // second explicit refspec on a claimed destination is refused, even with the
    // same source; a pattern, the matching refspec or a followed tag is skipped
    // there instead (`if (dst_peer->peer_ref) goto free_name;`, remote.c:1619-1622).
    let mut linked: Vec<String> = Vec::new();
    let mut claimed: HashSet<String> = HashSet::new();
    let mut explicit_dst: HashMap<usize, std::result::Result<String, (String, Option<String>)>> = HashMap::new();
    for (req_idx, req) in requests.iter().enumerate().filter(|(_, req)| req.explicit) {
        let dst: Vec<String> = advertised_order.iter().chain(linked.iter()).cloned().collect();
        let placed = match_explicit_dst(repo, req, &dst).and_then(|name| {
            // An unqualified deletion the remote does not have gets no linked ref
            // and fails below with `unable to delete` (remote.c:1320-1322).
            if req.explicit_delete && !dst.contains(&name) {
                return Ok(name);
            }
            if !claimed.insert(name.clone()) {
                return Err((format!("dst ref {name} receives from more than one src"), None));
            }
            if !dst.contains(&name) {
                linked.push(name.clone());
            }
            Ok(name)
        });
        explicit_dst.insert(req_idx, placed);
    }
    // The linked refs head the refs `match_push_refs()` creates.
    created.extend(linked);
    // The remainder pass walks the local refs, `for (ref = src; ref; ref = ref->next)`
    // (remote.c:1599-1630), in `for_each_ref()` order, and `add_missing_tags()` runs
    // after it (:1632-1633). The order is the order the refs it creates are listed in.
    let mut order: Vec<usize> = (0..requests.len()).collect();
    order.sort_by_key(|&at| {
        let req = requests[at];
        match (req.explicit, req.only_if_absent) {
            (true, _) => (0, None),
            (false, false) => (1, req.src.as_deref()),
            (false, true) => (2, None),
        }
    });
    let mut remainder_srcs: HashSet<String> = HashSet::new();
    for (req_idx, req) in order.into_iter().map(|at| (at, requests[at])) {
        // A followed tag (`--follow-tags`) the remote already carries is dropped
        // outright — not reported, not sent — exactly as git omits it from the
        // ref list it builds after reading the advertisement.
        if req.only_if_absent && advertised.contains_key(&req.name) {
            continue;
        }
        // ```c
        // switch (count_refspec_match(dst_value, dst, &matched_dst)) {
        // case 1:
        //         break;
        // case 0:
        //         if (starts_with(dst_value, "refs/")) {
        //                 matched_dst = make_linked_ref(dst_value, dst_tail);
        //         } else if (is_null_oid(&matched_src->new_oid)) {
        //                 error(_("unable to delete '%s': remote ref does not exist"),
        //                       dst_value);
        // ```
        //
        // (remote.c:1315-1322.) An unqualified destination is resolved against
        // the *advertisement* by `refname_match()`, not guessed to be a branch.
        // `git push origin --delete outermost` therefore finds
        // `refs/tags/outermost`, which is the only way deleting a remote tag by
        // its short name has ever worked; guessing `refs/heads/outermost` made
        // every such delete report `remote ref does not exist`.
        let placed = match explicit_dst.remove(&req_idx) {
            Some(placed) => placed,
            // The remainder pass hands each local ref the first pattern that matches
            // it, or the matching refspec when none does (`get_ref_match()`,
            // remote.c:1376-1395), and leaves alone a destination that already has a
            // source (remote.c:1619-1622).
            None if !req.only_if_absent && req.src.as_ref().is_some_and(|src| !remainder_srcs.insert(src.clone())) => {
                continue
            }
            None if claimed.insert(req.name.clone()) => Ok(req.name.clone()),
            None => continue,
        };
        let name = match placed {
            Ok(name) => name,
            Err((reason, hint)) => {
                match_errors.push((req_idx, reason.clone(), hint.clone()));
                let name = req.unqualified_dst.as_ref().map_or(&req.name, |u| &u.dst).clone();
                if !advertised.contains_key(&name) && !created.contains(&name) {
                    created.push(name.clone());
                }
                statuses.push(RefStatus {
                    name,
                    src: req.src.clone(),
                    report_name: None,
                    old: null,
                    new: req.new,
                    result: Err(reason),
                    forced: false,
                    up_to_date: false,
                    pre_transport: true,
                    remote_rejected: false,
                    missing_report: false,
                    hint,
                });
                continue;
            }
        };
        let req = &Request {
            name,
            src: req.src.clone(),
            new: req.new,
            force: req.force,
            expected: req.expected,
            only_if_absent: req.only_if_absent,
            check_reachable: req.check_reachable.clone(),
            explicit_delete: req.explicit_delete,
            unqualified_dst: None,
            explicit: req.explicit,
        };
        if !advertised.contains_key(&req.name) && !created.contains(&req.name) {
            created.push(req.name.clone());
        }

        // The remote's current value of the ref. `--force-with-lease` never
        // changes it: git keeps the lease in `ref->old_oid_expect` and sends
        // `ref->old_oid` — the advertised value — in the update command, so the
        // lease is decided here and the server is asked for an ordinary forced
        // update. Sending the leased value as the old-oid instead turned a
        // client-side `! [rejected] … (stale info)` into a server-side
        // `cannot lock ref … but expected <lease>` reported as
        // `[remote rejected] … (incorrect old value provided)`.
        let remote_current = advertised.get(&req.name).copied().unwrap_or(null);
        if req.new != null {
            pack_tips.push(req.new);
        }
        let old = remote_current;
        let mut force = req.force;
        let deletion = req.new == null;

        let reject = |reason: &str| RefStatus {
            name: req.name.clone(),
            src: req.src.clone(),
            report_name: None,
            old,
            new: req.new,
            result: Err(reason.to_owned()),
            forced: false,
            up_to_date: false,
            pre_transport: false,
            remote_rejected: false,
            missing_report: false,
            hint: None,
        };

        if deletion && !allow_deleting_refs {
            statuses.push(reject("remote does not support deleting refs"));
            continue;
        }
        // A deletion whose destination the remote does not advertise and which the
        // user wrote unqualified fails during matching (`match_explicit()`), before
        // anything is sent: git reports `unable to delete '<name>': remote ref does
        // not exist` and the push fails. A `refs/`-qualified destination instead
        // becomes a new linked ref and its null→null command goes out on the wire,
        // which the branch below lets through.
        if deletion && req.explicit_delete && remote_current == null {
            let reason = format!(
                "unable to delete '{}': remote ref does not exist",
                req.name.strip_prefix("refs/heads/").unwrap_or(&req.name)
            );
            match_errors.push((req_idx, reason.clone(), None));
            statuses.push(RefStatus {
                result: Err(reason),
                pre_transport: true,
                ..reject("")
            });
            continue;
        }
        // A deletion is always sent, even when the remote has nothing at that name:
        // `match_explicit()` made a linked ref for it, so `send_pack()` writes the
        // null→null command and the server answers it (with a
        // `warning: deleting a non-existent ref` on band 2). Only a non-deletion
        // that already matches is dropped as up to date.
        if remote_current == req.new && !deletion {
            // Nothing to do — git reports this ref up to date and sends no command.
            statuses.push(RefStatus {
                name: req.name.clone(),
                src: req.src.clone(),
                report_name: None,
                old: remote_current,
                new: req.new,
                result: Ok(()),
                forced: false,
                up_to_date: true,
                pre_transport: false,
                remote_rejected: false,
                missing_report: false,
                hint: None,
            });
            continue;
        }

        // ```c
        // if (ref->expect_old_sha1) {
        //         if (!oideq(&ref->old_oid, &ref->old_oid_expect))
        //                 reject_reason = REF_STATUS_REJECT_STALE;
        //         else if (ref->check_reachable && ref->unreachable)
        //                 reject_reason = REF_STATUS_REJECT_REMOTE_UPDATED;
        //         else
        //                 force_ref_update = 1;
        // }
        // ```
        //
        // (remote.c:1712-1726.) The lease is a three-way decision made entirely
        // on this side, before the fast-forward ladder and before anything is
        // sent: a lease the advertisement contradicts is stale, a lease it
        // satisfies over a tip this checkout never saw is a remote update, and
        // one that survives both *becomes* the force. The stale arm is what
        // `--force-with-lease=<ref>:<oid>` against a moved ref reports, and it is
        // reported without a wire round trip at all.
        let mut forced = false;
        let mut lease_reject = None;
        if let Some(expected) = req.expected {
            if remote_current != expected {
                lease_reject = Some("stale info");
            } else if req.check_reachable.as_deref().is_some_and(|tracking| {
                remote_current != null
                    && !is_reachable_in_reflog(repo, &req.name, tracking, remote_current)
            }) {
                lease_reject = Some("remote ref updated since checkout");
            } else {
                force = true;
            }
        }

        // `set_ref_status_for_push()`'s "must fast-forward" ladder
        // (remote.c:1734-1745), in git's order — the first rung that fires is the
        // rejection, and each maps to the summary `print_ref_status()` prints for
        // that `REF_STATUS_REJECT_*` (transport.c:752-772). Creating a ref and
        // deleting one are never rejected here. `if (!reject_reason && …)` guards
        // the whole ladder, so a lease that already rejected keeps its own reason.
        let reject_reason = if lease_reject.is_some() {
            lease_reject
        } else if deletion || remote_current == null {
            None
        } else if req.name.starts_with("refs/tags/") {
            // A tag the remote already has: overwriting it is never a
            // fast-forward question, it is a clobber.
            Some("already exists")
        } else if repo.find_object(remote_current).is_err() {
            // We do not have what the remote is on, so we cannot prove anything
            // about it — `odb_has_object()` fails before the commit lookups.
            Some("fetch first")
        } else if !peels_to_commit(repo, remote_current) || !peels_to_commit(repo, req.new) {
            // `lookup_commit_reference_gently()` on either side: with a non-commit
            // involved there is no ancestry to test.
            Some("needs force")
        } else if is_fast_forward(repo, remote_current, req.new) != Some(true) {
            Some("non-fast-forward")
        } else {
            None
        };
        // "`--force` will defeat any rejection implemented by the rules above"
        // (remote.c:1747-1753) — it only records that the update was forced, which
        // is the leading `+` in the report.
        match reject_reason {
            Some(reason) if !force => {
                statuses.push(reject(reason));
                continue;
            }
            Some(_) => forced = true,
            None => {}
        }

        wire.push(Wire {
            name: req.name.clone(),
            src: req.src.clone(),
            old,
            new: req.new,
            forced,
        });
    }

    // `--mirror` / `--prune`: an advertised ref with no local counterpart is
    // deleted. This has to happen here rather than in the porcelain because only
    // the handshake knows what the remote actually has. `delete-refs` is required
    // for the same reason git requires it — without it the deletion cannot be
    // expressed on the wire at all.
    if let Some(scope) = &opts.delete_scope {
        // `if (ref->peer_ref) continue;` (remote.c:1639-1641): a ref some refspec
        // already matched is never a deletion candidate, whatever its verdict.
        let requested: HashSet<&str> = wire
            .iter()
            .map(|w| w.name.as_str())
            .chain(statuses.iter().map(|s| s.name.as_str()))
            .collect();
        let doomed: Vec<(&String, &ObjectId)> = advertised
            .iter()
            .filter(|(name, _)| !requested.contains(name.as_str()))
            .filter(|(name, _)| match scope {
                // `--mirror` reaches `get_ref_match()` through the matching
                // refspec with `send_mirror` set, which answers with the
                // advertised name for every ref, `refs/heads/` or not.
                DeleteScope::All => !opts.local_refs.contains(name.as_str()),
                DeleteScope::Unmatched => true,
                DeleteScope::Prune(specs) => specs
                    .iter()
                    .find_map(|spec| spec.source_of(name))
                    .is_some_and(|src| !opts.local_refs.contains(src.as_str())),
            })
            .collect();
        for (name, old) in doomed {
            if !allow_deleting_refs {
                statuses.push(RefStatus {
                    name: name.clone(),
                    src: None,
                    report_name: None,
                    old: *old,
                    new: null,
                    result: Err("remote does not support deleting refs".to_owned()),
                    forced: false,
            up_to_date: false,
            pre_transport: false,
            remote_rejected: false,
            missing_report: false,
            hint: None,
        });
                continue;
            }
            // Only the wire entry: the per-ref status is produced from the
            // server report alongside every other command, so pushing one here
            // too would report the deletion twice.
            wire.push(Wire {
                name: name.clone(),
                src: None,
                old: *old,
                new: null,
                forced: true,
            });
        }
    }

    // From here on everything walks `remote_refs` — the atomic check's "first
    // rejected ref", the command list, the pack's tips and every report — so
    // the verdicts and the commands are put in that order now.
    remote_refs_order(&mut statuses, &advertised_order, &created);
    wire.sort_by_cached_key(|w| remote_refs_position(&advertised_order, &created, &w.name));

    // ```c
    // if (match_push_refs(local_refs, &remote_refs, rs, match_flags))
    //         goto done;
    // ```
    //
    // (`transport_push()`, transport.c:1466-1467.) A refspec the match refused —
    // a deletion of a ref the remote does not have — fails the whole push before
    // the hook, the upload or any status block; the other refspecs are not sent.
    //
    // `git send-pack` reaches the same end from `cmd_send_pack()`, its source errors
    // included, and closes without the flush ([`SendOptions::send_pack_match`]). Its
    // `error()`s are out before that close, which the receive-pack on the other end
    // answers with its hang-up, so they are printed here rather than by the caller.
    let send_pack_errors = opts.send_pack_match.as_deref();
    if send_pack_errors.is_some_and(|e| !e.is_empty()) || statuses.iter().any(|s| s.pre_transport) {
        statuses.retain(|s| s.pre_transport);
        // Back into refspec order for the caller's `error:` lines; the report order
        // above is `remote_refs`', which the match never printed in.
        statuses.sort_by_key(|s| {
            match_errors.iter().position(|(_, reason, _)| s.result.as_ref().err() == Some(reason))
        });
        if let Some(errors) = send_pack_errors {
            // `match_explicit_refs()` walks the refspecs once and `match_explicit()`
            // raises a source refusal and a destination refusal from the same call,
            // so they come out in refspec order (remote.c:1351-1358). A source error
            // recorded before request `i` was built precedes that request's own.
            let mut sources = errors.iter().peekable();
            for (req_idx, reason, hint) in &match_errors {
                while let Some((_, reason)) = sources.next_if(|(before, _)| before <= req_idx) {
                    eprintln!("error: {reason}");
                }
                eprintln!("error: {reason}");
                if let Some(hint) = hint {
                    crate::advice::print_hint(hint);
                }
            }
            for (_, reason) in sources {
                eprintln!("error: {reason}");
            }
            statuses.clear();
            connection.skip_end_of_interaction();
        }
        return Ok(Outcome {
            url,
            statuses,
            advertised_tips,
            advertised: advertised_order,
            unpack: Ok(()),
            no_refs: false,
            aborted: None,
            match_failed: true,
            helper_ended: None,
        });
    }

    // `transport_push()` runs the `pre-push` hook here: after
    // `set_ref_status_for_push()` has decided every ref and before `push_refs()`
    // — so ahead of `send_pack()`'s own refusals below (transport.c:1475-1481).
    // A hook that fails ends the push with nothing sent.
    if let Some(hook) = pre_push {
        let lines = pre_push_lines(&statuses, &wire, &advertised_order, &created);
        if let Some(code) = hook(&lines)? {
            return Ok(Outcome {
                url,
                statuses: Vec::new(),
                advertised_tips,
                advertised: advertised_order,
                unpack: Ok(()),
                no_refs: false,
                aborted: Some(code),
                match_failed: false,
                helper_ended: None,
            });
        }
    }

    // ```c
    // if (!remote_refs) {
    //         fprintf(stderr, "No refs in common and none specified; doing nothing.\n"
    //                 "Perhaps you should specify a branch.\n");
    //         ret = 0;
    //         goto out;
    // }
    // ```
    //
    // (`send_pack()`, send-pack.c:542-547.) `remote_refs` is the advertisement with every
    // ref `match_push_refs()` created appended, so it is empty only when the remote has no
    // refs and nothing was matched — a matching push or `--tags` into an empty repository.
    // Nothing is written, not even the flush that ends an empty command list.
    if advertised_order.is_empty() && statuses.is_empty() && wire.is_empty() {
        eprintln!("No refs in common and none specified; doing nothing.");
        eprintln!("Perhaps you should specify a branch.");
        connection.skip_end_of_interaction();
        remote_refs_order(&mut statuses, &advertised_order, &created);
        return Ok(Outcome {
            url,
            statuses,
            advertised_tips,
            advertised: advertised_order,
            unpack: Ok(()),
            no_refs: true,
            aborted: None,
            match_failed: false,
            helper_ended: None,
        });
    }

    // `send_pack()` reads its own two keys here, right after the `if
    // (!remote_refs)` early return and before the capability selection below
    // (send-pack.c:516-527). Both go through `repo_config_get_bool`, so an
    // unreadable value dies — and it dies *late*, after the transport is open:
    // git reports it for an already-up-to-date push and for `--dry-run`, and
    // does not report it when the remote could not be reached at all.
    //
    //   * `push.negotiate` runs `git fetch --negotiate-only` against the same
    //     URL first ([`get_commons_through_negotiation`]), and the commits it
    //     prints join the pack's haves, so the pack leaves out what the rounds
    //     proved common.
    //   * `push.useBitmaps` becomes `args->disable_bitmaps`, i.e.
    //     `--no-use-bitmap-index` on the `pack-objects` child. `gix-pack` has no
    //     bitmap reader, so the count is already the un-accelerated one.
    let mut commons: Vec<ObjectId> = Vec::new();
    match crate::repo_settings::config_bool_strict(repo, "push.negotiate") {
        Err(message) => crate::git_fatal!("{message}"),
        Ok(Some(true)) => {
            // `remote_refs` in its own order — the advertisement, then the refs
            // `match_push_refs()` created — each with the `new_oid` that
            // `set_ref_status_for_push()` copied from its peer (remote.c:1691-1692),
            // which up-to-date and rejected refs carry as well.
            let mut tips: Vec<(&str, ObjectId)> = statuses
                .iter()
                .map(|s| (s.name.as_str(), s.new))
                .chain(wire.iter().map(|w| (w.name.as_str(), w.new)))
                .collect();
            tips.sort_by_cached_key(|(name, _)| remote_refs_position(&advertised_order, &created, name));
            let tips: Vec<ObjectId> = tips.into_iter().map(|(_, id)| id).collect();
            commons = get_commons_through_negotiation(repo, &url, opts, &tips)?;
        }
        Ok(_) => {}
    }
    if let Err(message) = crate::repo_settings::config_bool_strict(repo, "push.usebitmaps") {
        crate::git_fatal!("{message}");
    }

    // `if (server_supports("side-band-64k")) use_sideband = 1;` (send-pack.c:573).
    // git asks for it unconditionally, and it is what carries every `remote:` line
    // back — including everything the server's hooks wrote — and what keeps the
    // conversation open until the server's own closing flush.
    let use_sideband = caps.contains("side-band-64k");

    let mut cap_buf = String::new();
    match status_report {
        Some(2) => cap_buf.push_str(" report-status-v2"),
        Some(1) => cap_buf.push_str(" report-status"),
        _ => {}
    }
    if use_sideband {
        cap_buf.push_str(" side-band-64k");
    }
    // ```c
    // if (quiet_supported && (args->quiet || !args->progress))
    //         strbuf_addstr(&cap_buf, " quiet");
    // ```
    //
    // (send-pack.c:623-624.) `quiet` tells `receive-pack` not to run its own
    // progress meter over the pack it indexes, and the sender asks for it
    // whenever it is not itself showing progress. `args->quiet` is the caller's
    // `-q`: `transport.c:918` sets it from `transport->verbose < 0`, while
    // `cmd_send_pack` leaves its `quiet` at the `unsigned quiet = 0;` of
    // builtin/send-pack.c:173 — no option in that table ever assigns it, so for
    // `git send-pack` the condition is exactly `!args->progress`. The shared
    // [`SendOptions`] carries no `quiet` of its own, so the one combination this
    // cannot yet tell apart is `git push -q --progress`, where git suppresses the
    // meter on both ends and this asks only for the local one.
    if caps.contains("quiet") && !opts.progress {
        cap_buf.push_str(" quiet");
    }
    // `--atomic` and `-o` are refused rather than downgraded: git errors when the
    // receiving end lacks the capability, because pushing non-atomically (or
    // dropping the options) would silently do something other than what was asked.
    if opts.atomic {
        if !caps.contains("atomic") {
            // `die(_("the receiving end does not support --atomic push"))`
            // (send-pack.c:574-575), reached with the connection still half-open —
            // the same shape as the two refusals around it ([`die_half_open`]).
            eprintln!("fatal: the receiving end does not support --atomic push");
            return Err(die_half_open(&mut connection, &url));
        }
        cap_buf.push_str(" atomic");
    }
    if !opts.push_options.is_empty() {
        if !caps.contains("push-options") {
            // `send_pack()` dies with this line (send-pack.c:579-580) and the
            // connection half-open ([`die_half_open`]), exit 128.
            eprintln!("fatal: the receiving end does not support push options");
            return Err(die_half_open(&mut connection, &url));
        }
        cap_buf.push_str(" push-options");
    }
    // `object-format` comes *after* `atomic` and `push-options` in the request,
    // not before them (send-pack.c:617-630 builds `cap_buf` in that order). The
    // capability list is order-insensitive to a conforming server, but it is what
    // a recorded pkt-line stream is compared against.
    if object_format_supported {
        cap_buf.push_str(&format!(" object-format={}", repo.object_hash()));
    }
    // `push-cert=<nonce>`: the server hands out a nonce that the certificate has
    // to quote back, which is what stops a captured certificate from being
    // replayed against a different push.
    let nonce = caps
        .capability("push-cert")
        .and_then(|c| c.value())
        .map(|v| v.to_string())
        .filter(|v| !v.is_empty());
    let sign_cert = match opts.signed {
        Signed::Never => false,
        Signed::IfAsked => {
            // `send_pack()` (send-pack.c): the two non-`never` modes differ only
            // in how loudly they give up on a server that advertised no nonce.
            //
            // ```c
            // else if (args->push_cert == SEND_PACK_PUSH_CERT_IF_ASKED)
            //         warning(_("not sending a push certificate since the"
            //                   " receiving end does not support --signed push"));
            // ```
            if nonce.is_none() {
                eprintln!(
                    "warning: not sending a push certificate since the receiving end does not support --signed push"
                );
            }
            nonce.is_some()
        }
        Signed::Always => {
            if nonce.is_none() {
                // `die(_("the receiving end does not support --signed push"))`
                // (send-pack.c:565-566). `send_pack()` dies with the connection
                // still half-open ([`die_half_open`]), exit 128.
                eprintln!("fatal: the receiving end does not support --signed push");
                return Err(die_half_open(&mut connection, &url));
            }
            true
        }
    };
    if sign_cert {
        cap_buf.push_str(" push-cert");
    }
    cap_buf.push_str(&format!(" agent={}", super::version::user_agent_sanitized()));
    // ```c
    // repo_config_get_bool(r, "transfer.advertisesid", &advertise_sid);
    // ...
    // if (!server_supports("session-id"))
    //         advertise_sid = 0;
    // ...
    // if (advertise_sid)
    //         strbuf_addf(&cap_buf, " session-id=%s", trace2_session_id());
    // ```
    //
    // (send-pack.c:562, :579-580, :633-634.) Opt-in on both ends: the config says
    // this process is willing to name itself, and the server has to have
    // advertised that it understands the capability. The id is the same trace2
    // SID `upload-pack` advertises under the same setting.
    let advertise_sid = repo
        .config_snapshot()
        .boolean("transfer.advertiseSID")
        .unwrap_or(false);
    if advertise_sid && caps.contains("session-id") {
        cap_buf.push_str(&format!(" session-id={}", crate::trace2::session_id()));
    }

    // ```c
    // static void atomic_push_failure(struct send_pack_args *args,
    //                                 struct ref *remote_refs,
    //                                 struct ref *failing_ref)
    // {
    //         error(_("atomic push failed for ref %s. status: %d"),
    //               failing_ref->name, failing_ref->status);
    //         for (struct ref *ref = remote_refs; ref; ref = ref->next) {
    //                 if (ref->status != REF_STATUS_NONE &&
    //                     ref->status != REF_STATUS_OK &&
    //                     ref->status != REF_STATUS_UPTODATE)
    //                         continue;
    //                 ref->status = REF_STATUS_ATOMIC_PUSH_FAILED;
    //         }
    // }
    // ```
    //
    // (send-pack.c.) `--atomic` is decided *before* the wire request: one ref the
    // local checks rejected takes every other ref down with it and nothing is
    // sent at all. Sending the survivors instead publishes half of what the user
    // asked to publish atomically, which is the one outcome the option exists to
    // prevent.
    //
    // The number in the message is the `enum ref_status` ordinal of the ref that
    // failed. `2` for a non-fast-forward is the value this corpus measures; the
    // rest follow the enum's declaration order in remote.h.
    if opts.atomic {
        if let Some(failing) = statuses.iter().find(|s| s.result.is_err()) {
            let status = match failing.result.as_ref().err().map(String::as_str) {
                Some("non-fast-forward") => 2,
                Some("already exists") => 3,
                Some("remote does not support deleting refs") => 4,
                Some("fetch first") => 5,
                Some("needs force") => 6,
                Some("stale info") => 7,
                // `REF_STATUS_REJECT_SHALLOW` sits at 8 between them
                // (remote.h:180-193), so the remote-updated rejection is 9.
                Some("remote ref updated since checkout") => 9,
                _ => 2,
            };
            eprintln!("error: atomic push failed for ref {}. status: {status}", failing.name);
            for w in wire.drain(..) {
                statuses.push(RefStatus {
                    name: w.name,
                    src: w.src,
                    report_name: None,
                    old: w.old,
                    new: w.new,
                    result: Err("atomic push failed".to_owned()),
                    forced: false,
                    up_to_date: false,
                    pre_transport: false,
                    remote_rejected: false,
                    missing_report: false,
                    hint: None,
                });
            }
            remote_refs_order(&mut statuses, &advertised_order, &created);
            return Ok(Outcome {
                url,
                statuses,
                advertised_tips,
                advertised: advertised_order,
                unpack: Ok(()),
                no_refs: false,
                aborted: None,
                match_failed: false,
                helper_ended: None,
            });
        }
    }

    // `--dry-run`: everything up to the wire request has run (handshake, the local
    // fast-forward checks above), but nothing is sent. Report the surviving updates
    // as they would land, exactly as git's dry run does.
    if dry_run {
        for w in &wire {
            statuses.push(RefStatus {
                name: w.name.clone(),
                src: w.src.clone(),
                report_name: None,
                old: w.old,
                new: w.new,
                result: Ok(()),
                forced: w.forced,
            up_to_date: false,
            pre_transport: false,
            remote_rejected: false,
            missing_report: false,
            hint: None,
        });
        }
        remote_refs_order(&mut statuses, &advertised_order, &created);
        return Ok(Outcome {
            url,
            statuses,
            advertised_tips,
            advertised: advertised_order,
            unpack: Ok(()),
            no_refs: false,
            aborted: None,
            match_failed: false,
            helper_ended: None,
        });
    }

    // Nothing survived the checks: no request to send. Report what we have.
    if wire.is_empty() {
        remote_refs_order(&mut statuses, &advertised_order, &created);
        return Ok(Outcome {
            url,
            statuses,
            advertised_tips,
            advertised: advertised_order,
            unpack: Ok(()),
            no_refs: false,
            aborted: None,
            match_failed: false,
            helper_ended: None,
        });
    }

    // Build the command list. The first command carries the capability string
    // after a NUL; the rest are bare (send-pack.c `packet_buf_write`).
    let mut req_buf: Vec<u8> = Vec::new();
    // `advertise_shallow_grafts_buf()` (send-pack.c:261-274, :647-648): one
    // `shallow <oid>` line per graft ahead of the commands, in the graft list's oid
    // order, so the receiving end knows where the pushed history stops.
    if let Some(commits) = repo.shallow_commits()? {
        let mut grafts: Vec<ObjectId> = commits.iter().copied().collect();
        grafts.sort();
        for id in grafts {
            encode::data_to_write(format!("shallow {id}\n").as_bytes(), &mut req_buf)?;
        }
    }
    if sign_cert {
        // git's `generate_push_cert`: a header block (version, pusher, pushee,
        // nonce, then any push options), a blank line, the same `<old> <new>
        // <ref>` command lines the unsigned form would send, and a gpg
        // signature over exactly those bytes. The whole thing rides between
        // `push-cert` and `push-cert-end` pkt-lines, with the capability string
        // attached to the OPENING line rather than to a command.
        let commands: Vec<(ObjectId, ObjectId, String)> =
            wire.iter().map(|w| (w.old, w.new, w.name.clone())).collect();
        let cert = build_push_cert(
            repo,
            &url,
            nonce.as_deref().unwrap_or_default(),
            &commands,
            &opts.push_options,
        )?;
        encode::data_to_write(format!("push-cert\0{cap_buf}").as_bytes(), &mut req_buf)?;
        for line in cert.split_inclusive(|b| *b == b'\n') {
            encode::data_to_write(line, &mut req_buf)?;
        }
        encode::data_to_write(b"push-cert-end\n", &mut req_buf)?;
    } else {
        for (i, w) in wire.iter().enumerate() {
            let line = if i == 0 {
                format!("{} {} {}\0{}", w.old, w.new, w.name, cap_buf)
            } else {
                format!("{} {} {}", w.old, w.new, w.name)
            };
            encode::data_to_write(line.as_bytes(), &mut req_buf)?;
        }
    }
    encode::write_packet_line(&PacketLineRef::Flush, &mut req_buf)?;

    // Push options ride in their own pkt-line section between the command list's
    // flush and the pack, one option per line, terminated by a flush (git's
    // `send_pack()` after `advertise_push_options`).
    if !opts.push_options.is_empty() {
        for opt in &opts.push_options {
            encode::data_to_write(opt.as_bytes(), &mut req_buf)?;
        }
        encode::write_packet_line(&PacketLineRef::Flush, &mut req_buf)?;
    }

    // Build the pack of objects the remote lacks: everything reachable from the
    // new tips, minus everything reachable from the advertised/old tips it already
    // has (git's `pack-objects --revs <new> --not <haves>`). A delete needs no
    // pack.
    let need_pack = wire.iter().any(|w| w.new != null);
    let mut pack_failed = false;
    // What `pack-objects` is fed. The pack itself is generated once the commands are out:
    // `send_pack()` writes them with `write_or_die()` before `pack_objects()` starts the child
    // that writes it (send-pack.c:693-694, :712-713), so a receiving end on its way out takes the
    // commands, and the `EPIPE` its going leaves behind falls on the pack.
    let pack_input = if need_pack {
        let wants: Vec<ObjectId> = pack_tips.clone();
        // Haves are everything the remote advertised plus the old tips, restricted
        // to objects we actually hold locally (git's `feed_object(negative)` skips
        // objects the local odb lacks).
        let mut haves: Vec<ObjectId> = advertised.values().copied().collect();
        // The commits `push.negotiate` proved common, after the advertisement and
        // before the old tips (`pack_objects()`, send-pack.c:86-96).
        haves.extend(commons.iter().copied());
        haves.extend(wire.iter().map(|w| w.old).filter(|o| *o != null));
        // `pack_objects()` (send-pack.c:61-115): `--thin` from `args->use_thin_pack`,
        // which a server advertising `no-thin` clears (:548-549), `--delta-base-offset`
        // when the server advertised `ofs-delta` (:538-539), and `--all-progress`
        // under `args->progress` (:74-75, odb/source-files.c:847-849), which draws
        // every meter and the closing `Total …` line on stderr.
        let thin = opts.thin && !caps.contains("no-thin");
        // `pack-objects --revs` reads the wants `pack_objects()` feeds it in
        // `remote_refs` order, every ref with a new value (send-pack.c:91-96), and
        // `get_reference()` dies on the first object it cannot parse:
        // `die("bad object %s", name)` (revision.c). A full-length hex source is
        // accepted without its object (`get_oid_basic()`), so this is where an
        // absent one fails. `send_pack()` then sends no pack, reads the report the
        // receiving end makes of the missing pack and fails (send-pack.c:713-735).
        let mut fed: Vec<(usize, ObjectId)> = wire
            .iter()
            .map(|w| (w.name.as_str(), w.new))
            .chain(statuses.iter().map(|s| (s.name.as_str(), s.new)))
            .filter(|(_, new)| *new != null)
            .map(|(name, new)| (remote_refs_position(&advertised_order, &created, name), new))
            .collect();
        fed.sort_by_key(|(at, _)| *at);
        match fed.iter().find(|(_, new)| !repo.has_object(*new)) {
            Some((_, bad)) => {
                eprintln!("fatal: bad object {bad}");
                pack_failed = true;
                None
            }
            None => Some((wants, haves, thin)),
        }
    } else {
        None
    };

    // `git_transport_push()` closes both ends without the flush `disconnect_git()`
    // would send, and clears `finished_handshake` (transport.c:999-1003, :1024-1025).
    connection.skip_end_of_interaction();

    let is_http = url.starts_with("http://") || url.starts_with("https://");
    // Over http send-pack is remote-curl's child, and after a failed `pack-objects` it
    // closes its stdout with neither pack nor the flush that ends a stateless request
    // (send-pack.c:713-716, :741-742). `rpc_service()` reads that request with
    // `packet_read_with_status()`, which is not gentle on end of file
    // (remote-curl.c:674-675), so remote-curl dies `the remote end hung up unexpectedly`
    // (pkt-line.c:371) before it posts anything. send-pack then reads remote-curl's end:
    // the demultiplexer names itself and `receive_status()` dies the same way, and the
    // push goes on with a dead helper ([`Outcome::helper_ended`]).
    if pack_failed && is_http {
        eprintln!("fatal: the remote end hung up unexpectedly");
        if use_sideband {
            Sideband::new(repo).disconnected("send-pack");
        }
        if status_report.is_some() {
            eprintln!("fatal: the remote end hung up unexpectedly");
        }
        return Ok(Outcome {
            url,
            statuses,
            advertised_tips,
            advertised: advertised_order,
            unpack: Ok(()),
            no_refs: false,
            aborted: None,
            match_failed: false,
            helper_ended: Some(true),
        });
    }
    // Anywhere else the commands go out and the write half is closed where the pack
    // belonged, `close(out)` and on a socket `shutdown(fd[0], SHUT_WR)`
    // (send-pack.c:713-716); the receiving end reports the pack it never got.
    let close_write = if pack_failed { connection.transport_mut().write_half_closer() } else { None };

    // POST the request: command list + flush + pack, written verbatim (the pack is
    // not pkt-line framed). `into_parts` hands back the raw writer and the response
    // reader; the writer must be dropped before the response is read.
    let (mut writer, mut reader) = connection
        .transport_mut()
        .request(WriteMode::Binary, MessageKind::Flush, false)?
        .into_parts();
    let broken_pipe = |e: &std::io::Error| e.kind() == std::io::ErrorKind::BrokenPipe;
    // The commands go out through `write_or_die()`, and the flush that ends them (or the push
    // options after them) through a `packet_flush()` of its own (send-pack.c:693-694).
    // git runs with `SIGPIPE` at its default (common-init.c:27-35), so a receiving end already
    // gone kills it in that `write()`, and `check_pipe()` stages the same death for an `EPIPE`
    // that gets through (write-or-die.c:91-97, run-command.c:1150-1161): nothing on stderr.
    let (commands, flush) = req_buf.split_at(req_buf.len() - 4);
    let wrote = writer.write_all(commands).and_then(|()| writer.write_all(flush));
    if wrote.as_ref().is_err_and(|e| !is_http && broken_pipe(e)) {
        crate::sigpipe::exit_broken_pipe();
    }
    let pack_bytes = match &pack_input {
        Some((wants, haves, thin)) if wrote.is_ok() => {
            super::pack_objects::pack_for_push(repo, wants, haves, *thin, caps.contains("ofs-delta"), opts.progress)?
        }
        _ => Vec::new(),
    };
    // The pack is `pack-objects` writing to the same descriptor (send-pack.c:81-84, :712), and a
    // closed pipe kills that child by `SIGPIPE`, which `odb_pack_generator_files_finish()` passes
    // over in silence as the consumer hanging up (odb/source-files.c:777-790). `send_pack()` goes
    // on to read the status (send-pack.c:712-735), whose end of stream reports the hang-up.
    let wrote = wrote
        .and_then(|()| if pack_input.is_some() { writer.write_all(&pack_bytes) } else { Ok(()) })
        .and_then(|()| writer.flush())
        .or_else(|e| if !is_http && broken_pipe(&e) { Ok(()) } else { Err(e) });
    drop(writer);
    if let Some(close_write) = close_write {
        close_write();
    }
    // Once a request failed remote-curl reads on to the end of what send-pack writes and drops it
    // (remote-curl.c:1143-1151), so over http a write that found the request gone is no failure of send-pack's:
    // the response it reads next says what happened.
    if let Err(e) = wrote {
        if !(is_http && e.kind() == std::io::ErrorKind::BrokenPipe) {
            return Err(e.into());
        }
    }

    // Read the response. With `side-band-64k` the whole stream is multiplexed:
    // band 1 carries the report-status pkt-lines, bands 2 and 3 carry everything
    // the server and its hooks wrote, and the closing flush comes only after
    // `post-receive` and `post-update` have run. git forks `sideband_demux`
    // (send-pack.c:284) so the two arrive in parallel and then joins it with
    // `finish_async()` before printing the status block; draining the stream here
    // and parsing the primary band afterwards is the same sequence, because the
    // server writes the entire report before those hooks start and the client has
    // nothing to say in between.
    let report_lines = if use_sideband {
        demultiplex_sideband(repo, &mut reader).map(|primary| pkt_lines(&primary))
    } else {
        read_pkt_lines(&mut reader)
    };
    let report_lines: Vec<String> = match report_lines {
        Ok(lines) => lines,
        // send-pack died under remote-curl before any ref got a status: every command it sent stays
        // `REF_STATUS_NONE`, which nothing after this prints or acts on (transport.c:589-616, :894-934).
        Err(e) => match e.downcast::<HelperEnded>() {
            Ok(HelperEnded(ended)) => {
                return Ok(Outcome {
                    url,
                    statuses,
                    advertised_tips,
                    advertised: advertised_order,
                    unpack: Ok(()),
                    no_refs: false,
                    aborted: None,
                    match_failed: false,
                    helper_ended: Some(ended.helper_died),
                });
            }
            Err(e) => return Err(e),
        },
    };

    // Parse report-status (send-pack.c `receive_status`). The first line is the
    // unpack status; each following `ok`/`ng <ref>` updates that ref's verdict, and
    // under `report-status-v2` an `ok` may be followed by `option` lines describing
    // what the server actually did.
    let unpack;
    let mut remote_status: HashMap<String, RemoteVerdict> = HashMap::new();
    if status_report.is_some() {
        let mut lines = report_lines.into_iter();
        // First pkt-line: "unpack ok" or "unpack <error>".
        match lines.next() {
            Some(text) => {
                let text = text.trim_end();
                unpack = match text.strip_prefix("unpack ") {
                    Some("ok") => Ok(()),
                    Some(err) => Err(err.to_owned()),
                    None => Err(format!("unable to parse remote unpack status: {text}")),
                };
            }
            None => crate::git_fatal!("unexpected flush packet while reading remote unpack status"),
        }
        // `hint`, the ref the `option` lines that follow belong to.
        let mut hint: Option<String> = None;
        let mut new_report = false;
        for text in lines {
            let text = text.trim_end();
            let Some((head, rest)) = text.split_once(' ') else {
                continue;
            };
            if head == "option" {
                // `'option' without a matching 'ok/ng' directive` — git errors and
                // keeps reading, which is what skipping does here.
                let Some(name) = hint.as_ref() else { continue };
                let Some(verdict) = remote_status.get_mut(name) else { continue };
                if verdict.result.is_err() {
                    continue;
                }
                if new_report {
                    verdict.reports.push(PushReport::default());
                    new_report = false;
                }
                let Some(report) = verdict.reports.last_mut() else { continue };
                let (key, val) = rest.split_once(' ').unwrap_or((rest, ""));
                match key {
                    "refname" => report.ref_name = Some(val.to_owned()),
                    "old-oid" => report.old = ObjectId::from_hex(val.as_bytes()).ok(),
                    "new-oid" => report.new = ObjectId::from_hex(val.as_bytes()).ok(),
                    "forced-update" => report.forced_update = true,
                    _ => {}
                }
                continue;
            }
            new_report = false;
            let (name, extra) = rest.split_once(' ').unwrap_or((rest, ""));
            match head {
                "ok" => {
                    hint = Some(name.to_owned());
                    // Every `ok <ref>` opens a fresh report slot: a proc-receive
                    // hook reports one per ref it created, all under the one ref
                    // the client asked for.
                    remote_status
                        .entry(name.to_owned())
                        .or_default()
                        .result = Ok(());
                    new_report = true;
                }
                "ng" => {
                    hint = Some(name.to_owned());
                    let reason = if extra.is_empty() { "failed" } else { extra };
                    remote_status.entry(name.to_owned()).or_default().result =
                        Err(reason.to_owned());
                }
                _ => {}
            }
        }
    } else {
        unpack = Ok(());
    }

    // Fold the server verdicts into the per-ref statuses. With no report-status
    // capability, git optimistically marks everything ok. A ref the server
    // reported through `option refname` produces one status per report, exactly as
    // `print_one_push_report` prints one line per `ref_push_report`.
    for w in &wire {
        // A command that was sent and never answered keeps git's
        // `REF_STATUS_EXPECTING_REPORT`, which is neither an `ng` refusal nor a
        // local one: `print_ref_status('!', "[remote failure]", …, "remote failed
        // to report status")` (transport.c:793-798). Reporting it as
        // `[remote rejected]` claimed the server had said something about the ref
        // when the truth is that the report ended before reaching it.
        let mut missing_report = false;
        let (result, reports) = match remote_status.remove(&w.name) {
            Some(v) => (v.result, v.reports),
            None if status_report.is_none() => (Ok(()), Vec::new()),
            None => {
                missing_report = true;
                (Err("remote failed to report status".into()), Vec::new())
            }
        };
        if reports.is_empty() {
            statuses.push(RefStatus {
                name: w.name.clone(),
                src: w.src.clone(),
                report_name: None,
                old: w.old,
                new: w.new,
                result,
                forced: w.forced,
                up_to_date: false,
                pre_transport: false,
                remote_rejected: !missing_report,
                missing_report,
                hint: None,
            });
            continue;
        }
        for report in reports {
            statuses.push(RefStatus {
                name: w.name.clone(),
                src: w.src.clone(),
                report_name: report.ref_name,
                old: report.old.unwrap_or(w.old),
                new: report.new.unwrap_or(w.new),
                result: result.clone(),
                forced: w.forced || report.forced_update,
                up_to_date: false,
                pre_transport: false,
                remote_rejected: true,
                missing_report: false,
                hint: None,
            });
        }
    }

    remote_refs_order(&mut statuses, &advertised_order, &created);
    Ok(Outcome {
        url,
        statuses,
        advertised_tips,
        advertised: advertised_order,
        unpack,
        no_refs: false,
        aborted: None,
        match_failed: false,
        helper_ended: None,
    })
}

/// One `ref_push_report` (remote.h): what the server says it actually did with a
/// ref, which a `proc-receive` hook can make differ from what the client asked for.
#[derive(Default)]
struct PushReport {
    /// `option refname <name>`.
    ref_name: Option<String>,
    /// `option old-oid <oid>`.
    old: Option<ObjectId>,
    /// `option new-oid <oid>`.
    new: Option<ObjectId>,
    /// `option forced-update`.
    forced_update: bool,
}

/// The server's verdict for one ref plus the `report-status-v2` reports attached
/// to it — `hint->status`/`hint->remote_status` and the `hint->report` chain.
struct RemoteVerdict {
    result: Result<(), String>,
    reports: Vec<PushReport>,
}

impl Default for RemoteVerdict {
    fn default() -> Self {
        RemoteVerdict {
            result: Ok(()),
            reports: Vec::new(),
        }
    }
}

/// Whether `transport_get()` hands `url` to a remote helper rather than to the
/// native transport (transport.c:1209-1290): a `<helper>::<address>` URL, or a
/// `<scheme>://` URL whose scheme is not `file`, `git`, `ssh`, `git+ssh` or
/// `ssh+git`. A push through a helper — smart HTTP is `git-remote-curl` — runs
/// `git send-pack` as that helper's child instead of `git_transport_push()`.
pub(super) fn through_remote_helper(url: &str) -> bool {
    // `is_urlschemechar(first, ch)`: alphanumerics, and `+`, `-`, `.` after the first.
    let scheme_len = url
        .char_indices()
        .take_while(|&(i, c)| c.is_ascii_alphabetic() || (i > 0 && (c.is_ascii_digit() || "+-.".contains(c))))
        .count();
    if url[scheme_len..].starts_with("::") {
        return true;
    }
    // `is_url()` (url.c:20-38): a scheme followed by "://".
    if scheme_len == 0 || !url[scheme_len..].starts_with("://") {
        return false;
    }
    !["file", "git", "ssh", "git+ssh", "ssh+git"].contains(&&url[..scheme_len])
}

/// Ports `get_commons_through_negotiation()` (send-pack.c:402-475): run
/// `git fetch --negotiate-only` against the push URL with one
/// `--negotiation-restrict` per tip being pushed, and read back the commits it
/// prints, one hex id and a newline each. They join the pack's haves.
///
/// `tips` is every `new_oid` of `remote_refs` in its order; the null ones —
/// deletions, and the refs nothing was matched to — name no tip. A configured
/// `remote.<name>.negotiationRestrict` replaces them; `negotiationInclude` adds
/// `--negotiation-include` haves. With neither a tip nor an include, no child runs.
///
/// The information is useful but not mandatory: a child that fails — a protocol
/// v0 server, one without `wait-for-done` — leaves its own messages on stderr,
/// and the push goes on with the advertisement alone after a warning.
fn get_commons_through_negotiation(
    repo: &gix::Repository,
    url: &str,
    opts: &SendOptions,
    tips: &[ObjectId],
) -> Result<Vec<ObjectId>> {
    use std::io::Read;

    let mut args: Vec<String> = vec!["fetch".into(), "--negotiate-only".into()];
    let mut nr_negotiation = 0;
    if !opts.negotiation_restrict.is_empty() {
        args.extend(opts.negotiation_restrict.iter().map(|r| format!("--negotiation-restrict={r}")));
        nr_negotiation = opts.negotiation_restrict.len();
    } else {
        for tip in tips.iter().filter(|id| !id.is_null()) {
            args.push(format!("--negotiation-restrict={tip}"));
            nr_negotiation += 1;
        }
    }
    args.extend(opts.negotiation_include.iter().map(|r| format!("--negotiation-include={r}")));
    nr_negotiation += opts.negotiation_include.len();
    // `args->url`. Through a helper it is the `send-pack` child's destination,
    // which `git-remote-curl` passes as its own `url` after `end_url_with_slash()`
    // (remote-curl.c:1587-1589, :1394) — the address without its `<helper>::`
    // prefix, ending in '/'.
    let mut url = url.to_owned();
    if through_remote_helper(&url) {
        if let Some((_, address)) = url.split_once("::").filter(|(scheme, _)| !scheme.contains('/')) {
            url = address.to_owned();
        }
        if !url.ends_with('/') {
            url.push('/');
        }
    }
    args.push(url);
    if nr_negotiation == 0 {
        return Ok(Vec::new());
    }

    // `child.git_cmd = 1; child.no_stdin = 1; child.out = -1;`: stderr stays the
    // caller's.
    crate::cstdio::before_spawn();
    let child = crate::hosted::git_exe().and_then(|exe| {
        super::maintenance::git_child(repo, exe)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
    });
    let Ok(mut child) = child else {
        crate::git_fatal!("send-pack: unable to fork off fetch subprocess");
    };
    let mut out = child.stdout.take().expect("piped stdout");
    let len = repo.object_hash().len_in_hex() + 1;
    let mut commons = Vec::new();
    loop {
        // `read_in_full(child.out, hex_hash, len)`: as many bytes as arrive, up to `len`.
        let mut hex_hash = vec![0u8; len];
        let mut read_len = 0;
        while read_len < len {
            match out.read(&mut hex_hash[read_len..]) {
                Ok(0) => break,
                Ok(n) => read_len += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if read_len == 0 {
            break;
        }
        if read_len != len {
            crate::git_fatal!("invalid length read {read_len}");
        }
        let oid = match (ObjectId::from_hex(&hex_hash[..len - 1]), hex_hash[len - 1]) {
            (Ok(oid), b'\n') => oid,
            _ => crate::git_fatal!("invalid hash"),
        };
        commons.push(oid);
    }
    drop(out);
    // `finish_command()`: the child's exit, through `wait_or_whine()`.
    let code = match child.wait() {
        Ok(status) => super::fetch::wait_status_code("fetch", status),
        Err(_) => -1,
    };
    if code != 0 {
        // "The information that push negotiation provides is useful but not mandatory."
        eprintln!("warning: push negotiation failed; proceeding anyway with push");
    }
    Ok(commons)
}

/// Read every pkt-line of the response up to the first flush, as text. Ports the
/// `packet_reader_read` loop's `PACKET_READ_NORMAL` handling for the plain
/// (non-multiplexed) stream a server without `side-band-64k` sends.
fn read_pkt_lines(reader: &mut Box<dyn ExtendedBufRead<'_> + Unpin + '_>) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    loop {
        match reader.readline() {
            None => break,
            Some(Ok(Ok(PacketLineRef::Data(data)))) => {
                lines.push(String::from_utf8_lossy(data).into_owned());
            }
            // Flush / delimiter / response-end all terminate the report.
            Some(Ok(Ok(_))) => break,
            Some(Ok(Err(e))) => crate::git_fatal!("malformed packet line from remote: {e}"),
            Some(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(hung_up(&e)),
            Some(Err(e)) => bail!("error reading from remote: {e}"),
        }
    }
    Ok(lines)
}

/// `get_packet_data()`'s `die(_("the remote end hung up unexpectedly"))` (pkt-line.c:364-372): `receive_status()`
/// reads without `PACKET_READ_GENTLE_ON_EOF` (send-pack.c:708-710), so a response that ends early kills send-pack.
///
/// Over http that send-pack is remote-curl's child (`rpc_service()`, remote-curl.c:1094-1167). Its death is its
/// own, and the push goes on in the parent: the error that comes back is [`HelperEnded`]. Anywhere else send-pack
/// runs in the pushing process, and the `die()` ends it.
fn hung_up(err: &std::io::Error) -> anyhow::Error {
    use gix::protocol::transport::client::blocking_io::http::RpcEnded;
    match RpcEnded::find(err) {
        Some(ended) => {
            eprintln!("fatal: the remote end hung up unexpectedly");
            anyhow::Error::new(HelperEnded(ended))
        }
        None => crate::fatal::die("the remote end hung up unexpectedly"),
    }
}

/// send-pack died under remote-curl, which carries on as [`http::RpcEnded`] says.
///
/// [`http::RpcEnded`]: gix::protocol::transport::client::blocking_io::http::RpcEnded
#[derive(Debug)]
struct HelperEnded(gix::protocol::transport::client::blocking_io::http::RpcEnded);

impl std::fmt::Display for HelperEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("send-pack died")
    }
}

impl std::error::Error for HelperEnded {}

/// Split a buffer of pkt-lines into their payloads as text, stopping at the first
/// flush/delim. This is what the demultiplexed band-1 stream is: the server
/// chunks the report across side-band packets with no regard for pkt-line
/// boundaries, so the framing can only be read back once the band is reassembled.
fn pkt_lines(buf: &[u8]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut i = 0;
    while i + 4 <= buf.len() {
        let Ok(hex) = std::str::from_utf8(&buf[i..i + 4]) else { break };
        let Ok(len) = usize::from_str_radix(hex, 16) else { break };
        // 0000/0001/0002 are flush, delim and response-end; all end the report.
        // `receive_status()` reads them through `packet_reader_read()`, which
        // traces each one (pkt-line.c:434-445, :502-505).
        if len < 4 {
            if len < 3 {
                crate::trace::packet_trace(&buf[i..i + 4], false);
            }
            break;
        }
        if i + len > buf.len() {
            break;
        }
        crate::trace::packet_trace(&buf[i + 4..i + len], false);
        lines.push(String::from_utf8_lossy(&buf[i + 4..i + len]).into_owned());
        i += len;
    }
    lines
}

/// `recv_sideband()` (pkt-line.c) driving `demultiplex_sideband()` (sideband.c:301):
/// read the multiplexed response to its closing flush, writing band 2 (progress)
/// and band 3 (error) to stderr as `remote: …` lines and returning the band-1
/// payload, which is the primary stream — here, the `report-status` pkt-lines.
///
/// Reading to that flush is also what keeps the connection alive long enough for
/// the server to finish: `receive-pack` writes it as the very last byte of the
/// session, after `post-receive` and `post-update` have run.
fn demultiplex_sideband(
    repo: &gix::Repository,
    reader: &mut Box<dyn ExtendedBufRead<'_> + Unpin + '_>,
) -> Result<Vec<u8>> {
    let mut sideband = Sideband::new(repo);
    let mut primary: Vec<u8> = Vec::new();
    loop {
        // `sideband_demux()` runs as an async, so its packets are traced as
        // `sideband` (send-pack.c:284, pkt-line.c:20-23).
        match crate::trace::as_async(|| reader.readline()) {
            // EOF without a flush: `PACKET_READ_EOF` — git reports the disconnect
            // and stops.
            None => {
                sideband.finish();
                break;
            }
            Some(Ok(Ok(PacketLineRef::Data(data)))) => match data.split_first() {
                Some((3, text)) => sideband.remote_error(text),
                Some((2, text)) => sideband.progress(text),
                Some((1, payload)) => primary.extend_from_slice(payload),
                // `protocol error: missing sideband designator` / `bad band #n`.
                _ => {
                    sideband.finish();
                    crate::git_fatal!("protocol error: bad side-band packet from remote");
                }
            },
            // The flush that ends the multiplexed stream — `SIDEBAND_FLUSH`.
            Some(Ok(Ok(_))) => {
                sideband.finish();
                break;
            }
            Some(Ok(Err(e))) => {
                sideband.finish();
                crate::git_fatal!("malformed packet line from remote: {e}");
            }
            // `PACKET_READ_EOF`: `demultiplex_sideband()` says so in its own name (sideband.c:325-331), and
            // `receive_status()`, reading what the demultiplexer passed on, dies at the end of it.
            Some(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                sideband.disconnected("send-pack");
                return Err(hung_up(&e));
            }
            Some(Err(e)) => {
                sideband.finish();
                bail!("error reading from remote: {e}");
            }
        }
    }
    Ok(primary)
}

/// The state `demultiplex_sideband()` keeps between packets: the `remote: `
/// prefix and clear-to-eol suffix it picked once from stderr's terminal-ness, the
/// `scratch` buffer holding a line that straddles a packet boundary, and the
/// colors `maybe_colorize_sideband()` paints keywords with.
pub(super) struct Sideband {
    /// `prefix` — `"\033[K" "remote: "` on a real terminal, plain `"remote: "` otherwise.
    prefix: &'static str,
    /// `suffix` — empty on a terminal (the ANSI prefix already clears the line),
    /// `DUMB_SUFFIX`'s eight spaces otherwise.
    suffix: &'static str,
    /// The partial line carried over from the previous packet.
    scratch: String,
    colors: SidebandColors,
}

/// `keywords[]` (sideband.c:23) as resolved SGR sequences, plus whether to use
/// them at all.
struct SidebandColors {
    /// `want_color_stderr(use_sideband_colors())`.
    enabled: bool,
    /// `color.remote.hint`, default yellow.
    hint: String,
    /// `color.remote.warning`, default bold yellow.
    warning: String,
    /// `color.remote.success`, default bold green.
    success: String,
    /// `color.remote.error`, default bold red.
    error: String,
}

impl SidebandColors {
    /// `use_sideband_colors()` (sideband.c:110): `color.remote`, falling back to
    /// `color.ui` and then to `auto`, with `auto` decided by stderr. Note this is
    /// the one diagnostics slot that DOES consult `color.ui`.
    fn resolve(repo: &gix::Repository) -> Self {
        let snapshot = repo.config_snapshot();
        let raw = snapshot
            .string("color.remote")
            .or_else(|| snapshot.string("color.ui"))
            .map(|v| v.to_string());
        let enabled = match raw.as_deref() {
            Some(v) if v.eq_ignore_ascii_case("always") => true,
            Some(v) if v.eq_ignore_ascii_case("never") => false,
            // Everything else runs through `git_config_bool`: true means `auto`,
            // false means off. An unset key is `auto` too.
            Some(v) if !boolean_value(v) => false,
            _ => std::io::stderr().is_terminal() && !terminal_is_dumb(),
        };
        let slot = |key: &str, default_spec: &str| {
            super::color::slot(&snapshot, &format!("color.remote.{key}"), default_spec)
        };
        SidebandColors {
            enabled,
            hint: slot("hint", "yellow"),
            warning: slot("warning", "bold yellow"),
            success: slot("success", "bold green"),
            error: slot("error", "bold red"),
        }
    }

    /// The keyword table in git's order, which is also the order it matches in.
    fn keywords(&self) -> [(&'static str, &str); 4] {
        [
            ("hint", self.hint.as_str()),
            ("warning", self.warning.as_str()),
            ("success", self.success.as_str()),
            ("error", self.error.as_str()),
        ]
    }
}

/// git's `git_config_bool` for a non-`always`/`never` color value.
fn boolean_value(v: &str) -> bool {
    if v.is_empty() {
        return false;
    }
    for t in ["true", "yes", "on", "auto"] {
        if v.eq_ignore_ascii_case(t) {
            return true;
        }
    }
    for f in ["false", "no", "off"] {
        if v.eq_ignore_ascii_case(f) {
            return false;
        }
    }
    v.parse::<i64>().map(|n| n != 0).unwrap_or(false)
}

/// git's `is_terminal_dumb`.
fn terminal_is_dumb() -> bool {
    match std::env::var("TERM") {
        Ok(term) => term == "dumb",
        Err(_) => true,
    }
}

impl Sideband {
    /// [`Sideband::new`] with no repository to read `color.remote` from, which
    /// is `git archive --remote` run outside one. The prefix and the clear-to-eol
    /// suffix are unchanged; only the keyword colouring is off.
    pub(super) fn plain() -> Self {
        Sideband {
            prefix: match std::io::stderr().is_terminal() && !terminal_is_dumb() {
                true => "\x1b[Kremote: ",
                false => "remote: ",
            },
            suffix: match std::io::stderr().is_terminal() && !terminal_is_dumb() {
                true => "",
                false => "        ",
            },
            scratch: String::new(),
            colors: SidebandColors {
                enabled: false,
                hint: String::new(),
                warning: String::new(),
                success: String::new(),
                error: String::new(),
            },
        }
    }

    pub(super) fn new(repo: &gix::Repository) -> Self {
        // `if (isatty(2) && !is_terminal_dumb())` — decided once per process in git,
        // and once per demultiplexed stream here.
        let tty = std::io::stderr().is_terminal() && !terminal_is_dumb();
        Sideband {
            prefix: if tty { "\x1b[Kremote: " } else { "remote: " },
            suffix: if tty { "" } else { "        " },
            scratch: String::new(),
            colors: SidebandColors::resolve(repo),
        }
    }

    /// `case 3:` — a remote error. git prints the whole packet as one `remote: `
    /// line; there is no line splitting on this band.
    pub(super) fn remote_error(&mut self, text: &[u8]) {
        let text = up_to_nul(text);
        if !self.scratch.is_empty() {
            self.scratch.push('\n');
        }
        self.scratch.push_str(self.prefix);
        let text = String::from_utf8_lossy(text);
        let colored = self.colorize(text.trim_end_matches(['\n', '\r']));
        self.scratch.push_str(&colored);
        self.flush_scratch(true);
    }

    /// `case 2:` — progress text. Split on `\n`/`\r`, prefix each complete line,
    /// append the clear-to-eol suffix to the nonempty ones, and write it out as
    /// soon as it is complete so a hook's output appears while it is still running.
    /// A trailing partial line stays in `scratch` for the next packet.
    pub(super) fn progress(&mut self, text: &[u8]) {
        let text = up_to_nul(text);
        let text = String::from_utf8_lossy(text);
        let mut rest = text.as_ref();
        while let Some(at) = rest.find(['\n', '\r']) {
            let (line, tail) = rest.split_at(at);
            let brk = tail.as_bytes()[0] as char;
            rest = &tail[1..];

            // A packet boundary in the middle of a line leaves `scratch` nonempty;
            // a leading break then needs the clear-to-eol to wipe what is already
            // on that terminal line.
            if !self.scratch.is_empty() && line.is_empty() {
                self.scratch.push_str(self.suffix);
            }
            if self.scratch.is_empty() {
                self.scratch.push_str(self.prefix);
            }
            // An empty line keeps no suffix: a lone `\n` after a run of `\r`
            // progress updates must not wipe the final status it just drew.
            if !line.is_empty() {
                let colored = self.colorize(line);
                self.scratch.push_str(&colored);
                self.scratch.push_str(self.suffix);
            }
            self.scratch.push(brk);
            self.flush_scratch(false);
        }
        if !rest.is_empty() {
            if self.scratch.is_empty() {
                self.scratch.push_str(self.prefix);
            }
            let colored = self.colorize(rest);
            self.scratch.push_str(&colored);
        }
    }

    /// `PACKET_READ_EOF` in `demultiplex_sideband()` (sideband.c:325-331), which names the reader `me`, as
    /// `recv_sideband("send-pack", ...)` does (send-pack.c:251-259), then the `cleanup:` tail.
    pub(super) fn disconnected(&mut self, me: &str) {
        if !self.scratch.is_empty() {
            self.scratch.push('\n');
        }
        self.scratch.push_str(me);
        self.scratch.push_str(": unexpected disconnect while reading sideband packet");
        self.finish();
    }

    /// The `cleanup:` tail of `demultiplex_sideband()`: whatever is still buffered
    /// gets a newline and goes out.
    pub(super) fn finish(&mut self) {
        if !self.scratch.is_empty() {
            self.scratch.push('\n');
            self.flush_scratch(false);
        }
    }

    /// `write_in_full(2, …)` — one write per line so the output interleaves
    /// atomically with anything else writing to the same stderr.
    fn flush_scratch(&mut self, add_newline: bool) {
        if add_newline {
            self.scratch.push('\n');
        }
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(self.scratch.as_bytes());
        let _ = err.flush();
        self.scratch.clear();
    }

    /// `maybe_colorize_sideband()` (sideband.c:254): with color off, sanitize and
    /// return; otherwise pass leading whitespace through, paint the first keyword
    /// if the line starts with one, and sanitize the rest.
    fn colorize(&self, line: &str) -> String {
        if !self.colors.enabled {
            return sanitize_control_characters(line);
        }
        let mut out = String::new();
        let ws = line.len() - line.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']).len();
        out.push_str(&line[..ws]);
        let mut rest = &line[ws..];
        for (keyword, color) in self.colors.keywords() {
            if rest.len() < keyword.len() {
                continue;
            }
            let (head, tail) = rest.split_at(keyword.len());
            // Matched case-insensitively so servers using any spelling are colored,
            // but only as a whole word — "successful" stays unpainted.
            if head.eq_ignore_ascii_case(keyword)
                && !tail.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            {
                out.push_str(color);
                out.push_str(head);
                out.push_str("\x1b[m");
                rest = tail;
                break;
            }
        }
        out.push_str(&sanitize_control_characters(rest));
        out
    }
}

/// The packet as the C string `demultiplex_sideband()` reads it: `buf[len] = '\0'` and then `strpbrk()`,
/// `strlen()` and `strbuf_add_sanitized()`'s `for (; n && *src; ...)` all stop at the first NUL
/// (sideband.c:234, :350, :373-416), so nothing after one is shown.
fn up_to_nul(text: &[u8]) -> &[u8] {
    text.split(|b| *b == 0).next().unwrap_or_default()
}

/// `strbuf_add_sanitized()` (sideband.c:220) at its default
/// `sideband.allowControlCharacters` setting, which permits ANSI *color*
/// sequences and renders every other control character as `^X`. A server that
/// echoes attacker-controlled text must not be able to drive the pusher's
/// terminal.
fn sanitize_control_characters(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !b.is_ascii_control() || b == b'\t' || b == b'\n' {
            // Multi-byte UTF-8 continues here too: only ASCII controls are escaped.
            let ch_len = utf8_len(b);
            match std::str::from_utf8(&bytes[i..(i + ch_len).min(bytes.len())]) {
                Ok(text) => out.push_str(text),
                Err(_) => out.push(char::REPLACEMENT_CHARACTER),
            }
            i += ch_len;
            continue;
        }
        if let Some(len) = ansi_color_sequence_len(&bytes[i..]) {
            out.push_str(&src[i..i + len]);
            i += len;
            continue;
        }
        out.push('^');
        out.push(if b == 0x7f { '?' } else { (0x40 + b) as char });
        i += 1;
    }
    out
}

/// The byte length of the UTF-8 character starting with `b`.
fn utf8_len(b: u8) -> usize {
    match b {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

/// `handle_ansi_sequence()` (sideband.c:157-223, v2.56.0) for the default
/// `ALLOW_ANSI_COLOR_SEQUENCES`: `ESC [ [<n> [; <n>]*] m` and nothing else, where
/// each `<n>` may itself be colon-separated decimals (`38:5:196`, the 256-color
/// and true-color forms), which 2.56 stopped escaping.
/// Returns the sequence's length including the terminating `m`.
fn ansi_color_sequence_len(src: &[u8]) -> Option<usize> {
    if src.len() < 3 || src[0] != 0x1b || src[1] != b'[' {
        return None;
    }
    for (i, b) in src.iter().enumerate().skip(2) {
        if *b == b'm' {
            return Some(i + 1);
        }
        if !b.is_ascii_digit() && *b != b':' && *b != b';' {
            return None;
        }
    }
    None
}

/// `is_reachable_in_reflog()` (remote.c:2752) — whether this checkout has ever
/// seen `remote_tip`, the value the remote currently advertises for the ref
/// being pushed.
///
/// Walks `local`'s reflog newest-first. An entry whose new value *is* the tip
/// settles it. Otherwise every commit passed on the way is collected, and the
/// walk stops once entries are older than the newest entry of `tracking`'s own
/// reflog — nothing recorded before the tracking ref last moved can explain the
/// tip. Finally the tip is accepted if it is an ancestor of any collected
/// commit, which covers the tip having been merged in rather than checked out.
///
/// git batches that last test eight commits at a time purely to bound
/// `repo_in_merge_bases_many`'s working set; `merge_bases_many` here takes the
/// whole array, so the batching has nothing to do.
/// `refname_match()` (refs.c:623-634): does `full_name` match the abbreviated
/// `pattern` under one of `ref_rev_parse_rules`?
///
/// ```c
/// static const char *ref_rev_parse_rules[] = {
///         "%.*s",
///         "refs/%.*s",
///         "refs/tags/%.*s",
///         "refs/heads/%.*s",
///         "refs/remotes/%.*s",
///         "refs/remotes/%.*s/HEAD",
///         NULL
/// };
/// ```
///
/// (refs.c:604-611.) A name already spelled in full matches through the first
/// rule, so this is not a "short names only" test.
fn refname_match(pattern: &str, full_name: &str) -> bool {
    [
        String::from(pattern),
        format!("refs/{pattern}"),
        format!("refs/tags/{pattern}"),
        format!("refs/heads/{pattern}"),
        format!("refs/remotes/{pattern}"),
        format!("refs/remotes/{pattern}/HEAD"),
    ]
    .iter()
    .any(|candidate| candidate == full_name)
}

/// git's `struct push_cas_option` — the parsed state of `--force-with-lease`.
///
/// git holds an array of entries plus the catch-all flag; every caller so far
/// passes the option at most once, so the array is collapsed to its single
/// entry. The distinction the two variants keep is the one `apply_cas()`
/// actually branches on.
///
/// The option not having been given at all (`is_empty_cas()`) is the caller's
/// own `Option<Cas>`: git skips `apply_push_cas()` entirely in that case.
pub(super) enum Cas {
    /// `--force-with-lease` with no value: `cas->use_tracking_for_rest = 1`,
    /// which leases *every* ref against its remote-tracking ref.
    TrackingForRest,
    /// `--force-with-lease=<refname>[:<expect>]`: one entry.
    Entry { refname: String, expect: CasExpect },
}

/// What one `--force-with-lease` entry expects the remote ref to hold —
/// `parse_push_cas_option()`'s three arms (remote.c:2650-2658).
pub(super) enum CasExpect {
    /// `<refname>` with no colon: `entry->use_tracking = 1`, so the expected
    /// value is read from the remote-tracking ref at push time.
    Tracking,
    /// `<refname>:` with nothing after the colon:
    /// `oidclr(&entry->expect, …)` — the lease is that the ref does not exist.
    Absent,
    /// `<refname>:<expect>`, resolved by `repo_get_oid()`.
    Value(ObjectId),
}

/// `parse_push_cas_option()` (remote.c:2632-2660):
///
/// ```c
/// if (!arg) {
///         /* just "--<option>" */
///         cas->use_tracking_for_rest = 1;
///         return 0;
/// }
/// colon = strchrnul(arg, ':');
/// entry = add_cas_entry(cas, arg, colon - arg);
/// if (!*colon)
///         entry->use_tracking = 1;
/// else if (!colon[1])
///         oidclr(&entry->expect, the_repository->hash_algo);
/// else if (repo_get_oid(the_repository, colon + 1, &entry->expect))
///         return error(_("cannot parse expected object name '%s'"), colon + 1);
/// ```
///
/// `repo_get_oid()` is deliberately *not* an existence check for a full-length
/// object name: `get_oid_basic()` accepts any `hexsz`-digit hex as written. The
/// value leased is the remote's tip, and a checkout that has never fetched it
/// cannot resolve it — measured against git 2.55.0, a 40-digit hex naming no
/// object is accepted while a 39-digit one is rejected.
pub(super) fn parse_cas(repo: &gix::Repository, arg: Option<&str>) -> Result<Cas> {
    let Some(arg) = arg else {
        return Ok(Cas::TrackingForRest);
    };
    let (refname, expect) = match arg.split_once(':') {
        None => (arg, CasExpect::Tracking),
        Some((r, "")) => (r, CasExpect::Absent),
        Some((r, e)) => (r, CasExpect::Value(resolve_expect(repo, e)?)),
    };
    Ok(Cas::Entry { refname: refname.to_owned(), expect })
}

/// `repo_get_oid()` as `parse_push_cas_option()` uses it: a full-length hex
/// object name as written, or any revision this repository can resolve.
fn resolve_expect(repo: &gix::Repository, spec: &str) -> Result<ObjectId> {
    if let Ok(id) = ObjectId::from_hex(spec.as_bytes()) {
        return Ok(id);
    }
    repo.rev_parse_single(spec)
        .map(|id| id.detach())
        .map_err(|_| anyhow::anyhow!("cannot parse expected object name '{spec}'"))
}

/// `apply_cas()` (remote.c:2818-2852) for one ref: the expected old value the
/// lease imposes, and the remote-tracking ref `--force-if-includes` would then
/// have to prove this checkout has seen.
///
/// ```c
/// for (i = 0; i < cas->nr; i++) {
///         struct push_cas *entry = &cas->entry[i];
///         if (!refname_match(entry->refname, ref->name))
///                 continue;
///         ref->expect_old_sha1 = 1;
///         if (!entry->use_tracking)
///                 oidcpy(&ref->old_oid_expect, &entry->expect);
///         else if (remote_tracking(remote, ref->name, &ref->old_oid_expect, &ref->tracking_ref))
///                 oidclr(&ref->old_oid_expect, the_repository->hash_algo);
///         else
///                 ref->check_reachable = cas->use_force_if_includes;
///         return;
/// }
/// if (!cas->use_tracking_for_rest)
///         return;
/// ```
///
/// A tracking ref that cannot be read leaves the expected value at the null oid,
/// i.e. the lease becomes "the remote must not have this ref at all" — and, per
/// the `else` above, leaves `check_reachable` off.
///
/// `remote` is optional because `cmd_send_pack` only resolves one for
/// `--remote=<name>` and passes NULL otherwise (send-pack.c:158, :314). git
/// dereferences it unconditionally in `remote_tracking()` (`remote->fetch`,
/// remote.c:2684) and segfaults; "no tracking ref" is the behaviour that read
/// would have produced for a remote with no fetch refspec.
pub(super) fn apply_cas(
    repo: &gix::Repository,
    remote: Option<&gix::Remote<'_>>,
    cas: &Cas,
    ref_name: &str,
    force_if_includes: bool,
) -> (Option<ObjectId>, Option<String>) {
    let use_tracking = match cas {
        Cas::Entry { refname, expect } => {
            if !refname_match(refname, ref_name) {
                return (None, None);
            }
            match expect {
                CasExpect::Value(id) => return (Some(*id), None),
                CasExpect::Absent => return (Some(ObjectId::null(repo.object_hash())), None),
                CasExpect::Tracking => true,
            }
        }
        Cas::TrackingForRest => true,
    };
    debug_assert!(use_tracking);

    let tracking = remote.and_then(|remote| tracking_ref_for(remote, ref_name));
    let tip = tracking
        .as_deref()
        .and_then(|name| repo.find_reference(name).ok())
        .and_then(|r| r.try_id().map(|id| id.detach()));
    match (tracking, tip) {
        (Some(name), Some(tip)) => (Some(tip), force_if_includes.then_some(name)),
        _ => (Some(ObjectId::null(repo.object_hash())), None),
    }
}

/// `remote_tracking()` (remote.c:2679-2694) reduced to naming the ref:
/// `apply_refspecs(&remote->fetch, refname)`, the local ref a fetch from this
/// remote would write `refname` to.
fn tracking_ref_for(remote: &gix::Remote<'_>, pushed: &str) -> Option<String> {
    for spec in remote.refspecs(Direction::Fetch) {
        let spec = spec.to_ref();
        let (Some(src), Some(dst)) = (spec.source(), spec.destination()) else {
            continue;
        };
        let (Ok(src), Ok(dst)) = (std::str::from_utf8(src), std::str::from_utf8(dst)) else {
            continue;
        };
        match (src.strip_suffix('*'), dst.strip_suffix('*')) {
            (Some(src_pre), Some(dst_pre)) => {
                if let Some(rest) = pushed.strip_prefix(src_pre) {
                    return Some(format!("{dst_pre}{rest}"));
                }
            }
            _ if src == pushed => return Some(dst.to_owned()),
            _ => {}
        }
    }
    None
}

/// The destination half of `match_explicit()` (remote.c:1302-1331), for the two
/// requests whose destination the porcelain could not place without the
/// advertisement: an explicit deletion, and an explicit `<src>:<dst>` with an
/// unqualified `<dst>`. Every other request keeps the name it already carries.
///
/// ```c
/// switch (count_refspec_match(dst_value, dst, &matched_dst)) {
/// case 1:
///         break;
/// case 0:
///         if (starts_with(dst_value, "refs/")) {
///                 matched_dst = make_linked_ref(dst_value, dst_tail);
///         } else if (is_null_oid(&matched_src->new_oid)) {
///                 error(_("unable to delete '%s': remote ref does not exist"),
///                       dst_value);
///         } else if ((dst_guess = guess_ref(dst_value, matched_src))) {
///                 matched_dst = make_linked_ref(dst_guess, dst_tail);
///                 free(dst_guess);
///         } else {
///                 show_push_unqualified_ref_name_error(dst_value,
///                                                      matched_src->name);
///         }
///         break;
/// default:
///         matched_dst = NULL;
///         error(_("dst refspec %s matches more than one"),
///               dst_value);
///         break;
/// }
/// ```
///
/// `count_refspec_match()` runs over the *advertised* refs, so `main:side` lands
/// on whatever `side` the remote has, a tag included, and only a name the remote
/// lacks is guessed from the source. The unadvertised deletion is left to the
/// caller, which reports it with the same `pre_transport` shape. The `Err` is the
/// `error()` text and, when `advice.pushUnqualifiedRefName` allows it, the
/// `advise()` block that follows it.
fn match_explicit_dst(
    repo: &gix::Repository,
    req: &Request,
    advertised: &[String],
) -> std::result::Result<String, (String, Option<String>)> {
    let (dst, src_name) = match &req.unqualified_dst {
        Some(u) => (u.dst.as_str(), Some(u.src_name.as_str())),
        // The porcelain has already applied its `refs/heads/` fallback, so the name
        // the user wrote is what is left after stripping it back off —
        // `explicit_delete` is set only for a destination that was not
        // `refs/`-qualified.
        None if req.explicit_delete => {
            (req.name.strip_prefix("refs/heads/").unwrap_or(&req.name), None)
        }
        None => return Ok(req.name.clone()),
    };
    match crate::refname::count_refspec_match(dst, advertised) {
        (1, Some(matched)) => Ok(matched.clone()),
        (0, _) => match src_name {
            None => Ok(req.name.clone()),
            Some(src_name) => guess_ref(repo, dst, src_name)
                .ok_or_else(|| show_push_unqualified_ref_name_error(repo, dst, src_name, req.new)),
        },
        _ => Err((format!("dst refspec {dst} matches more than one"), None)),
    }
}

/// `guess_ref()` (remote.c:1158-1179): the namespace of the ref the source
/// resolves to, put in front of the destination as written.
///
/// ```c
/// const char *r = refs_resolve_ref_unsafe(get_main_ref_store(the_repository),
///                                         peer->name,
///                                         RESOLVE_REF_READING,
///                                         NULL, NULL);
/// if (!r)
///         return NULL;
///
/// if (starts_with(r, "refs/heads/")) {
///         strbuf_addstr(&buf, "refs/heads/");
/// } else if (starts_with(r, "refs/tags/")) {
///         strbuf_addstr(&buf, "refs/tags/");
/// } else {
///         return NULL;
/// }
/// ```
///
/// `peer->name` is resolved through symrefs, so `HEAD:<dst>` on a branch is a
/// branch; a detached `HEAD`, a remote-tracking ref and an object name such as
/// `main~1` resolve to nothing under either prefix.
fn guess_ref(repo: &gix::Repository, name: &str, peer: &str) -> Option<String> {
    use gix::bstr::ByteSlice;
    let mut reference = repo.find_reference(peer).ok()?;
    // `refs_resolve_ref_unsafe()` gives up past `SYMREF_MAXDEPTH` (5) levels.
    for _ in 0..5 {
        let next = match reference.target() {
            gix::refs::TargetRef::Symbolic(next) => next.as_bstr().to_str().ok()?.to_owned(),
            gix::refs::TargetRef::Object(_) => break,
        };
        reference = repo.find_reference(next.as_str()).ok()?;
    }
    if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) {
        return None;
    }
    let resolved = reference.name().as_bstr().to_str().ok()?;
    ["refs/heads/", "refs/tags/"]
        .into_iter()
        .find(|prefix| resolved.starts_with(prefix))
        .map(|prefix| format!("{prefix}{name}"))
}

/// `show_push_unqualified_ref_name_error()` (remote.c:1206-1266): the `error()`,
/// and the `advise()` that names the refspec it should have been, chosen by the
/// type of the object `repo_get_oid(matched_src_name)` reads, which is the
/// object the request pushes.
fn show_push_unqualified_ref_name_error(
    repo: &gix::Repository,
    dst_value: &str,
    matched_src_name: &str,
    oid: ObjectId,
) -> (String, Option<String>) {
    let error = format!(
        "The destination you provided is not a full refname (i.e.,\n\
         starting with \"refs/\"). We tried to guess what you meant by:\n\
         \n\
         - Looking for a ref that matches '{dst_value}' on the remote side.\n\
         - Checking if the <src> being pushed ('{matched_src_name}')\n  \
         is a ref in \"refs/{{heads,tags}}/\". If so we add a corresponding\n  \
         refs/{{heads,tags}}/ prefix on the remote side.\n\
         \n\
         Neither worked, so we gave up. You must fully qualify the ref."
    );
    // `if (!advice_enabled(ADVICE_PUSH_UNQUALIFIED_REF_NAME)) return;`
    if !crate::advice::Advice::PushUnqualifiedRefName.enabled_in(repo) {
        return (error, None);
    }
    use gix::object::Kind;
    let hint = match repo.find_header(oid).ok().map(|h| h.kind()) {
        Some(Kind::Commit) => format!(
            "The <src> part of the refspec is a commit object.\n\
             Did you mean to create a new branch by pushing to\n\
             '{matched_src_name}:refs/heads/{dst_value}'?"
        ),
        Some(Kind::Tag) => format!(
            "The <src> part of the refspec is a tag object.\n\
             Did you mean to create a new tag by pushing to\n\
             '{matched_src_name}:refs/tags/{dst_value}'?"
        ),
        Some(Kind::Tree) => format!(
            "The <src> part of the refspec is a tree object.\n\
             Did you mean to tag a new tree by pushing to\n\
             '{matched_src_name}:refs/tags/{dst_value}'?"
        ),
        Some(Kind::Blob) => format!(
            "The <src> part of the refspec is a blob object.\n\
             Did you mean to tag a new blob by pushing to\n\
             '{matched_src_name}:refs/tags/{dst_value}'?"
        ),
        None => format!(
            "The <src> part of the refspec ('{matched_src_name}') \
             is an object ID that doesn't exist.\n"
        ),
    };
    (error, Some(hint))
}

fn is_reachable_in_reflog(
    repo: &gix::Repository,
    local: &str,
    tracking: &str,
    remote_tip: ObjectId,
) -> bool {
    // `lookup_commit_reference`: a tip that is not a commit we have is never
    // reachable.
    let Some(tip) = repo
        .find_object(remote_tip)
        .ok()
        .and_then(|o| o.peel_to_kind(gix::objs::Kind::Commit).ok())
        .map(|c| c.id)
    else {
        return false;
    };

    // `peek_reflog`: the timestamp of the newest entry of the tracking ref's
    // reflog, or the beginning of time when it has none.
    let newest_entry_time = |name: &str| -> i64 {
        let Ok(mut reference) = repo.find_reference(name) else { return 0 };
        let mut platform = reference.log_iter();
        let Ok(Some(mut iter)) = platform.rev() else { return 0 };
        match iter.next() {
            Some(Ok(line)) => line.signature.time.seconds,
            _ => 0,
        }
    };
    let cutoff = newest_entry_time(tracking);

    // `check_and_collect_until` over the local ref's reflog.
    let Ok(mut reference) = repo.find_reference(local) else { return false };
    let mut platform = reference.log_iter();
    let Ok(Some(iter)) = platform.rev() else { return false };
    let mut seen: Vec<ObjectId> = Vec::new();
    for line in iter {
        let Ok(line) = line else { break };
        if line.new_oid == tip {
            return true;
        }
        if let Some(commit) = repo
            .find_object(line.new_oid)
            .ok()
            .and_then(|o| o.peel_to_kind(gix::objs::Kind::Commit).ok())
        {
            seen.push(commit.id);
        }
        if line.signature.time.seconds < cutoff {
            break;
        }
    }

    if seen.is_empty() {
        return false;
    }
    repo.merge_bases_many(tip, &seen)
        .map(|bases| bases.iter().any(|base| base.detach() == tip))
        .unwrap_or(false)
}

/// Whether `new` is a descendant of `old` (a fast-forward). `None` when `old` is
/// not present locally, so descendancy cannot be decided — git treats that as
/// "fetch first".
/// `lookup_commit_reference_gently(oid, 1)`: whether the object is a commit, or a
/// tag chain ending at one. Anything else (a tree, a blob, a missing object) is
/// what makes an update need `--force`.
fn peels_to_commit(repo: &gix::Repository, id: ObjectId) -> bool {
    repo.find_object(id)
        .ok()
        .is_some_and(|o| o.peel_to_kind(gix::objs::Kind::Commit).is_ok())
}

fn is_fast_forward(repo: &gix::Repository, old: ObjectId, new: ObjectId) -> Option<bool> {
    if repo.find_object(old).is_err() {
        return None;
    }
    // `ref_newer()` asks its question of `deref_tag()` of either side
    // (commit-reach.c:786-808), so a tag pushed over the commit it points at
    // fast-forwards it.
    let peel = |id: ObjectId| {
        repo.find_object(id)
            .ok()
            .and_then(|o| o.peel_to_kind(gix::objs::Kind::Commit).ok())
            .map(|c| c.id)
    };
    let (Some(old), Some(new)) = (peel(old), peel(new)) else {
        return Some(false);
    };
    // `new` fast-forwards `old` iff `old` is an ancestor of `new`, i.e. the
    // merge base of the two is `old`.
    match repo.merge_base(new, old) {
        Ok(base) => Some(base.detach() == old),
        Err(_) => None,
    }
}

/// The objects to pack: reachable from `wants` but not from `haves` — git's
/// `pack-objects --revs <wants> --not <haves>`. Computed as the set difference of
/// the two reachability closures (correct, though not bitmap-optimized). Shared with
/// `upload-pack`, whose server side needs the same closure for a negotiated fetch.
///
/// The want side is enumerated by
/// [`super::pack_objects::traverse_commit_list`] rather than by a set walk, for
/// the same reason git's caller runs `pack-objects --revs`: that is the order
/// `to_pack.objects` ends up in, and it is what `compute_write_order()` then
/// works from. A `HashSet` here made the resulting pack bytes differ from run to
/// run — `git bundle create` produced a different file five times out of five
/// where stock produced the same one every time — because iteration order is
/// unspecified and the pack writer honours the order it is handed.
pub(crate) fn objects_to_send(repo: &gix::Repository, wants: &[ObjectId], haves: &[ObjectId]) -> Vec<ObjectId> {
    let mut want_closure = super::pack_objects::traverse_commit_list(repo, wants.to_vec());
    if haves.is_empty() {
        return want_closure;
    }
    let have_closure = reachable_objects(repo, haves);
    want_closure.retain(|id| !have_closure.contains(id));
    want_closure
}

/// Every object reachable from `tips` (commits, their trees, and blobs). The
/// commit ancestry is walked with `rev_walk` first — `ObjectExpansion::TreeContents`
/// only expands a commit's own tree, not its parents — then every reached commit
/// is expanded. Tips absent from the local odb are dropped, matching git's
/// `feed_object` tolerance.
fn reachable_objects(repo: &gix::Repository, tips: &[ObjectId]) -> HashSet<ObjectId> {
    let tips: Vec<ObjectId> = tips
        .iter()
        .filter(|id| repo.find_object(**id).is_ok())
        .copied()
        .collect();
    if tips.is_empty() {
        return HashSet::new();
    }

    // `handle_commit()` (revision.c) peels an UNINTERESTING tag and marks what it
    // names, one level at a time: a commit joins the ancestry walk, a tree or
    // blob is marked itself. A tag tip handed to the walk as it stands named
    // no commit, so the walk failed and the commit's whole history counted as
    // missing from the remote — `pack-objects --revs` fed `--not <tag>` sent it.
    let mut commits: Vec<ObjectId> = Vec::new();
    let mut roots: Vec<ObjectId> = Vec::new();
    for &tip in &tips {
        let mut id = tip;
        for _ in 0..16 {
            roots.push(id);
            let Ok(object) = repo.find_object(id) else { break };
            match object.kind {
                gix::object::Kind::Tag => match object.into_tag().decode().map(|tag| tag.target()) {
                    Ok(target) => id = target,
                    Err(_) => break,
                },
                gix::object::Kind::Commit => {
                    commits.push(id);
                    break;
                }
                _ => break,
            }
        }
    }
    // Walk the commit ancestry; fall back to the bare commits if the walk fails.
    match repo.rev_walk(commits.iter().copied()).all() {
        Ok(walk) => roots.extend(walk.filter_map(|info| info.ok().map(|info| info.id))),
        Err(_) => roots.extend(commits.iter().copied()),
    }
    expand_roots(repo, &roots)
}

/// Every object an explicit root list names — the roots themselves, their trees
/// and their blobs — with no ancestry walk of its own. [`reachable_objects`] uses
/// it after walking, and the shallow server path uses it directly, because there
/// the commit set is a boundary computation's output rather than everything
/// reachable from the tips.
pub(crate) fn expand_roots(repo: &gix::Repository, roots: &[ObjectId]) -> HashSet<ObjectId> {
    expand_roots_ordered(repo, roots).into_iter().collect()
}

/// [`expand_roots`] with the counter's own output order kept.
///
/// The counter walks `roots` in the order it is handed them and appends each
/// tree's contents as it reaches them, so its `Vec` is a function of the input
/// alone. Collapsing that into a `HashSet` throws the order away, and the pack
/// writer honours the order it is handed — which is why a caller that packs the
/// result must use this and not [`expand_roots`]. The same defect on the
/// non-shallow path (see [`objects_to_send`]) made `git bundle create` produce a
/// different file on five runs out of five where stock produced one.
///
/// Membership tests have no such requirement, so the `have` side of a difference
/// keeps the hashed form.
pub(crate) fn expand_roots_ordered(repo: &gix::Repository, roots: &[ObjectId]) -> Vec<ObjectId> {
    if roots.is_empty() {
        return Vec::new();
    }
    let mut input = roots
        .iter()
        .copied()
        .map(Ok::<_, Box<dyn std::error::Error + Send + Sync + 'static>>);
    match pack::data::output::count::objects_unthreaded(
        &*repo.objects,
        &mut input,
        &gix::progress::Discard,
        &std::sync::atomic::AtomicBool::new(false),
        pack::data::output::count::objects::ObjectExpansion::TreeContents,
    ) {
        Ok((counts, _)) => {
            let mut seen = HashSet::with_capacity(counts.len());
            counts.into_iter().map(|c| c.id).filter(|id| seen.insert(*id)).collect()
        }
        // A corrupt object aborts the counter; fall back to the walked roots so a
        // pack is still produced rather than failing the push.
        Err(_) => {
            let mut seen = HashSet::with_capacity(roots.len());
            roots.iter().copied().filter(|id| seen.insert(*id)).collect()
        }
    }
}


#[cfg(test)]
mod sideband_tests {
    use super::*;

    /// git's default keyword table, so a test does not need a repository to read
    /// `color.remote.*` from.
    fn colors(enabled: bool) -> SidebandColors {
        SidebandColors {
            enabled,
            hint: "\x1b[33m".into(),
            warning: "\x1b[1;33m".into(),
            success: "\x1b[1;32m".into(),
            error: "\x1b[1;31m".into(),
        }
    }

    fn sideband(enabled: bool) -> Sideband {
        Sideband {
            prefix: "remote: ",
            suffix: "        ",
            scratch: String::new(),
            colors: colors(enabled),
        }
    }

    /// The band-1 stream is a pkt-line stream that the server chunked at
    /// side-band packet boundaries, so its framing can only be read once the band
    /// is reassembled — splitting the side-band packets themselves would lose the
    /// report whenever it crossed a boundary.
    #[test]
    fn primary_band_is_reframed_as_pkt_lines_and_stops_at_the_flush() {
        let buf = b"000eunpack ok\n0017ok refs/heads/main\n0000001bng refs/heads/x reason\n";
        assert_eq!(
            pkt_lines(buf),
            vec!["unpack ok\n".to_string(), "ok refs/heads/main\n".to_string()],
            "the flush ends the report; anything after it is not part of it"
        );
        // A truncated final packet is dropped rather than half-parsed.
        assert_eq!(pkt_lines(b"000eunpack ok\n0017ok refs/he"), vec!["unpack ok\n".to_string()]);
        assert!(pkt_lines(b"0000").is_empty());
    }

    /// `maybe_colorize_sideband` paints only a leading keyword, only as a whole
    /// word, and only after any leading whitespace — a server that says
    /// "successful" must not come out red.
    #[test]
    fn only_a_whole_leading_keyword_is_colored() {
        let sb = sideband(true);
        assert_eq!(sb.colorize("warning: x"), "\x1b[1;33mwarning\x1b[m: x");
        assert_eq!(sb.colorize("ERROR: x"), "\x1b[1;31mERROR\x1b[m: x", "matched case-insensitively");
        assert_eq!(sb.colorize("  hint: x"), "  \x1b[33mhint\x1b[m: x", "leading space is not painted");
        assert_eq!(sb.colorize("successful: x"), "successful: x", "only whole words match");
        assert_eq!(sb.colorize("a warning: x"), "a warning: x", "only a LEADING keyword matches");
        assert_eq!(sb.colorize("success"), "\x1b[1;32msuccess\x1b[m", "a bare keyword still matches");
        // With color off the text is only sanitized.
        assert_eq!(sideband(false).colorize("warning: x"), "warning: x");
    }

    /// `strbuf_add_sanitized`: a remote can put arbitrary bytes on band 2, so
    /// everything but tab, newline and an ANSI *color* sequence is escaped before
    /// it reaches the pusher's terminal.
    #[test]
    fn control_characters_are_escaped_but_color_sequences_survive() {
        assert_eq!(sanitize_control_characters("bel\x07l"), "bel^Gl");
        assert_eq!(sanitize_control_characters("a\tb\nc"), "a\tb\nc", "tab and newline pass through");
        assert_eq!(
            sanitize_control_characters("\x1b[31mred\x1b[m"),
            "\x1b[31mred\x1b[m",
            "SGR sequences are the one control sequence git still allows"
        );
        assert_eq!(
            sanitize_control_characters("\x1b[2Jwipe"),
            "^[[2Jwipe",
            "cursor/erase sequences are not: a hook must not be able to clear the screen"
        );
        assert_eq!(sanitize_control_characters("del\x7f"), "del^?");
        assert_eq!(sanitize_control_characters("héllo ✓"), "héllo ✓", "non-ASCII is not an escape");
    }
}

#[cfg(test)]
mod push_cert_tests {
    use super::*;

    fn oid(hex: &str) -> ObjectId {
        ObjectId::from_hex(hex.as_bytes()).expect("oid")
    }

    /// The payload git signs, byte for byte: header block, a blank line, then one
    /// line per ref update. A server verifies this text against the signature, so
    /// any reformatting here would produce certificates that fail remotely while
    /// looking fine locally.
    #[test]
    fn payload_has_gits_exact_shape() {
        let a = oid("1111111111111111111111111111111111111111");
        let b = oid("2222222222222222222222222222222222222222");
        let payload = push_cert_payload(
            "A U Thor <author@example.com> 1700000000 +0000",
            "https://example.com/repo.git",
            "1700000000-abcdef",
            &[(a, b, "refs/heads/main".to_string())],
            &[],
        );

        assert_eq!(
            payload,
            "certificate version 0.1\n\
             pusher A U Thor <author@example.com> 1700000000 +0000\n\
             pushee https://example.com/repo.git\n\
             nonce 1700000000-abcdef\n\
             \n\
             1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 refs/heads/main\n"
        );
    }

    /// Push options are part of the SIGNED text, in the header block — a server
    /// that receives options not covered by the signature must reject the push.
    #[test]
    fn push_options_are_inside_the_signed_header() {
        let a = oid("1111111111111111111111111111111111111111");
        let payload = push_cert_payload(
            "P <p@e> 1 +0000",
            "u",
            "n",
            &[(a, a, "refs/heads/x".to_string())],
            &["ci.skip".to_string(), "deploy=staging".to_string()],
        );

        let header = payload.split("\n\n").next().expect("header block");
        assert!(header.contains("push-option ci.skip"));
        assert!(header.contains("push-option deploy=staging"));
    }
}
