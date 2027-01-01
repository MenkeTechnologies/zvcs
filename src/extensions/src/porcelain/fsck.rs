use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::IsTerminal;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gix::hash::ObjectId;
use gix::objs::Kind;
use gix::odb::pack;

use super::commit_graph::verify_port::{GraphParse, ProcessGraph};

/// `builtin/fsck.c`'s `ERROR_OBJECT` — a bad `<object>` argument, or an object
/// that would not parse.
const ERROR_OBJECT: u8 = 1;
/// `builtin/fsck.c`'s `ERROR_REACHABLE` — something reachable is missing.
const ERROR_REACHABLE: u8 = 2;
/// `builtin/fsck.c`'s `ERROR_PACK` — a pack failed `verify_pack()` under `--full`. Git 2.56.0 sets
/// `ERROR_OBJECT` instead (builtin/fsck.c:934-935).
const ERROR_PACK: u8 = 4;
/// `builtin/fsck.c`'s `ERROR_REFS` — the `git refs verify` child failed.
const ERROR_REFS: u8 = 8;
/// `builtin/fsck.c`'s `ERROR_COMMIT_GRAPH` — a `git commit-graph verify` child
/// failed.
const ERROR_COMMIT_GRAPH: u8 = 16;

/// `git fsck` — verify connectivity of the object database.
///
/// The control flow follows `builtin/fsck.c::cmd_fsck` so that the interleaving
/// of stdout and stderr matches:
///
/// 1. the reference-database check (`--references`, on by default) runs first
///    and, under `--progress`, emits its progress block;
/// 2. `<object>` arguments are resolved by `repo_get_oid()`, which accepts a
///    full-length hex id without consulting the odb. An argument it cannot turn
///    into an id at all prints `error: invalid parameter: expected sha1, got
///    '<arg>'` and sets `ERROR_OBJECT`; one that yields an id no object backs
///    reaches `snapshot_ref()`, which prints `error: <arg>: invalid sha1 pointer
///    <oid>`, sets `ERROR_REACHABLE` and leaves `default_refs` alone. Any
///    argument at all suppresses the default head set and turns reflogs off,
///    exactly as `snapshot_refs()` does; without one, `snapshot_refs()` walks the
///    reference store *here*, before any object is opened, which is why a
///    reference to a missing object reports ahead of the scan's own lines;
/// 3. unless `--connectivity-only`, every object in the odb is decoded, which is
///    where `--root` and `--tags` lines and the object-directory progress come
///    from;
/// 4. `process_refs()` acts on the snapshot and the reflogs join the head set. If
///    nothing at all became a head, `notice: No default references` goes to
///    stderr and `--unreachable` is cleared, so the report falls back to dangling
///    tips;
/// 5. index entries join the head set when no `<object>` was given, or when
///    `--cache` was passed;
/// 6. the reachability walk runs; under `--connectivity-only`, which parsed
///    nothing and so marked nothing `USED`, `mark_unreachable_referents()` then
///    walks each unreachable object so `--dangling` means what it says;
/// 7. the connectivity report is printed in `obj_hash` slot order.
///
/// Ported flags:
/// ```text
///   * `<object>...`                  — resolved with gix's rev-parse, the stand-in
///                                       for `repo_get_oid()`.
///   * `--unreachable`                — list every unreachable object instead of
///                                       just the dangling tips.
///   * `--dangling` / `--no-dangling` — dangling reporting is on by default.
///   * `--reflogs` / `--no-reflogs`   — reflog entries in the default head set.
///   * `--root`                       — `root <oid>` for each parentless commit.
///   * `--tags`                       — `tagged <type> <oid> (<tag>) in <oid>`.
///   * `--cache` / `--no-cache`       — index entries as head nodes.
///   * `--connectivity-only`          — skip the object-content pass; this also
///                                       suppresses `--root` and `--tags` output,
///                                       as in git.
///   * `--progress` / `--no-progress` — progress on stderr, defaulting to
///                                       `isatty(2)`, and forced off by
///                                       `--verbose` as `cmd_fsck` does. The
///                                       ref-database, object-directory and
///                                       `--full` "Checking objects" meters are
///                                       drawn per odb source, each source ending
///                                       in the `multi-pack-index verify
///                                       --progress` child's own meters; a scan
///                                       finding that git would print between
///                                       redraws, or a pack list whose order
///                                       cannot be reconstructed, is refused.
///   * `--verbose` / `-v` / `--no-verbose` — the `Checking ...` trace on stderr;
///                                       see divergence 9.
///   * `--name-objects`               — decorate each reported id with the path
///                                       it was reached by; see divergence 6.
///   * `--references` / `--no-references` — accepted; see divergence 2.
///   * `--full` / `--no-full`         — on by default; `check_full` gates
///                                       `verify_pack()` over every pack in the main
///                                       object directory and each alternate, ported
///                                       in `pack_check.rs` with git's `error:` lines
///                                       (index and pack checksums, per-object CRC,
///                                       `unpack_entry()`'s delta-chain failures,
///                                       `cannot unpack`), setting `ERROR_PACK`; an
///                                       object it cannot produce never gains
///                                       `HAS_OBJ`. A pack whose trailer disagrees
///                                       with its `.idx` is not refused at open the
///                                       way `open_packed_git()` refuses it.
///   * `--strict` / `--no-strict`     — promotes every message-layer warning
///                                       that no `fsck.<msg-id>` configured to
///                                       an error, leaving info-severity ids
///                                       (`badFilemode`, `badTagName`,
///                                       `missingTaggerEntry`) alone.
///   * `--lost-found`                  — writes dangling objects into
///                                       `$GIT_DIR/lost-found/{commit,other}/`,
///                                       forcing `check_full` on and reflogs off
///                                       exactly as `cmd_fsck` does. Blobs get
///                                       their content; every other type gets its
///                                       id. This is the one flag that mutates the
///                                       repository.
///   * `-h` / `--help`                 — prints the usage block to stdout, exit 0.
/// ```
///
/// Unknown, ambiguous, and abbreviated long options are resolved by a faithful
/// port of `parse-options.c::parse_long_opt` (unambiguous prefixes apply, e.g.
/// `--unre` == `--unreachable`; an ambiguous prefix or unknown option prints
/// git's exact diagnostic and exits 129). Linked worktrees contribute their HEAD,
/// index, and per-worktree reflogs to the head set, matching git's
/// `get_default_heads()` over every worktree.
///
/// ### Known divergences from stock git — read before trusting a clean result
///
/// 1. **The fsck message layer covers every message id's *configuration*, but
///    not every message id's *check*.** git lints object *contents* on top of
///    the connectivity walk and exits 1 when an error-severity message fires;
///    that layer is ported below (see [`MSGS`]), including `fsck.<msg-id>`
///    severities, `--strict` promotion, `fsck.skipList`, the
///    `.gitmodules`/`.gitattributes` blob lint and `fsck_finish()`'s sweep over
///    the paths the trees named. [`MSGS`] holds a row for all 76 ids of
///    `FOREACH_FSCK_MSG_ID`, so every `fsck.<msg-id>` parses, validates and
///    round-trips as git's does. The rows built with `msg_config_only!` are the
///    ones whose *check* is not performed — each says why in its own doc, and
///    all but `badReftableTableName` name a finding that is unreachable in stock
///    git too. `--full` verifies pack *integrity* (checksums, per-object
///    hash/CRC) via the gix pack verifier; the message layer runs over packed
///    objects too, since the object-directory scan below iterates the whole odb
///    rather than only its loose half.
/// 2. **The reference-database check runs in-process.** git checks the
///    reference database by default (`--references`) by *running* `git refs
///    verify` as a child; [`fsck_refs`] is that check, called directly instead.
///    Its findings, its `--verbose` trace and its `ERROR_REFS` exit bit are all
///    reproduced, for the files and the reftable backend alike.
/// 3. **No re-hashing.** git recomputes each object's hash to catch a silent
///    `hash mismatch`; this port trusts the odb's own integrity checking.
/// 3b. **A reference the ref store cannot resolve is reported, not fatal.**
///    `snapshot_ref()` prints `error: <ref>: invalid sha1 pointer <null-oid>`,
///    sets `ERROR_REACHABLE` and carries on with the remaining refs, so
///    `git fsck` still reports the rest of the repository — which is what a
///    `refs/remotes/<remote>/HEAD` left pointing at a renamed default branch
///    produces.
/// 4. **An unreadable object is reported and stepped over**, as `fsck_loose()`
///    does — that is the whole point of the command. [`read_loose_object`] is a
///    port of `object-file.c`'s function of that name, so a loose object that
///    will not inflate, whose header will not parse, whose type is not a type,
///    whose body is truncated or has trailing garbage, or whose contents hash to
///    a different id gets git's own diagnostic (`corrupt loose object '<oid>'`,
///    `garbage at end of loose object '<oid>'`, `unable to unpack header of
///    <path>`, …) followed by `error: <oid>: object corrupt or missing: <path>`
///    or `error: <oid>: hash-path mismatch, found at: <path>`, sets
///    `ERROR_OBJECT`, and the scan continues. Such an object never gains
///    `HAS_OBJ`, so it draws no `unreachable`/`dangling` line and something
///    reachable that names it draws a `missing` one. One detail is not
///    reproduced: a *corrupt* blob larger than `core.bigFileThreshold` is
///    verified by git with `check_stream_oid()` rather than
///    `unpack_loose_rest()`, which only changes which message precedes the
///    identical `object corrupt or missing` line. The threshold's
///    other consequence — that an intact blob over it reaches `fsck_blob()` with
///    no buffer, which is what reports `gitmodulesLarge` — *is* reproduced; see
///    [`blob_buffer`]. The neighbouring case — an object that reads fine but that
///    `parse_object_buffer()` rejects — is ported too: `fsck_obj()`'s
///    `error: <oid>: object corrupt or missing` line, the `error:` diagnostic
///    `parse_commit_buffer()`/`parse_tag_buffer()` prints ahead of it,
///    `ERROR_OBJECT`, and carrying on with the rest of the odb.
/// 5. **Gitlink entries are not walked**, matching `gix-fsck` and git: a
///    submodule commit that happens to live in this odb is not marked reachable
///    by the tree or index entry that names it.
/// 6. **`--name-objects` is ported** — see [`ObjectNames`]. Names are put where
///    git puts them: on each snapshotted reference in `process_refs()` order,
///    on a reflog entry's new id as `<ref>@{<timestamp>}`, on an index entry as
///    `<index>:<path>`, on a cache-tree node as `:`, and then outwards through
///    `traverse_reachable()` — a commit's tree as `<name>:`, its first parent as
///    `<name>^` or `<name>~<n+1>` when the name already carries a generation,
///    further parents as `<name>^<i>`, a tag's target under the tag's own name,
///    and a tree's entries as `<name><path>` with a `/` for a subtree. First
///    write wins, so the order the head sites run in is what decides the name.
///    Only `fsck_resolve_undo()`'s `:(<stage>):<path>` is missing, because the
///    index's resolve-undo extension is not a head source here at all.
/// 7. **The index's entry order is not verified.** git turns on
///    `verify_index_checksum` and `verify_ce_order` before reading each index;
///    the header and checksum half is ported (`verify_index_hdr()`), the
///    entry-order half is not, as `gix-index` does not expose it. Index entries
///    and cache-tree ids become heads as in git.
/// 8. **`broken link from`/`to` is ported, NULL-object form included.**
///    `mark_object()` has two ways of reporting a link it cannot follow
///    (builtin/fsck.c:120-175). One is the pair `broken link from <type> <oid>` /
///    `              to <type> <oid>`, both type names right-justified in seven
///    columns, printed once per missing object — the `REACHABLE` guard runs
///    first — when `odb_has_object()` agrees the object is gone. The other is the
///    `!obj` branch, `broken link from <type> <oid>` / `broken link from <type>
///    unknown`, which fires when `lookup_tree()`/`lookup_blob()` refuse a tree
///    entry's id that `obj_hash` already holds under a different type (see 10).
/// 10. **`obj_hash`'s type per id is modelled** ([`State::types`]). git's
///    `lookup_commit()`/`lookup_tree()`/`lookup_blob()`/`lookup_tag()` bind a type
///    to an id the first time anything names it, and a later lookup for a
///    *different* type prints `error: object <oid> is a <bound>, not a <asked>`
///    and yields NULL (object.c:165-183), which each caller turns into its own
///    failure: `snapshot_ref()`'s `invalid sha1 pointer`, the scan's `object
///    corrupt or missing`, `parse_commit_buffer()`'s `bad tree pointer` / `bad
///    parent`, `parse_tag_buffer()`'s `bad tag pointer`, `fsck_obj()`'s `broken
///    links`, `fsck_index()` skipping the entry, the cache tree's `invalid sha1
///    pointer in cache-tree`, `mark_object()`'s NULL branch, and a walk of the
///    bound type's `Object <oid> not a <type>`. The lookups are replayed in git's
///    order — snapshot, scan, process_refs, index, walk — so the first type an id
///    is seen as binds it; where that order is the scan's (or the
///    `--connectivity-only` listing's) and could not be reconstructed, a failed
///    lookup refuses rather than guesses.
/// 9. **The `--verbose` trace is approximate in ordering and in one block.**
///    `--verbose` changes nothing on stdout and nothing about the exit code —
///    every one of its lines is a `Checking ...` line on stderr — so the flag is
///    implemented rather than refused. Three caveats about that trace, none of
///    which reach stdout:
///      * the `Checking <type> <oid>` block comes from `fsck_source()`'s raw
///        `readdir()` walk of `.git/objects/??`; this port emits it in the
///        reconstructed scan order together with the findings it interleaves
///        with, falling back to the odb iterator's order when that
///        reconstruction was not possible, and emits the `Checking object
///        directory` header once rather than once per odb source;
///      * `Checking <oid>` under `Checking connectivity` is emitted in the
///        `obj_hash` slot order reconstructed below, with ties broken by id.
///        The report itself still refuses to guess when that order is
///        ambiguous, so only the trace can be off, and only within one
///        collision cluster. Its ids go through `describe_object()`, so
///        `--name-objects` decorates them here too;
///      * git shells out to `git refs verify --verbose`, whose
///        `Checking references consistency` / `Checking <ref>` /
///        `Checking packed-refs file <path>` lines follow its own
///        `Checking ref database`. Per divergence 2 those lines are produced
///        here too, but the refs of one directory are traced in
///        `std::fs::read_dir` order rather than git's `readdir()` order — the
///        same system call over the same directory, and so the same order in
///        practice, but not a guarantee.
///
/// ### Output ordering
///
/// git emits the connectivity report in the slot order of its internal
/// `obj_hash` table (`object.c`): `u32::from_le_bytes(oid[0..4]) % obj_hash_size`
/// with linear probing, iterated from slot 0. That is reproduced here, including
/// the table's growth schedule.
///
/// Collision resolution depends on the order in which `builtin/fsck.c` happens
/// to create objects, so the whole `lookup_<type>()` call sequence is replayed —
/// `snapshot_refs()` before the scan, the scan, `process_refs()`, the reflogs,
/// the index, and the reachability walk, in that order — which places every
/// object exactly (see [`SlotOrder`] and [`replay_obj_hash`]). The replay needs
/// the scan's own order, which comes from the raw `readdir()` sequence of
/// `.git/objects/??` plus, when the odb holds one, the pack's offset order
/// ([`ObjectScan`]). Where that is unavailable — `--connectivity-only`,
/// `--no-full` with a pack, more than one pack, a linked worktree — a weaker
/// argument applies instead: under linear probing the *set* of occupied slots is
/// independent of insertion order, so slots partition into clusters (maximal
/// runs of occupied slots) whose boundaries are fixed, and an object never lands
/// before its own home slot. Within a cluster whose home slots are all distinct,
/// every object sits exactly on its home slot; between clusters, home-slot order
/// always holds. So the report order is still provable unless two reported
/// objects share a cluster that contains a repeated home slot — and only then
/// does this command `bail!` instead of guessing.
///
/// `root` and `tagged` lines come from the object-directory scan instead, so
/// they are ordered by the scan order above. Without it the same first-byte
/// argument applies — `for_each_loose_file_in_source()` (`object-file.c`) walks
/// the 256 subdirectories in numeric order and only the entries within one of
/// them by raw `readdir()` — and two lines sharing a first byte, or a pack whose
/// order could not be reconstructed, makes the command `bail!` rather than guess.
pub fn fsck(args: &[String]) -> Result<ExitCode> {
    // `cmd_fsck()` (builtin/fsck.c): `fetch_if_missing = 0;` before anything is read.
    // An integrity report must describe the repository as it is, so a missing
    // object stays missing rather than being fetched out from under the check.
    gix::odb::store::set_fetch_if_missing(false);
    // Tolerate the subcommand being present at index 0 regardless of how the
    // dispatcher slices argv.
    let args: &[String] = match args.first() {
        Some(a) if a == "fsck" => &args[1..],
        _ => args,
    };

    let mut opt = Options::default();
    match opt.parse(args) {
        ParseControl::Proceed => {}
        ParseControl::Exit(code) => return Ok(ExitCode::from(code)),
    }
    // `fsck_obj()`'s `root`/`tagged` lines and `mark_object()`'s `broken link` lines are
    // `printf()`s into stdio's buffer as the scan and the walk reach them, and a read that
    // `die()`s afterwards leaves through `exit()`, which flushes what the buffer holds.
    crate::cstdio::defer();

    // `cmd_fsck`: `--lost-found` forces a full check and turns reflogs off.
    if opt.write_lost_and_found {
        opt.check_full = true;
        opt.include_reflogs = false;
    }

    let repo = crate::setup::discover()?;

    // Running *from* a linked worktree would make the main worktree's index a
    // head that this port does not reconstruct (its HEAD is covered by the shared
    // reflog, but not its index), so refuse rather than mis-report. Running from
    // the main worktree with linked worktrees present is fully supported below.
    if repo.git_dir() != repo.common_dir() {
        bail!("running from a linked worktree is not supported");
    }

    // `cmd_fsck`: the `isatty(2)` default is resolved first, then `--verbose`
    // unconditionally clears it — the two traces share stderr and git shows only
    // the verbose one.
    let show_progress = !opt.verbose
        && match opt.progress {
            Some(explicit) => explicit,
            None => std::io::stderr().is_terminal(),
        };
    // `git_fsck_config()` runs before any checking, so a bad `fsck.<msg-id>`
    // value or an unreadable `fsck.skipList` dies before a line is printed.
    let msg_config = match MsgConfig::new(&repo, MsgSource::Fsck { strict: opt.strict }) {
        Ok(c) => c,
        Err(fatal) => {
            eprintln!("fatal: {fatal}");
            return Ok(ExitCode::from(128));
        }
    };

    let mut errors: u8 = 0;
    let mut state = State::default();
    state.untyped_listing = opt.connectivity_only;

    // ---- 1. reference-database check ---------------------------------------
    //
    // `fsck_refs()` starts its progress, prints its own `--verbose` header, runs
    // `git refs verify` as a child, and only then displays the progress — so
    // every line the check itself emits lands between the header and the
    // progress block. [`fsck_refs`] is that child, in-process.
    if opt.check_references {
        if opt.verbose {
            eprintln!("Checking ref database");
        }
        if fsck_refs(&repo, &msg_config, opt.verbose) {
            errors |= ERROR_REFS;
        }
        if show_progress {
            progress_block("Checking ref database", 1);
        }
    }

    // The first odb read prepares every source, and `odb_source_packed_prepare()` loads
    // its multi-pack-index first (odb/source-packed.c:832-853): a file
    // `load_multi_pack_index_one()` dies on (midx.c:146-217) ends the command there,
    // ahead of every object line. One it gives up on with an `error()` is never stored,
    // so every later prepare tries it again and prints the line again; see [`MidxRetry`].
    let midx_on = repo.config_snapshot().boolean("core.multiPackIndex") != Some(false);
    let mut midx_retry = MidxRetry::default();
    // The arguments' traces, when [`midx_retry_unmodelled`] needed them first.
    let mut arg_traces: Option<Vec<ArgTrace>> = None;
    if midx_on {
        let sources = odb_sources(&repo);
        for objdir in &sources {
            let pack_dir = objdir.join("pack");
            let label = format!("{}/pack/multi-pack-index", super::multi_pack_index::source_label(&repo, &pack_dir));
            let mut log = super::multi_pack_index::MidxLog::default();
            super::multi_pack_index::load_multi_pack_index(&pack_dir, &label, repo.object_hash(), &mut log)?;
            if let Some(msg) = log.died {
                for line in &log.lines {
                    eprintln!("{line}");
                }
                return Err(crate::fatal::die(msg));
            }
            if log.lines.is_empty() {
                continue;
            }
            if let Some(why) = midx_retry_unmodelled(&repo, &opt, sources.len(), &mut arg_traces) {
                bail!(
                    "refusing to guess the output: git prints `{}` on every odb prepare that retries this multi-pack-index, and {why}",
                    log.lines[0]
                );
            }
            midx_retry.lines = log.lines;
        }
    }

    // ---- 2. explicit <object> arguments ------------------------------------
    //
    // `snapshot_refs()`: any argument at all replaces the default head set and
    // turns reflogs off, whether or not the argument resolved.
    let mut heads: Vec<ObjectId> = Vec::new();
    // Heads `fsck_index()` created with `lookup_blob()`; see the reachability
    // seeding below.
    let mut index_blobs: HashSet<ObjectId> = HashSet::new();
    // `--name-objects`' `fsck_walk_options.object_names`.
    let mut names = ObjectNames { on: opt.name_objects, names: HashMap::new() };
    let mut default_refs = 0usize;
    // Objects `snapshot_ref()`'s `parse_object()` has already parsed. A second
    // parse of one of them is a no-op, which the object scan below has to know:
    // see `creates_children` there.
    let mut pre_parsed: HashSet<ObjectId> = HashSet::new();
    // `the_repository->objects->commit_graph`, which the first commit this process parses
    // loads (`prepare_commit_graph()`, commit-graph.c:736-773).
    let mut graph = ProcessGraph::new(&repo);
    // `repo_get_oid()` on each argument, with the reads, parses, lookups and `error()`
    // lines it makes on the way (see [`GetOid`]).
    let traces: Vec<ArgTrace> = arg_traces.take().unwrap_or_else(|| GetOid::trace_args(&repo, &opt.objects));
    // The commits a graph parse left without a tree, each with the tree its first
    // `repo_get_commit_tree()` looks up (see [`ArgOp::GraphTree`]).
    let mut graph_trees: HashMap<ObjectId, ObjectId> = HashMap::new();
    for (arg, trace) in opt.objects.iter().zip(&traces) {
        replay_arg_ops(&repo, &mut state, &mut pre_parsed, &mut graph_trees, &mut graph, &mut midx_retry, trace)?;
        match trace.resolved {
            // `snapshot_ref()`: `parse_object()` returning NULL is the id's
            // problem, not the argument's — a different message and a different
            // error bit, and `default_refs` is left alone so the head set stays
            // empty.
            Some(id) if !repo.has_object(id) => {
                midx_retry.parse_object_miss();
                die_if_unreadable_loose(&repo, id)?;
                eprintln!("error: {arg}: invalid sha1 pointer {id}");
                errors |= ERROR_REACHABLE;
            }
            Some(id) => {
                midx_retry.read();
                // `parse_object()` on a loose file that exists but will not inflate dies
                // (`loose object … is corrupt`) while the arguments are still being read,
                // ahead of every object check below.
                if let Some(code) = unreadable_unreachable_object(&repo, id, 2) {
                    return Ok(code);
                }
                // Then `snapshot_ref()` calls `parse_object()` on what it resolved to, and a
                // NULL is `invalid sha1 pointer` like a missing object's (builtin/fsck.c:534-556).
                if let Err(lines) = parse_object_ops(&repo, &mut state, &mut pre_parsed, &mut graph, id, trace.snapshot_parses)? {
                    lines.iter().for_each(|line| crate::fatal::write_report("", line));
                    eprintln!("error: {arg}: invalid sha1 pointer {id}");
                    errors |= ERROR_REACHABLE;
                    continue;
                }
                default_refs += 1;
                heads.push(id);
            }
            None => {
                eprintln!("error: invalid parameter: expected sha1, got '{arg}'");
                errors |= ERROR_OBJECT;
            }
        }
    }
    let explicit_heads = !opt.objects.is_empty();
    if explicit_heads {
        opt.include_reflogs = false;
    }

    // The two shapes in which an object this repository does not have is not an
    // error: a shallow boundary, whose parents were never sent, and a promisor
    // pack's promise, which the remote still holds. A shallow boundary is a graft
    // without parents, which `apply_commit_graft()` takes from the graft table; the
    // promisor set is read here because `snapshot_refs()` below already needs it.
    let promisor = super::rev_list::promisor_objects(&repo);

    // ---- 2b. `snapshot_refs()`: the reference half of the head set ----------
    //
    // ```c
    // /*
    //  * Take a snapshot of the refs before walking objects to avoid looking
    //  * at a set of refs that may be changed by the user while we are walking
    //  * objects. …
    //  */
    // snapshot_refs(repo, &snap, argc, argv);
    // ```
    //
    // (`cmd_fsck`.) The snapshot is taken *before* the object scan and acted on
    // after it, so every one of its `parse_object()` calls — and every
    // `invalid sha1 pointer` line — comes first. An explicit `<object>` argument
    // makes `snapshot_refs()` return before it touches the ref store, which is
    // why this is the `else` of step 2.
    let mut default_refs_snapshot = 0usize;
    let mut snapshot_missed = false;
    let mut snapshot_order: Vec<ObjectId> = Vec::new();
    if !explicit_heads {
        default_refs_snapshot = collect_default_heads(
            &repo,
            &mut state,
            &mut heads,
            &mut names,
            &mut pre_parsed,
            &mut graph,
            &promisor,
            &mut errors,
            &mut snapshot_missed,
            &mut snapshot_order,
            &mut midx_retry,
        )?;
    }
    // `cmd_fsck()`'s `odb_reprepare()` after the snapshot (builtin/fsck.c:927-928).
    midx_retry.reprepare();

    // ---- 3. every object in the odb ----------------------------------------
    //
    // `all` is the odb's contents, so membership must not depend on whether the
    // id was already `note`d: an `<object>` argument resolves in step 2 and
    // enters `known` there, but `fsck_object_dir()` still visits it, still
    // reports its `root`/`tagged` line, and still marks its children `used`.
    let mut all: Vec<ObjectId> = Vec::new();
    let mut in_odb: HashSet<ObjectId> = HashSet::new();
    for id in repo.objects.iter()? {
        // A loose subdirectory the walk cannot open is `fsck_source()`'s own
        // `unable to open` line (object-file.c:1063-1066) and the end of that
        // source's walk, not a failure of the command; see `cruft_lines` and
        // `loose_unvisited()` below.
        let Ok(id) = id else { continue };
        // The odb iterator can yield the same id from more than one source.
        if in_odb.insert(id) {
            all.push(id);
        }
    }
    // The gix iterator's order is its own; git's is `fsck_source()`'s, and that
    // is what decides where two colliding ids land in `obj_hash`. Take only
    // membership from the iterator and re-lay `all` in git's order whenever that
    // order is reconstructible — see [`ObjectScan`].
    // `snapshot_refs()` read every head it parsed, and each read a pack answered
    // moved that pack to the front of its source's list (see [`PackLists`]).
    // Those reads are the snapshot's heads, in order, only when the snapshot
    // is all this port replays: an `<object>` argument's `repo_get_oid()` may
    // read on its own account, and a read that misses re-prepares the odb.
    // ```c
    // odb_prepare_alternates(repo->objects);
    // for (source = repo->objects->sources; source; source = source->next)
    //         fsck_source(repo, source);
    //
    // if (check_full) {
    //         …
    //         repo_for_each_pack(repo, p) {
    //                 if (verify_pack(repo, p, fsck_obj_buffer, repo, progress, count))
    //                         errors_found |= ERROR_PACK;
    //                 …
    //         }
    // }
    // ```
    //
    // (`cmd_fsck`, builtin/fsck.c:1072-1101.) `fsck_source()` is a walk of
    // `.git/objects/??` alone; the packs are `check_full`'s half, and
    // `fsck_obj_buffer()` — the only thing that sets `HAS_OBJ` on a packed
    // object — is its callback. So `--no-full` leaves every packed object
    // uncreated: it draws no `Checking` line, no message-layer finding, no
    // `root`/`tagged` line, and nothing that goes through `lookup_object()`
    // rather than `parse_object()` can find it. `--connectivity-only` replaces
    // the whole block with `odb_for_each_object()`, which is unaffected.
    if !opt.check_full && !opt.connectivity_only {
        let loose: HashSet<ObjectId> = local_loose_objects(&repo);
        all.retain(|id| loose.contains(id));
        in_odb.retain(|id| loose.contains(id));
    }
    // A loose subdirectory that cannot be opened ends the walk of its source, and
    // the objects past it are never scanned — unless `verify_pack()` meets them
    // in a pack. `odb_for_each_object()` under `--connectivity-only` walks the
    // same way, stops in the same place, and lists the packs as well.
    let unvisited: HashSet<ObjectId> = loose_unvisited(&repo, opt.check_full || opt.connectivity_only);
    if !unvisited.is_empty() {
        let packed: HashSet<ObjectId> = if opt.check_full || opt.connectivity_only {
            unvisited.iter().copied().filter(|id| in_pack_index(&repo, *id)).collect()
        } else {
            HashSet::new()
        };
        let scanned = |id: &ObjectId| !unvisited.contains(id) || packed.contains(id);
        all.retain(scanned);
        in_odb.retain(scanned);
    }
    // Every packed read `snapshot_refs()` made, in order (see [`PackLists`]).
    // A ref's head is read by `snapshot_ref()`'s `parse_object()`, which returns
    // early for an object already parsed (object.c:335-337), so only a head's
    // first appearance reads; an explicit argument also reads whatever
    // `repo_get_oid()` had to read to resolve it (see [`explicit_arg_reads`]).
    // A head no source produced was read too, but `find_pack_entry()` answered it from
    // no pack and so moved none (packfile.c:2149-2168), and the `odb_reprepare()` of its
    // second pass re-sorts each list, which keeps a tie in the order it has; a
    // multi-pack-index that names it loads packs on the way (see [`PackLists::snapshot_read`]);
    // reading it again does no more.
    let snapshot_reads: Option<Vec<ObjectId>> = match explicit_heads {
        true => explicit_arg_reads(&repo, &traces),
        false => {
            let mut parsed: HashSet<ObjectId> = HashSet::new();
            Some(snapshot_order.iter().copied().filter(|id| parsed.insert(*id)).collect())
        }
    };
    let pack_lists = PackLists::load(&repo, snapshot_reads.as_deref());
    // `--full`'s `verify_pack()` pass, run ahead of the scan so the objects it
    // could not produce are treated as absent; its lines are printed at 3b.
    let mut pack_check = match opt.check_full && !opt.connectivity_only {
        true => verify_packs(&repo),
        false => super::pack_check::PackCheck::default(),
    };
    let packed_half = PackedHalf::load(&repo, midx_on);
    let refused_packs: Vec<PathBuf> = pack_check.refused.iter().map(|(path, _)| path.clone()).collect();
    let object_scan = ObjectScan::new(&repo, opt.check_full, opt.verbose, pack_lists.as_ref(), &refused_packs);
    // The scan's visits, once per copy, when their order is known and accounts
    // for exactly the objects listed above. A copy `verify_pack()` could not
    // produce never reaches `fsck_obj_buffer()` while another copy of the same
    // id does, which the per-id [`PackCheck`] sets cannot tell apart, so an id
    // visited twice with an unverified copy leaves the order unknown.
    let visits: Option<Vec<ScanVisit>> = object_scan.visits.filter(|visits| {
        let mut seen: HashSet<ObjectId> = HashSet::new();
        let mut repeated = false;
        // A refused pack's copies are known not to be walked, so only the
        // copies its walk did reach can be repeats.
        let mut walked: HashSet<ObjectId> = HashSet::new();
        for visit in visits {
            seen.insert(visit.id);
            if !visit.refused {
                repeated |= !walked.insert(visit.id) && pack_check.unverified.contains(&visit.id);
            }
        }
        !repeated && seen.len() == in_odb.len() && seen.iter().all(|id| in_odb.contains(id))
    });
    let scan_ordered = visits.is_some();
    let visits: Vec<ScanVisit> = match visits {
        Some(visits) => {
            // The walked copies first: a refused pack's copy is never visited, so
            // an object it alone holds is only listed, after them.
            let mut seen: HashSet<ObjectId> = HashSet::new();
            all = visits
                .iter()
                .filter(|v| !v.refused)
                .chain(visits.iter().filter(|v| v.refused))
                .map(|v| v.id)
                .filter(|id| seen.insert(*id))
                .collect();
            visits
        }
        None => all.iter().map(|&id| ScanVisit {
            id,
            loose: is_loose(&repo, id),
            refused: false,
        }).collect(),
    };
    // Where each object is first visited in that order, for the lines that are
    // keyed by id rather than by visit (see `lint_special_blobs()`).
    let scan_index: Option<HashMap<ObjectId, usize>> = scan_ordered.then(|| {
        let mut index: HashMap<ObjectId, usize> = HashMap::new();
        for (at, visit) in visits.iter().enumerate() {
            if visit.refused {
                continue;
            }
            index.entry(visit.id).or_insert(at);
        }
        index
    });
    // `--connectivity-only` replaces the scan with `odb_for_each_object()`, whose
    // call sequence — repeats included — both `mark_object_for_connectivity()`
    // and `mark_unreachable_referents()` replay (see [`connectivity_listing`]).
    // `all` takes its first-appearance order, the order the listing creates in.
    let listing: Option<Vec<ObjectId>> = match opt.connectivity_only {
        true => pack_lists
            .as_ref()
            .and_then(|lists| connectivity_listing(lists, repo.object_hash().len_in_hex()))
            .filter(|ops| {
                let listed: HashSet<ObjectId> = ops.iter().copied().collect();
                listed.len() == in_odb.len() && listed.iter().all(|id| in_odb.contains(id))
            }),
        false => None,
    };
    if let Some(ops) = &listing {
        let mut listed: HashSet<ObjectId> = HashSet::new();
        all = ops.iter().copied().filter(|id| listed.insert(*id)).collect();
    }
    // `lookup_<type>()` is called in one long sequence over the whole command,
    // and [`SlotOrder`] can only replay it when every caller is accounted for.
    // That holds when the scan itself is in git's order — or, under
    // `--connectivity-only`, the listing that replaces it — and when no linked
    // worktree takes part, as its index and reflogs are not replayed in place; and
    // when every `<object>` argument's `repo_get_oid()` was traced in full, since
    // a step [`GetOid`] does not model may create objects. An `<object>` argument
    // without `--cache` leaves every worktree out: `snapshot_refs()` returns
    // before the worktree HEADs, reflogs are off, and no index is read
    // (builtin/fsck.c:608-611, :945-947).
    let worktrees_take_part = !(explicit_heads && !opt.keep_cache_objects)
        && !repo.worktrees().map(|w| w.is_empty()).unwrap_or(true);
    let mut creation_modeled = match opt.connectivity_only {
        true => listing.is_some(),
        false => scan_ordered,
    } && !worktrees_take_part
        && traces.iter().all(|trace| trace.complete);
    let has_promisor_remote = super::rev_list::has_promisor_remote(&repo);

    // Children of every object, for `used` and `missing`. git checks every
    // object in the odb, not just the reachable ones, and marks each child it
    // sees as used. `dangling` is precisely "unreachable and never used", so
    // this pass has to cover unreachable objects too.
    let mut scan_lines: Vec<(ObjectId, String)> = Vec::new();
    // `fsck_object()`'s own findings, which go to stderr rather than stdout.
    let mut msg_lines: Vec<(Slot, ObjectId, String)> = Vec::new();
    // `fsck_options`' two oidsets, mapped to the first byte of the earliest
    // tree that named the blob — which is what decides whether the blob's own
    // scan slot sees the set already populated. See [`Slot`].
    let mut gitmodules_found: HashMap<ObjectId, u8> = HashMap::new();
    let mut gitattributes_found: HashMap<ObjectId, u8> = HashMap::new();
    // Objects `parse_object_buffer()` rejected. `fsck_loose()` returns before
    // setting `HAS_OBJ`, so git treats them exactly as absent from here on: no
    // `unreachable`/`dangling` line, no lost-found file, and a `missing` line if
    // something reachable names them.
    let mut unparseable: HashMap<ObjectId, Kind> = HashMap::new();
    // Objects `read_loose_object()` could not read back at all. `fsck_loose()`
    // reports each one and returns 0 — "keep checking other objects" — so a
    // damaged repository still gets a full report. Like [`unparseable`] these
    // never receive `HAS_OBJ`, and unlike it their type is unknown, so a
    // `missing` line for one carries the type expected at the reference site.
    let mut corrupt: HashSet<ObjectId> = HashSet::new();
    // Stray files in `.git/objects/??`, which `fsck_cruft()` reports as part of
    // the same walk. `--connectivity-only` replaces that walk with
    // `odb_for_each_object()`, which reports only a subdirectory it cannot open.
    // `odb_source_loose_fsck()` also announces each source it walks with the
    // verbose header (odb/source-loose.c:1114-1115), which this port places with
    // the cruft whenever the scan order is known; `--connectivity-only` skips the
    // scan, header included.
    // Each keeps the `objects/??` subdirectory the walk met it in, which is
    // where `--progress` draws around it.
    let mut cruft_lines: Vec<(usize, String, Option<u16>)> = Vec::new();
    if opt.connectivity_only {
        cruft_lines = loose_unopenable(&repo).into_iter().map(|line| (0, line, None)).collect();
    } else if scan_ordered {
        cruft_lines = object_scan.walk_lines.into_iter().map(|(at, line, _, sub)| (at, line, sub)).collect();
        // `verify_packs()` walks the packs in list order (odb/source-packed.c:986-992), and a
        // pack `is_pack_valid()` refuses prints all it prints before the next pack's objects
        // are checked (pack-check.c:69-70): its lines go where its own objects would have.
        let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let starts: Vec<(PathBuf, usize)> =
            object_scan.pack_starts.iter().map(|(path, at)| (canonical(path), *at)).collect();
        let mut moved: Vec<std::ops::Range<usize>> = Vec::new();
        for (path, range) in &pack_check.refused {
            let path = canonical(path);
            if let Some((_, at)) = starts.iter().find(|(start, _)| *start == path) {
                cruft_lines.extend(pack_check.lines[range.clone()].iter().map(|line| (*at, line.clone(), None)));
                moved.push(range.clone());
            }
        }
        cruft_lines.sort_by_key(|(at, _, _)| *at);
        pack_check.lines = std::mem::take(&mut pack_check.lines)
            .into_iter()
            .enumerate()
            .filter(|(n, _)| !moved.iter().any(|range| range.contains(n)))
            .map(|(_, line)| line)
            .collect();
    } else {
        // Without the scan order a header's place among the scan's own lines is
        // unknown, and these lines are printed as the scan runs: the one header
        // goes first, ahead of everything a lone source's scan prints.
        if opt.verbose && object_scan.sources > 1 {
            bail!(
                "refusing to guess the output order: git prints a `Checking object directory` header \
                 ahead of each of these {} sources' scans",
                object_scan.sources
            );
        }
        for (at, line, header, sub) in object_scan.walk_lines {
            match header {
                true => eprintln!("{line}"),
                false => cruft_lines.push((at, line, sub)),
            }
        }
    }
    // `--connectivity-only` replaces `fsck_source()` with
    // `mark_object_for_connectivity()`, which creates the object straight from
    // the odb's listing with `lookup_unknown_object()` and sets `HAS_OBJ` without
    // reading a byte (builtin/fsck.c:795-803). So nothing is parsed here, nothing
    // is reported here, and — the part that shows on stdout — no object is
    // marked `USED` here. `check_connectivity()` makes up for that with
    // `mark_unreachable_referents()` below; the reachability walk is where a
    // corrupt object is finally noticed, and only if it is a non-blob something
    // reaches. A repeated listing is `lookup_unknown_object()`'s
    // `lookup_object()` hit, which moves the object back to its home slot.
    if opt.connectivity_only {
        for &id in listing.as_deref().unwrap_or(&all) {
            state.note(id);
        }
    }
    // Where each visit's lines start in `msg_lines`, which is what orders the
    // lines pushed after the scan among those the scan pushed.
    let mut visit_start: Vec<usize> = Vec::with_capacity(visits.len());
    // Commits and tags a visit parsed. A later copy of one finds `object.parsed`
    // set, so `parse_commit_buffer()`/`parse_tag_buffer()` return at once and
    // create nothing (commit.c:527-528, tag.c:146-147).
    let mut scan_parsed: HashSet<ObjectId> = HashSet::new();
    // What that first parse stored in the commit or tag. `fsck_obj()` frees only a tree's
    // buffer (builtin/fsck.c:446-448), so the walk's `parse_object()` of one of them returns
    // the parsed struct without a read (object.c:335-337), and `fsck_walk_commit()`/
    // `fsck_walk_tag()` follow what it holds (fsck.c:403-461).
    let mut scan_decoded: HashMap<ObjectId, (Kind, Decoded)> = HashMap::new();
    let mut scan_packs = ScanPacks::default();
    let mut scanned: HashSet<ObjectId> = HashSet::new();
    for &ScanVisit { id, loose, refused } in &visits {
        if opt.connectivity_only {
            continue;
        }
        visit_start.push(msg_lines.len());
        // A refused pack's copy is not visited at all (pack-check.c:69-70); an
        // object no walked copy produced stays without `HAS_OBJ`.
        if refused {
            if !pack_check.verified.contains(&id) && loose_object_path(&repo, id).is_none() {
                corrupt.insert(id);
            }
            continue;
        }
        // A copy of an object an earlier copy failed to read or parse goes
        // through `parse_object_buffer()` again, against an object whose
        // `parsed` flag the failed parse already set.
        if !scanned.insert(id) && (corrupt.contains(&id) || unparseable.contains_key(&id)) {
            bail!("refusing to guess the output order: {id} is stored more than once and one copy could not be read or parsed");
        }
        // A packed object `verify_pack()` could not produce never reaches
        // `fsck_obj_buffer()`: its lines are the pack's, and it stays without
        // `HAS_OBJ`.
        if pack_check.unverified.contains(&id)
            && !pack_check.verified.contains(&id)
            && loose_object_path(&repo, id).is_none()
        {
            corrupt.insert(id);
            continue;
        }
        // `fsck_loose()` reads the object out of the odb first of all. Every
        // failure of that read is reported and stepped over.
        let (kind, data) = match read_for_fsck(&repo, &mut scan_packs, id) {
            Ok(read) => read,
            Err(lines) => {
                let slot = Slot::Scan(id.as_bytes()[0]);
                for line in lines {
                    msg_lines.push((slot, id, line));
                }
                errors |= ERROR_OBJECT;
                corrupt.insert(id);
                continue;
            }
        };
        // The read succeeded, so `fsck_loose()` reaches `parse_object_buffer()`,
        // whose `lookup_<type>()` creates the object *before* the parse — an
        // object the parse then rejects still occupies a slot, one the read
        // never produced does not.
        //
        // That `lookup_<type>()` yields NULL for an id something already looked up as another
        // type, after `object_as_type()`'s `error()`, and so does the parse for a link it looks
        // up so (object.c:165-183, :280-315; see [`State::lookup_links`]). A commit or tag
        // parsed already looks nothing up (commit.c:527-528, tag.c:138-139).
        let parses_links = !(pre_parsed.contains(&id) || scan_parsed.contains(&id));
        let parsed = match state.lookup_as(id, kind) {
            Err(line) => Err((ParseFailed { diagnostic: None }, vec![line])),
            Ok(()) => match parse_object_buffer(id, kind, &data, repo.object_hash().len_in_hex()) {
                Ok(d) => {
                    let d = apply_commit_graft(&repo, id, kind, d);
                    let grafted = kind == Kind::Commit && repo.commit_grafts().get(&id).is_some();
                    match matches!(kind, Kind::Commit | Kind::Tag) && parses_links {
                        true => match state.lookup_links(id, kind, &d, grafted) {
                            Ok(()) => Ok(d),
                            Err(lines) => Err((ParseFailed { diagnostic: None }, lines)),
                        },
                        false => Ok(d),
                    }
                }
                Err(failed) => Err((failed, Vec::new())),
            },
        };
        // The scan order decides which lookup of an id comes first; without it a failed one
        // is not placed.
        if state.type_conflicts > 0 && !scan_ordered {
            bail!(
                "refusing to guess the output: an object is looked up as two types, and which comes \
                 first is the object scan's order, which could not be reconstructed"
            );
        }
        // `fsck_loose()` parses before it does anything else, and skips
        // `fsck_obj()` — the verbose line included — when the parse fails.
        let decoded = match parsed {
            Ok(d) => d,
            Err((failed, lookup_lines)) => {
                let slot = Slot::Scan(id.as_bytes()[0]);
                if let Some(line) = failed.diagnostic {
                    msg_lines.push((slot, id, line));
                }
                for line in lookup_lines {
                    msg_lines.push((slot, id, line));
                }
                if loose_object_label(&repo, id).is_none() {
                    bail!(
                        "{id} is a packed object git cannot parse: git reports those during \
                         verify_pack(), whose place among the pack's lines this port does not reach"
                    );
                }
                // `fsck_loose()` hands the object to `fsck_obj_buffer()`, whose
                // `fsck_obj()` reports the NULL `parse_object_buffer()` without a
                // path (builtin/fsck.c:403-409).
                msg_lines.push((slot, id, format!("error: {id}: object corrupt or missing")));
                errors |= ERROR_OBJECT;
                // `check_reachable_object()` names it by the type its `struct object` holds.
                unparseable.insert(id, state.types.get(&id).copied().unwrap_or(kind));
                continue;
            }
        };
        // `parse_commit_buffer()` ends with `load_commit_graph_info()` (commit.c:593-594), unless
        // the commit was parsed already, when it returns at once (:527-528). So the first commit
        // the scan parses loads the graph when no head did, and its loader lines land in this
        // object's place in the scan.
        if kind == Kind::Commit && !pre_parsed.contains(&id) && !scan_parsed.contains(&id) {
            let mut out = Vec::new();
            let result = graph.load_commit_graph_info(id, &mut out);
            let slot = Slot::Scan(id.as_bytes()[0]);
            msg_lines.extend(out.into_iter().map(|line| (slot, id, line)));
            if let Err(msg) = result {
                // die() in the middle of the scan: what the scan printed up to here, then the
                // fatal line.
                let mut walk = cruft_lines.iter().peekable();
                for (i, (_, _, line)) in msg_lines.iter().enumerate() {
                    while scan_ordered && walk.peek().is_some_and(|(k, _, _)| *k <= visit_of(&visit_start, i)) {
                        eprintln!("{}", walk.next().expect("peeked").1);
                    }
                    eprintln!("{line}");
                }
                while scan_ordered && walk.peek().is_some_and(|(k, _, _)| *k < visit_start.len()) {
                    eprintln!("{}", walk.next().expect("peeked").1);
                }
                return Err(crate::fatal::die(msg));
            }
        }
        // `fsck_obj()`'s own line, which covers blobs too. It is part of the
        // scan's stderr stream, so it belongs in `msg_lines` alongside the
        // findings it interleaves with (builtin/fsck.c:413-416 sits between
        // `parse_object_buffer()` and `fsck_walk()`); the push order within one
        // object is preserved by the stable sort below. Only where the scan
        // order could not be reconstructed does it fall back to printing
        // immediately, since `msg_lines` would then have nothing to order it by.
        if opt.verbose && !opt.connectivity_only {
            match &scan_index {
                Some(_) => msg_lines.push((
                    Slot::Scan(id.as_bytes()[0]),
                    id,
                    format!("Checking {kind} {id}"),
                )),
                None => eprintln!("Checking {kind} {id}"),
            }
        }
        // A commit's tree and parents, and a tag's tagged object, are created by
        // `parse_commit_buffer()`/`parse_tag_buffer()` — and both return
        // immediately once `object.parsed` is set, after which
        // `fsck_walk_commit()`/`fsck_walk_tag()` only follow the pointers that
        // first parse stored. So an `<object>` argument, which `snapshot_ref()`
        // parsed before the scan started, has its links looked up here exactly
        // never. A tree is the other way round: `parse_tree_buffer()` creates
        // nothing and `fsck_walk_tree()` decodes the entries and looks every one
        // of them up, on every run.
        // A commit an argument's `repo_parse_commit()` filled in from the commit-graph has no
        // tree yet, so `fsck_walk_commit()`'s `repo_get_commit_tree()` looks it up here
        // (commit-graph.c:1091-1120).
        if let Some(tree) = graph_trees.remove(&id) {
            state.note(tree);
            state.typed.insert(tree);
        }
        if matches!(kind, Kind::Commit | Kind::Tag) && scan_parsed.insert(id) {
            scan_decoded.insert(id, (kind, decoded.clone()));
        }
        // A grafted commit's true parents are already gone: `apply_commit_graft()`
        // dropped them as `parse_commit_buffer()` does (commit.c:569), so they are
        // neither created nor marked used here, and the graft's parents are both.
        //
        // A commit's or tag's links were looked up by its parse above; `fsck_walk_tree()`
        // looks up every entry of a tree with `lookup_tree()` / `lookup_blob()`, on every walk.
        // One that yields NULL, after `object_as_type()`'s `error()`, is `mark_used()`'s
        // non-zero return, which `fsck_walk_tree()` hands back once the entries are done and
        // `fsck_obj()` turns into `broken links` (fsck.c:364-394, builtin/fsck.c:200-206,
        // :418-419); the entry is not marked used.
        let mut walk_failed = false;
        for (child, child_kind) in &decoded.children {
            // Absent children are `note`d all the same: `fsck_walk()` creates
            // them, so they occupy an `obj_hash` slot. They are not *reported*
            // here — `check_unreachable_object()` never prints `missing`, so an
            // object that only an unreachable object names stays quiet.
            if kind == Kind::Tree {
                if let Err(line) = state.lookup_as(*child, *child_kind) {
                    msg_lines.push((Slot::Scan(id.as_bytes()[0]), id, line));
                    walk_failed = true;
                    continue;
                }
            }
            state.used.insert(*child);
        }

        // `fsck_obj()` runs `fsck_walk()` before `fsck_object()`, and turns a
        // walk that failed outright into `objerror(… "broken links")`.
        if let Some((line, broken)) = decoded.walk_error {
            msg_lines.push((Slot::Scan(id.as_bytes()[0]), id, line));
            walk_failed |= broken;
        }
        if walk_failed {
            msg_lines.push((Slot::Scan(id.as_bytes()[0]), id, format!("error in {kind} {id}: broken links")));
            errors |= ERROR_OBJECT;
        }

        // `fsck_object()` next; `fsck_obj()` skips the `root`/`tagged` line when
        // it reported an error.
        let stops = |msg: &'static Msg| {
            let finding = Finding { msg, text: String::new() };
            matches!(msg_config.severity(&finding, &id), Severity::Error | Severity::Fatal)
        };
        let checked = check_object_with(kind, &data, opt.strict, repo.object_hash().len_in_hex(), &stops);
        for line in checked.raw {
            msg_lines.push((Slot::Scan(id.as_bytes()[0]), id, line));
        }
        for blob in checked.gitmodules {
            let entry = gitmodules_found.entry(blob).or_insert(u8::MAX);
            *entry = (*entry).min(id.as_bytes()[0]);
        }
        for blob in checked.gitattributes {
            let entry = gitattributes_found.entry(blob).or_insert(u8::MAX);
            *entry = (*entry).min(id.as_bytes()[0]);
        }
        for finding in checked.findings {
            match msg_config.severity(&finding, &id) {
                Severity::Ignore => {}
                Severity::Info | Severity::Warn => msg_lines.push((
                    Slot::Scan(id.as_bytes()[0]),
                    id,
                    format!("warning in {kind} {id}: {}: {}", finding.msg.id, finding.text),
                )),
                Severity::Error | Severity::Fatal => msg_lines.push((
                    Slot::Scan(id.as_bytes()[0]),
                    id,
                    format!("error in {kind} {id}: {}: {}", finding.msg.id, finding.text),
                )),
            }
        }
        // `err = fsck_object(...); if (err) goto out;` (builtin/fsck.c:422-424):
        // what `fsck_object()` returned, not whether an error was printed — a tag
        // whose bad tagger is followed by an extra header returns that header's
        // `report()` (fsck.c:1095-1126). A loose object is checked by
        // `fsck_object_dir()`, whose failures are `ERROR_OBJECT`; a packed one is
        // checked by `verify_pack()`'s `fsck_obj_buffer` callback, and git reports
        // the whole pack instead with `ERROR_PACK`.
        if checked.failed {
            errors |= if loose {
                ERROR_OBJECT
            } else {
                ERROR_PACK
            };
            continue;
        }

        // `fsck_commit()` reports a root as `!commit->parents`, which is what a
        // graft leaves a shallow boundary or a parentless `info/grafts` line with —
        // so `--root` names those as well as the history's own roots.
        if opt.show_root && decoded.is_root_commit {
            scan_lines.push((id, format!("root {id}")));
        }
        if opt.show_tags {
            if let Some((target_kind, target, name)) = decoded.tag {
                scan_lines.push((id, format!("tagged {target_kind} {target} ({name}) in {id}")));
            }
        }
    }

    // `fsck_loose()` gives up before `parse_object_buffer()`, so a corrupt
    // object never enters `obj_hash` on its own account — only a reference to
    // it, which `fsck_walk()` turns into a `lookup_*()` and so into a slot.
    for id in &corrupt {
        if !state.used.contains(id) {
            state.forget(id);
        }
    }

    // `HAS_OBJ`, as an explicit set. `fsck_loose()` sets it after
    // `parse_object_buffer()` returns non-NULL (builtin/fsck.c:766-767) and
    // `fsck_obj_buffer()` does the same for a packed object under `--full`
    // (:466-467); `mark_object_for_connectivity()` sets it straight from the
    // odb listing under `--connectivity-only` (:911-918). A read that failed or
    // a parse that was rejected leaves it clear, which is what separates
    // `missing` from `unreachable` further down and what
    // `fsck_handle_reflog_oid()` tests.
    let has_obj: HashSet<ObjectId> = all
        .iter()
        .copied()
        .filter(|id| !corrupt.contains(id) && !unparseable.contains_key(id))
        .collect();

    // ---- 3a. the blob-content lint ------------------------------------------
    //
    // `fsck_blob()` for every blob a tree named `.gitmodules`/`.gitattributes`,
    // plus `fsck_finish()`'s report for one that is absent or is not a blob.
    // `--connectivity-only` skips both, since it skips `fsck_source()` and
    // `fsck_finish()` alike.
    // `fsck_blobs()` asks `is_promisor_object()` about every blob it cannot read
    // (fsck.c:1336-1340), and the first such call builds the promisor set — see
    // step 3c.
    let mut finish_asked_promisor = false;
    let scan_end = msg_lines.len();
    if !opt.connectivity_only {
        errors |= lint_special_blobs(
            &repo,
            &msg_config,
            &gitmodules_found,
            &gitattributes_found,
            has_promisor_remote.then_some(promisor),
            &mut finish_asked_promisor,
            &mut msg_lines,
        );
    }
    // These lines come out in the order the scan visited their objects, which is
    // the order they were pushed in whenever this port could reconstruct it.
    //
    // Without it the weaker argument applies: `for_each_loose_file_in_source()`
    // walks the 256 subdirectories in numeric order and only the entries *within*
    // one of them in raw `readdir()` order (`object-file.c`), so the lines are
    // ordered by the first byte of the id and only a pair sharing a first byte is
    // unresolvable.
    if scan_lines.len() > 1 && scan_index.is_none() {
        let mut by_subdir: HashSet<u8> = HashSet::new();
        let collides = scan_lines
            .iter()
            .any(|(id, _)| !by_subdir.insert(id.as_bytes()[0]));
        if collides || has_packs(&repo) {
            anyhow::bail!(
                "refusing to guess the output order: git emits these {} lines during its \
                 object-directory scan, and two of them share the raw readdir() sequence \
                 of one .git/objects/?? subdirectory",
                scan_lines.len()
            );
        }
        scan_lines.sort_by_key(|(id, _)| id.as_bytes()[0]);
    }
    // The scan has printed these by now, in this order.
    for (_, line) in &scan_lines {
        crate::cstdio::println!("{line}");
    }

    // The message layer's lines come from the same scan plus `fsck_finish()`,
    // so they are ordered — and refused when ambiguous — by the same rule, with
    // the two finish sweeps landing after every scan line. See [`Slot`].
    //
    // With the scan order known, a line the scan pushed belongs to the visit that
    // pushed it, and one `lint_special_blobs()` added afterwards to its blob's
    // first visit, after that visit's own lines. `msg_at` keeps each line's
    // visit for the walk lines to interleave with.
    let mut msg_at: Vec<Option<usize>> = vec![None; msg_lines.len()];
    if msg_lines.len() > 1 {
        let mut by_slot: HashMap<Slot, HashSet<ObjectId>> = HashMap::new();
        for &(slot, id, _) in &msg_lines {
            by_slot.entry(slot).or_default().insert(id);
        }
        // Within one `fsck_finish()` sweep the order is git's khash order, which
        // this port does not model, so two distinct ids in one sweep are
        // unorderable either way. The scan half is `scan_index` when that was
        // reconstructible, and the same first-byte argument as above when it was
        // not.
        let finish_collides = by_slot
            .iter()
            .any(|(slot, ids)| !matches!(slot, Slot::Scan(_)) && ids.len() > 1);
        match &scan_index {
            Some(index) if !finish_collides => {
                let mut keyed: Vec<((usize, Option<usize>), (Slot, ObjectId, String))> = msg_lines
                    .drain(..)
                    .enumerate()
                    .map(|(i, (slot, id, line))| {
                        let key = match slot {
                            Slot::Scan(_) if i < scan_end => (0usize, Some(visit_of(&visit_start, i))),
                            Slot::Scan(_) => (0, index.get(&id).copied()),
                            Slot::FinishGitmodules => (1, None),
                            Slot::FinishGitattributes => (2, None),
                        };
                        (key, (slot, id, line))
                    })
                    .collect();
                keyed.sort_by_key(|(key, _)| *key);
                msg_at.clear();
                for ((_, at), line) in keyed {
                    msg_at.push(at);
                    msg_lines.push(line);
                }
            }
            _ => {
                let collides = by_slot.values().any(|ids| ids.len() > 1);
                if collides || has_packs(&repo) {
                    anyhow::bail!(
                        "refusing to guess the output order: git emits these {} object-content \
                         messages during its object-directory scan, and two of them share the raw \
                         readdir() sequence of one .git/objects/?? subdirectory",
                        msg_lines.len()
                    );
                }
                msg_lines.sort_by_key(|&(slot, _, _)| slot);
            }
        }
    } else if scan_index.is_some() {
        msg_at = msg_lines
            .iter()
            .enumerate()
            .map(|(i, &(slot, id, _))| match slot {
                Slot::Scan(_) if i < scan_end => Some(visit_of(&visit_start, i)),
                Slot::Scan(_) => scan_index.as_ref().and_then(|index| index.get(&id).copied()),
                _ => None,
            })
            .collect();
    }
    // The walk lines — `fsck_cruft()`'s and, under `--verbose`, each source's
    // header — come out of the same `readdir()` walk as the scan's own, so they
    // interleave with them: one keyed `k` was met after `k` visits, which places
    // it ahead of the lines of visit `k`. All of them precede `fsck_finish()`.
    if !cruft_lines.is_empty() && !msg_lines.is_empty() && scan_index.is_none() {
        anyhow::bail!(
            "refusing to guess the output order: git emits {} `bad sha1 file` line(s) interleaved \
             with these {} object-content messages in the raw readdir() sequence of one \
             .git/objects/?? subdirectory",
            cruft_lines.len(),
            msg_lines.len()
        );
    }
    // Under `--progress` git prints every one of these lines *between* meter
    // redraws: a loose object's findings and cruft come out while its
    // subdirectory is walked, before `fsck_subdir()` draws (odb/source-loose.c:
    // 1101-1106), a pack's lines while `verify_packfile()` runs between its own
    // draws (pack-check.c:108-178), and `fsck_finish()`'s after both meters have
    // closed (builtin/fsck.c:934-938). Each line here is placed by the
    // subdirectory of the loose visit or walk entry it came from (`Some`), or
    // is `fsck_finish()`'s (`None`); a packed object's line, a pack's own
    // lines, or a scan whose order is unknown cannot be placed that way.
    let mut scan_out: Vec<(Option<u16>, String)> = Vec::new();
    let mut placeable = scan_index.is_some() && pack_check.lines.is_empty() && object_scan.sources == 1;
    let mut cruft = cruft_lines.into_iter().peekable();
    for (n, (slot, _, line)) in msg_lines.iter().enumerate() {
        let at = match slot {
            Slot::Scan(_) => msg_at.get(n).copied().flatten(),
            _ => None,
        };
        if scan_index.is_some() {
            let key = match slot {
                Slot::Scan(_) => at.unwrap_or(usize::MAX),
                _ => usize::MAX,
            };
            while cruft.peek().is_some_and(|&(k, _, _)| k <= key) {
                let (_, line, sub) = cruft.next().expect("peeked");
                placeable &= sub.is_some();
                scan_out.push((sub, line));
            }
        }
        let sub = match slot {
            Slot::Scan(_) => match at.and_then(|at| visits.get(at)) {
                Some(visit) if visit.loose => Some(u16::from(visit.id.as_bytes()[0])),
                _ => {
                    placeable = false;
                    None
                }
            },
            _ => None,
        };
        scan_out.push((sub, line.clone()));
    }
    for (_, line, sub) in cruft {
        placeable &= sub.is_some();
        scan_out.push((sub, line));
    }
    if show_progress && !opt.connectivity_only {
        if !scan_out.is_empty() && !placeable {
            bail!("--progress is not ported when the object scan reports a finding: git prints it between its progress redraws");
        }
        // An empty object file's `unable to mmap` line carries a stale errno
        // (see [`read_loose_object`]), and under `--progress` the last syscall to
        // fail before it may be a redraw's `tcgetpgrp()` on a stderr that is no
        // terminal (progress.c:106-110, :146) rather than an absent subdirectory's
        // `opendir()`. Which one ran last is not modelled.
        let empty_object = corrupt.iter().any(|id| {
            loose_object_path(&repo, *id)
                .and_then(|path| std::fs::metadata(path).ok())
                .is_some_and(|meta| meta.len() == 0)
        });
        if empty_object {
            bail!("--progress is not ported for an empty loose object: the errno git appends to its `unable to mmap` line depends on the progress redraws before it");
        }
        let (loose, finish): (Vec<_>, Vec<_>) = scan_out.into_iter().partition(|(sub, _)| sub.is_some());
        let loose = loose.into_iter().filter_map(|(sub, line)| Some((sub?, line))).collect();
        if !odb_fsck_progress(&repo, opt.check_full, midx_on, pack_lists.as_ref(), loose)? {
            errors |= ERROR_OBJECT;
        }
        for (_, line) in finish {
            eprintln!("{line}");
        }
    } else {
        for (_, line) in scan_out {
            eprintln!("{line}");
        }
    }

    // ---- 3b. `--full`: verify every pack ------------------------------------
    //
    // `cmd_fsck`: after `fsck_object_dir()` over each odb, `check_full` runs
    // `verify_pack()` across `get_all_packs()` (the main object directory plus
    // every alternate), OR-ing `ERROR_PACK` into `errors_found` on failure.
    // `--connectivity-only` skips the whole object-content phase, this included.
    for line in &pack_check.lines {
        eprintln!("{line}");
    }
    if pack_check.failed {
        errors |= ERROR_PACK;
    }
    // `verify_midx()` (odb/source-packed.c:961-982) ends each scanned source's packed half
    // with a `git multi-pack-index verify --object-dir <source> --no-progress` child, run
    // whether or not the source has a midx, whose failure makes `odb_fsck()` fail and so
    // sets `ERROR_OBJECT` (builtin/fsck.c:934-935). Under `--progress` the child runs among
    // the meters, in [`odb_fsck_progress`].
    if !opt.connectivity_only && !show_progress {
        for objdir in odb_sources(&repo).into_iter().take(if opt.check_full { usize::MAX } else { 1 }) {
            if !verify_pack_companions(&repo, &objdir, pack_lists.as_ref(), midx_on, |_| ()) {
                errors |= ERROR_OBJECT;
            }
            if midx_on && !verify_midx_child(&objdir, false) {
                errors |= ERROR_OBJECT;
            }
        }
    }

    // ---- 3c. `process_refs()`: the snapshot, handled ------------------------
    //
    // `cmd_fsck` takes the head snapshot *before* the object scan and only acts
    // on it here, and `fsck_handle_ref()` opens with another `parse_object()`.
    // For an id the scan has already created that is a plain `lookup_object()`,
    // which moves it back to its home slot — so the call has to be replayed even
    // though it changes nothing about the head set.
    //
    // Every snapshotted head goes through it, whichever of the two ways it was
    // snapshotted — an explicit `<object>` in step 2 or a reference in step 2b.
    //
    // `fsck_handle_ref()` then hands the head to `mark_object()`, whose
    // `is_promisor_object()` (builtin/fsck.c:155) builds the promisor set on its
    // first call in a repository with a promisor remote (packfile.c:2781-2798):
    // `add_promisor_object()` runs over every promisor pack in pack order and
    // opens each object with `lookup_object()` (packfile.c:2733) — a lookup of
    // an object the scan already created, which moves it back to its home slot.
    let mut promisor_pass_done = !has_promisor_remote;
    if has_promisor_remote && snapshot_missed {
        // `snapshot_ref()` asks `is_promisor_object()` about a head it cannot
        // parse (builtin/fsck.c:554-555), which runs the pass before the scan
        // has created anything. That position is not replayed.
        creation_modeled = false;
        promisor_pass_done = true;
    } else if finish_asked_promisor {
        // `fsck_finish()` (builtin/fsck.c:1103-1104) asked first, about a
        // `.gitmodules`/`.gitattributes` blob it could not read (fsck.c:1336-1340),
        // before `process_refs()` (:1108) looks up any head. Its earlier reads of the
        // blobs it could read moved packs about in khash order, which is not
        // replayed, so only a single pack leaves the list order known; no head
        // has been re-read yet, so nothing else moved a pack either.
        promisor_pass_done = true;
        match &pack_lists {
            Some(lists) if lists.pack_count() < 2 => {
                for (promised, _) in lists.promisor_pass(None) {
                    state.note(promised);
                }
            }
            _ => creation_modeled = false,
        }
    } else if has_promisor_remote && heads.is_empty() {
        // With no snapshot head at all the pass runs at a reflog's or an index
        // entry's `mark_object()` instead, which is not replayed.
        creation_modeled = false;
        promisor_pass_done = true;
    }
    // A tree `snapshot_ref()` parsed keeps its buffer: under `--connectivity-only` no
    // `fsck_obj()` frees it (builtin/fsck.c:446-448).
    if opt.connectivity_only {
        for id in &heads {
            if matches!(repo.find_header(*id).map(|h| h.kind()), Ok(Kind::Tree)) {
                state.parsed_trees.insert(*id);
            }
        }
    }
    for id in heads.clone() {
        state.note(id);
        if promisor_pass_done {
            continue;
        }
        promisor_pass_done = true;
        // Between `odb_reprepare()` and here only two things read packed
        // objects through `find_pack_entry()`: `fsck_finish()`'s blob lint and
        // this head's own `parse_object()` — which reads only a tree, since
        // `fsck_obj()` freed every tree's buffer (builtin/fsck.c:444-445,
        // tree.c:208-213) while commits, tags and blobs stay parsed. The pass
        // itself sets `skip_mru_updates` (packfile.c:2573), so it leaves the
        // list alone.
        // Under `--connectivity-only` no `fsck_obj()` ran, so the tree `snapshot_ref()` parsed
        // keeps its buffer and the head's second `parse_object()` returns at once
        // (object.c:335-337), reading nothing.
        let first_is_tree = !opt.connectivity_only
            && matches!(repo.find_header(id).map(|h| h.kind()), Ok(Kind::Tree));
        let finish_read = !gitmodules_found.is_empty() || !gitattributes_found.is_empty();
        match &pack_lists {
            Some(lists)
                if !corrupt.contains(&id)
                    && !unparseable.contains_key(&id)
                    && (!finish_read || lists.pack_count() < 2) =>
            {
                // A blob `snapshot_ref()` parsed stays parsed, so the pass reads it no more
                // than it reads a parsed commit, tag or held tree.
                let mut parsed_blobs: HashSet<ObjectId> = match opt.connectivity_only {
                    true => heads
                        .iter()
                        .copied()
                        .filter(|head| matches!(repo.find_header(*head).map(|h| h.kind()), Ok(Kind::Blob)))
                        .collect(),
                    false => HashSet::new(),
                };
                for (promised, source) in lists.promisor_pass(first_is_tree.then_some(id)) {
                    state.note(promised);
                    if opt.connectivity_only {
                        let parse = PromisorParse {
                            parsed: &mut pre_parsed,
                            graph_trees: &mut graph_trees,
                            parsed_blobs: &mut parsed_blobs,
                            source,
                        };
                        promisor_parse(&repo, &mut state, &mut graph, parse, promised)?;
                    }
                }
            }
            _ => creation_modeled = false,
        }
    }

    // ---- 4. the rest of the head set ----------------------------------------
    default_refs += default_refs_snapshot;
    if opt.include_reflogs {
        errors |= collect_reflog_heads(
            &repo,
            &mut state,
            &mut heads,
            &mut names,
            &has_obj,
            &promisor,
            opt.verbose,
        )?;
    }
    if default_refs == 0 {
        eprintln!("notice: No default references");
        // git clears `show_unreachable` here: with no heads at all, everything
        // is trivially unreachable and the listing would be noise.
        opt.show_unreachable = false;
    }

    // ---- 5. index entries as heads -----------------------------------------
    if !explicit_heads || opt.keep_cache_objects {
        errors |= collect_index_heads(
            &repo,
            &mut state,
            &mut heads,
            &mut index_blobs,
            &mut names,
            None,
            opt.verbose,
        )?;
    }
    // Then every linked worktree's, in `get_worktrees()` order after the main
    // one (builtin/fsck.c:958-980); its HEAD was snapshotted with the refs and
    // its reflogs walked with every other above.
    errors |= collect_linked_worktree_heads(
        &repo,
        &mut state,
        &mut heads,
        &mut index_blobs,
        &mut names,
        &opt,
        explicit_heads,
    )?;

    // ---- 6. reachability ----------------------------------------------------
    // Each entry carries the type the reference site expected — git's
    // `lookup_tree()`/`lookup_blob()` in the parent's `fsck_walk()` — which is
    // what decides whether an unreadable object is even opened here. A head has
    // no such site.
    let mut queue: Vec<(ObjectId, Option<Kind>)> = Vec::new();
    // Each reachable object without `HAS_OBJ`, with the type its `missing` line names it
    // by (`None` for none). `check_reachable_object()` asks `has_object_pack()` about it
    // when `check_connectivity()`'s slot loop reaches it (builtin/fsck.c:246-262,
    // :341-349), after the walk's reads, and each answer from a pack moves that pack to
    // the head of its list for the next.
    let mut pack_probes: Vec<(ObjectId, Option<Kind>)> = Vec::new();
    for id in heads {
        if state.reachable.insert(id) {
            // A head reaches `mark_object()` through `mark_object_reachable()`
            // like any other object, so the promisor stop applies to it too: the
            // ref tip of a partial clone is marked REACHABLE and never enters
            // `pending`, which is why `fsck` on a `--filter=` clone reports the
            // whole history behind the tip as unreachable.
            if promisor.contains(&id) {
                continue;
            }
            // `mark_object()` sets REACHABLE and then returns on `!HAS_OBJ`
            // without a `broken link` line, because `mark_object_reachable()`
            // passes no parent (builtin/fsck.c:163-175). The object is still in
            // `obj_hash`, so `check_reachable_object()` reports it `missing` with
            // the type its head site gave it — `OBJ_BLOB` for an index entry.
            // A head the loose walk never reached is a readable object of its
            // own type, which `parse_object()`/`lookup_tree()` gave it.
            if !has_obj.contains(&id) {
                let missing_as = if index_blobs.contains(&id) {
                    Some(Kind::Blob)
                } else if unvisited.contains(&id) {
                    repo.find_header(id).ok().map(|header| header.kind())
                } else {
                    // A head `parse_object()` typed: `has_object_pack()` asks the packed source
                    // with no second read, so a multi-pack-index whose owner of the object
                    // `is_pack_valid()` refuses leaves it `missing` even where the parse's
                    // second read found a copy in another covered pack (odb/source-packed.c:48-73).
                    gix::odb::store::capture_errors(|| repo.find_header(id)).0.ok().map(|header| header.kind())
                };
                pack_probes.push((id, missing_as));
                continue;
            }
            queue.push((id, None));
        }
    }
    // `traverse_reachable()` (builtin/fsck.c:185-198): a delayed meter with no
    // total, advanced by `display_progress(progress, ++nr)` after each object
    // `object_array_pop()` hands `traverse_one_object()`, whatever that walk
    // made of it.
    let mut connectivity = crate::progress::Meter::delayed("Checking connectivity", 0, show_progress)?;
    while let Some((id, expected)) = queue.pop() {
        'traverse: {
            // A tree entry's blob, and an index entry's, is `lookup_blob()`'s object, typed
            // `OBJ_BLOB` without a read (fsck.c:383, builtin/fsck.c:778-788), and
            // `traverse_one_object()` hands it to `fsck_walk()`, whose `OBJ_BLOB` case returns
            // at once (builtin/fsck.c:174-183, fsck.c:491-492), so nothing asks the odb for it.
            // The type the object's `struct object` holds when it is popped: the reference site's,
            // or, for a head, whatever lookup typed it since (see `State::kinds`).
            let typed = expected.or_else(|| state.kinds.get(&id).copied());
            if typed == Some(Kind::Blob) || (expected.is_none() && index_blobs.contains(&id)) {
                break 'traverse;
            }
            // A commit or tag the scan parsed is walked from what that parse stored, with no
            // read (see `scan_decoded`). A head `snapshot_ref()` parsed first keeps the
            // walk's own read below.
            let scan_parse = match opt.connectivity_only || pre_parsed.contains(&id) {
                true => None,
                false => scan_decoded.get(&id),
            };
            // The type a `struct object` holds is no read of git's: the lookup that learns it
            // here reports what its read printed only when it fails, which is where git's
            // own parse reads and gives up, or below, where the walk's parse reads the object
            // (`header_lines`): that read's `packed_object_info()` prints what it cannot use, as
            // `packed_to_object_type()`'s `unknown object type`, before a loose copy answers
            // (packfile.c:1124-1129, :1380-1385).
            let mut header_lines: Vec<String> = Vec::new();
            let header = match scan_parse {
                Some((kind, _)) => Ok(*kind),
                None => {
                    let (header, lines) = gix::odb::store::capture_errors(|| repo.find_header(id));
                    match header.is_err() {
                        true => lines.iter().for_each(|line| crate::fatal::write_report("", line)),
                        false => header_lines = lines,
                    }
                    header.map(|h| h.kind())
                }
            };
            let kind = match header {
                Ok(kind) => kind,
                // The odb cannot read it. Under a full scan the object is in
                // `corrupt` and was never queued, so this is `--connectivity-only`,
                // where nothing has read it yet. `fsck_walk_blob()` reads nothing,
                // so a blob stays quiet; anything else is `parse_tree()` /
                // `parse_commit()` failing, which is where git gives up. Its own
                // diagnostic ahead of this line names the specific odb failure and
                // is not reproduced.
                Err(err) => match expected {
                    // `parse_object()` follows its failed `odb_read_object_info()` with `odb_read_object()`,
                    // which dies on an object only a pack that gave up on it holds (object.c:345-378,
                    // odb.c:597-603), flushing what stdout holds.
                    _ if expected != Some(Kind::Blob) && corrupt_packed_message(&err).is_some() => {
                        match repo.find_object(id) {
                            Ok(object) => object.kind,
                            Err(_) => break 'traverse,
                        }
                    }
                    // An object the odb lists but no read finds, as in a pack `is_pack_valid()`
                    // refuses. `fsck_walk()` hands an untyped one to `parse_object()`, whose
                    // `odb_read_object_info()` and `odb_read_object()` both miss, and then has no
                    // type to walk it as (fsck.c:487-502, object.c:345-378); a typed one is read
                    // once by `repo_parse_commit()`, `repo_parse_tree()` or `parse_tag()`, which
                    // give up with `Could not read` (commit.c:638-645, tree.c:194-199,
                    // tag.c:214-217). `traverse_reachable()` ignores the walk's failure.
                    _ if matches!(err, gix::object::find::existing::Error::NotFound { .. }) => {
                        // Each read that misses re-prepares the odb on its second pass, which
                        // re-sorts every pack list (odb.c:571-584).
                        state.pack_reads.push((None, None));
                        match typed {
                            None => {
                                // `parse_object()` opens with `lookup_object()` (object.c:335).
                                state.note(id);
                                let _ = repo.find_object(id);
                                eprintln!("error: Unknown object type for {}", names.describe(&id));
                            }
                            Some(_) => eprintln!("error: Could not read {id}"),
                        }
                        break 'traverse;
                    }
                    Some(Kind::Blob) | None => break 'traverse,
                    Some(_) => {
                        let path = loose_object_label(&repo, id)
                            .map(|p| format!(" (stored in {p})"))
                            .unwrap_or_default();
                        eprintln!("fatal: loose object {id}{path} is corrupt");
                        return Ok(ExitCode::from(128));
                    }
                },
            };
            // An untyped object is `parse_object()`d by `fsck_walk()`, which types it as the odb
            // does (fsck.c:487-488).
            let walked_as = *state.types.entry(id).or_insert(kind);
            // `fsck_walk()` walks the type the `struct object` holds (fsck.c:490-498). Its
            // `repo_parse_tree()`, `repo_parse_commit()` or `parse_tag()` reads an object not
            // parsed yet and refuses one the odb holds as another type with `error("Object %s
            // not a <type>")` (tree.c:185-204, commit.c:625-650, tag.c:207-224); the walk then
            // stops there, as it does at once for a blob.
            if walked_as != kind && !(walked_as == Kind::Tree && state.parsed_trees.contains(&id)) {
                if walked_as != Kind::Blob {
                    header_lines.iter().for_each(|line| crate::fatal::write_report("", line));
                    eprintln!("error: Object {id} not a {walked_as}");
                }
                break 'traverse;
            }
            if kind == Kind::Blob {
                break 'traverse;
            }
            // `fsck_walk_commit()` opens with `repo_parse_commit()` (fsck.c:410), which
            // returns at once for a commit `parse_object()` already parsed — a head, or
            // anything the scan read — and otherwise asks the commit-graph first
            // (commit.c:625-640). The graph's tree and parents are then what the walk
            // follows, whatever the object database says, and a corrupt edge dies.
            let parsed_already = pre_parsed.contains(&id) || (!opt.connectivity_only && has_obj.contains(&id));
            let from_graph = match kind == Kind::Commit && !parsed_already {
                true => match walk_parse_commit(&mut graph, id)? {
                    Some(parsed) => parsed,
                    // `repo_parse_commit()` failed, so `fsck_walk_commit()` returns -1 and
                    // nothing behind the commit is walked.
                    None => break 'traverse,
                },
                false => None,
            };
            // The graph parse created what it names: `fill_commit_in_graph()` each parent
            // through `insert_parent_or_die()`'s `lookup_commit()`, then `fsck_walk_commit()`
            // the tree through `get_commit_tree_in_graph()`'s `lookup_tree()`
            // (commit-graph.c:858-874, 1091-1120), ids the object database may not have.
            if let Some(parsed) = &from_graph {
                for (child, _) in parsed.children.iter().skip(1).chain(parsed.children.first()) {
                    state.note(*child);
                }
            }
            // A commit an argument's graph parse filled in looks up only its tree, the
            // first time `repo_get_commit_tree()` is asked for it.
            if let Some(tree) = graph_trees.remove(&id) {
                state.note(tree);
                state.typed.insert(tree);
            }
            // The walk's own odb reads, which move packs (see `State::pack_reads`):
            // `repo_parse_tree()` reads a tree whose buffer is not held and
            // `traverse_one_object()` frees it after (builtin/fsck.c:174-183), a commit is
            // read unless parsed or answered by the graph — whose answer
            // `GIT_COMMIT_GRAPH_PARANOIA` checks with `odb_has_object()` (commit.c:625-636)
            // — and `parse_tag()` reads a tag not parsed yet. A scan's `fsck_obj()` freed
            // every tree it checked, which clears `parsed` (builtin/fsck.c:446-448,
            // tree.c:208-213), so the walk reads each tree again. `--connectivity-only`'s
            // listing and `check_connectivity()`'s `has_object_pack()` both meet the
            // lists these reads left. A cache-tree node `parse_object()` read after the
            // scan keeps its buffer (object.c:270-283), so `parse_tree()` returns at once
            // for it (tree.c:185-189).
            let held = kind == Kind::Tree && state.parsed_trees.contains(&id);
            let reads = match kind {
                Kind::Tree => !state.parsed_trees.remove(&id),
                Kind::Commit if from_graph.is_some() => {
                    crate::setup::git_env_bool("GIT_COMMIT_GRAPH_PARANOIA", false)
                }
                Kind::Commit | Kind::Tag => !parsed_already,
                Kind::Blob => false,
            };
            if reads {
                header_lines.iter().for_each(|line| crate::fatal::write_report("", line));
                state.pack_reads.push((Some(id), None));
            }
            // Under `--connectivity-only` nothing but a head was parsed before the walk, so a
            // commit the graph did not answer is parsed here from its buffer:
            // `parse_commit_buffer()` looks up the tree, then each parent the graft leaves
            // (commit.c:545-586), and `fsck_walk_tag()`'s `parse_tag()` the tagged object
            // (tag.c:166-176). A full scan parsed every one of them already, so it looks
            // nothing up here.
            let parses_here = opt.connectivity_only
                && from_graph.is_none()
                && !parsed_already
                && matches!(kind, Kind::Commit | Kind::Tag);
            // An object `parse_object_buffer()` rejected has no links to follow:
            // `fsck_walk_commit()`/`fsck_walk_tag()` read fields the failed parse
            // never filled in. The scan above already reported it.
            let walked = match (scan_parse, from_graph) {
                (Some((_, d)), _) => Ok(Ok(d.clone())),
                (None, Some(d)) => Ok(Ok(d)),
                // The buffer a held tree's walk follows is no read of git's.
                (None, None) if held => gix::odb::store::capture_errors(|| decode(&repo, id)).0,
                // Nor is a second read of what the type lookup above read for git's one: a
                // pack entry it marked bad is passed over now, and a refused pack is
                // refused again, so the lookup's lines are that read's.
                (None, None) if reads && !header_lines.is_empty() => {
                    gix::odb::store::capture_errors(|| decode(&repo, id)).0
                }
                (None, None) => decode(&repo, id),
            };
            let decoded = match walked {
                Ok(Ok(d)) => d,
                // Rejected by `parse_object_buffer()`; the scan above reported it.
                Ok(Err(_)) => break 'traverse,
                // Readable a moment ago, unreadable now: treat it as git's
                // `parse_object()` failure, as above.
                Err(_) => {
                    let path = loose_object_label(&repo, id)
                        .map(|p| format!(" (stored in {p})"))
                        .unwrap_or_default();
                    eprintln!("fatal: loose object {id}{path} is corrupt");
                    return Ok(ExitCode::from(128));
                }
            };
            if parses_here {
                // `decode()` has already applied the graft, which is what
                // `parse_commit_buffer()` looks parents up from. A lookup that yields NULL
                // fails the parse after its `error()`s, and `fsck_walk()` returns -1 with
                // nothing behind the object walked (fsck.c:410-411, :471-472).
                let grafted = kind == Kind::Commit && repo.commit_grafts().get(&id).is_some();
                if let Err(lines) = state.lookup_links(id, kind, &decoded, grafted) {
                    lines.iter().for_each(|line| crate::fatal::write_report("", line));
                    break 'traverse;
                }
            }
            // `traverse_one_object()` is another `fsck_walk()`, so a tree whose
            // entries will not decode complains a second time — once for the scan's
            // `fsck_obj()` call and once here (builtin/fsck.c:186-195). Only the
            // scan's copy is followed by `broken links`; `traverse_reachable()`
            // folds the `-1` into its own return instead of reporting the object.
            if let Some((line, _)) = &decoded.walk_error {
                eprintln!("{line}");
            }
            // ```c
            // name = fsck_get_object_name(options, &tree->object.oid);
            // …
            // if (name && obj) fsck_put_object_name(options, &entry.oid, "%s%s/", name, entry.path);
            // ```
            //
            // (`fsck_walk_tree`, fsck.c:364-386, and `fsck_walk_commit`/`fsck_walk_tag`,
            // :413-478.) A child is named only when its parent has a name, which is
            // why a name spreads out from the head that carries one and no further.
            // The names are put *before* `options->walk()` runs, so every child of
            // one object is named before any of them is descended into.
            //
            // `fsck_walk_tree()` looks each entry up with `lookup_tree()` / `lookup_blob()`
            // first; one that yields NULL, after `object_as_type()`'s `error()`, is not named
            // and reaches `mark_object()` as NULL (fsck.c:375-388).
            let mut lookup_failed: Vec<bool> = vec![false; decoded.children.len()];
            if kind == Kind::Tree {
                for (index, (child, child_kind)) in decoded.children.iter().enumerate() {
                    if let Err(line) = state.lookup_as(*child, *child_kind) {
                        eprintln!("{line}");
                        lookup_failed[index] = true;
                    }
                }
            }
            let parent_name = names.get(&id).map(str::to_owned);
            if let Some(parent) = &parent_name {
                let mut counter = 0usize;
                for (index, (child, child_kind)) in decoded.children.iter().enumerate() {
                    if lookup_failed[index] {
                        continue;
                    }
                    match kind {
                        Kind::Tree => {
                            let path = decoded
                                .child_paths
                                .get(index)
                                .map(|p| String::from_utf8_lossy(p).into_owned())
                                .unwrap_or_default();
                            let slash = if *child_kind == Kind::Tree { "/" } else { "" };
                            names.put(*child, || format!("{parent}{path}{slash}"));
                        }
                        // `fsck_walk_commit()`: children[0] is the tree, the rest
                        // are the parents in order.
                        Kind::Commit if index == 0 => names.put(*child, || format!("{parent}:")),
                        Kind::Commit => {
                            let child = *child;
                            if counter > 0 {
                                let n = counter + 1;
                                names.put(child, || format!("{parent}^{n}"));
                            } else {
                                let (generation, prefix_len) = parent_name_suffix(parent);
                                if generation > 0 {
                                    let n = generation + 1;
                                    names.put(child, || format!("{}~{n}", &parent[..prefix_len]));
                                } else {
                                    names.put(child, || format!("{parent}^"));
                                }
                            }
                            counter += 1;
                        }
                        // `fsck_walk_tag()` hands the tagged object the tag's own name.
                        Kind::Tag => names.put(*child, || parent.clone()),
                        Kind::Blob => {}
                    }
                }
            }
            for (index, (child, child_kind)) in decoded.children.into_iter().enumerate() {
                // `fsck_walk_tree()` resolves every entry through `lookup_tree()` /
                // `lookup_blob()`, and a lookup moves a displaced object back to its
                // home slot, so the call has to be replayed here as well as in the
                // scan — which the lookups above did. `fsck_walk_commit()` and
                // `fsck_walk_tag()` follow pointers `parse_object()` already stored and
                // look nothing up, which is why only a tree's children are recorded.
                //
                // ```c
                // if (!obj) {
                //         printf_ln(_("broken link from %7s %s"), …parent…);
                //         printf_ln(_("broken link from %7s %s"),
                //                   (type == OBJ_ANY ? _("unknown") : type_name(type)),
                //                   _("unknown"));
                //         errors_found |= ERROR_REACHABLE;
                //         return 1;
                // }
                // ```
                //
                // (`mark_object()`, builtin/fsck.c:120-133.) A lookup that yielded NULL
                // reaches it with the type the entry asked for.
                if lookup_failed[index] {
                    crate::cstdio::println!(
                        "broken link from {:>7} {}\nbroken link from {:>7} unknown",
                        kind.to_string(),
                        names.describe(&id),
                        child_kind.to_string(),
                    );
                    errors |= ERROR_REACHABLE;
                    continue;
                }
                state.kinds.entry(child).or_insert(child_kind);
                // ```c
                // if (is_promisor_object(options->repo, &obj->oid))
                //         /*
                //          * Further recursion does not need to be performed on this
                //          * object since it is a promisor object …
                //          */
                //         return 0;
                // ```
                //
                // (`mark_object()`, builtin/fsck.c:155-161, after the object has
                // been marked REACHABLE.) `check_reachable_object()` (:265-267)
                // likewise says nothing about a promisor object that is missing —
                // the remote still has it, which is the whole point of the pack that
                // promised it.
                // ```c
                // if (obj->flags & REACHABLE)
                //         return 0;
                // obj->flags |= REACHABLE;
                // ```
                //
                // (`mark_object()`, builtin/fsck.c:151-153.) The guard precedes both
                // the promisor stop and the `HAS_OBJ` test, so however many parents
                // name one object it is judged — and reported — exactly once.
                if !state.reachable.insert(child) {
                    continue;
                }
                if promisor.contains(&child) {
                    continue;
                }
                // A corrupt object never got `HAS_OBJ`, so `check_reachable_object()`
                // prints `missing` for it with the type the reference site expected.
                if !has_obj.contains(&child) {
                    // ```c
                    // if (!(obj->flags & HAS_OBJ)) {
                    //         if (parent && !odb_has_object(options->repo->objects, &obj->oid,
                    //                                       ODB_HAS_OBJECT_RECHECK_PACKED)) {
                    //                 printf_ln(_("broken link from %7s %s\n"
                    //                             "              to %7s %s"), …);
                    //                 errors_found |= ERROR_REACHABLE;
                    //         }
                    //         return 1;
                    // }
                    // ```
                    //
                    // (`mark_object()`, builtin/fsck.c:163-175.) `HAS_OBJ` and
                    // `odb_has_object()` part company for exactly one shape: an
                    // object whose file is there but which the scan could not read
                    // or parse. git then prints `missing` without the pair of
                    // `broken link` lines, which is why the odb is asked again here
                    // rather than the `corrupt` set being taken as the answer.
                    // The ask is a read, and a miss re-prepares the odb.
                    let present = repo.objects.contains_recheck(&child);
                    if !present {
                        midx_retry.miss();
                    }
                    state.pack_reads.push((present.then_some(child), None));
                    if !present {
                        // `%7s` on both type names — `gix`'s `Kind` writes itself
                        // through `write_str`, which ignores a width, so the padding
                        // is applied to the rendered name instead.
                        crate::cstdio::println!(
                            "broken link from {:>7} {}\n              to {:>7} {}",
                            kind.to_string(),
                            names.describe(&id),
                            child_kind.to_string(),
                            names.describe(&child)
                        );
                        errors |= ERROR_REACHABLE;
                    }
                    // ```c
                    // if (!(obj->flags & HAS_OBJ)) {
                    //         if (is_promisor_object(repo, &obj->oid)) return;
                    //         if (has_object_pack(repo, &obj->oid))
                    //                 return; /* it is in pack - forget about it */
                    //         printf_ln(_("missing %s %s"), …);
                    // ```
                    //
                    // (`check_reachable_object()`, builtin/fsck.c:265-275.) Under
                    // `--no-full` a packed object has no `HAS_OBJ` and yet is plainly
                    // there, so the pack is consulted before anything is reported. That ask
                    // is `check_connectivity()`'s, in slot order after the walk (see
                    // `pack_probes`).
                    pack_probes.push((child, Some(child_kind)));
                    continue;
                }
                queue.push((child, Some(child_kind)));
            }
        }
        connectivity.tick();
    }
    connectivity.stop("done");

    // ---- 6a. `mark_unreachable_referents()` ---------------------------------
    //
    // ```c
    // if (connectivity_only && (show_dangling || write_lost_and_found)) {
    //         odb_for_each_object(repo->objects, NULL,
    //                             mark_unreachable_referents, repo, 0);
    // }
    // ```
    //
    // (`check_connectivity()`, builtin/fsck.c.) `--connectivity-only` never
    // opened an object, so nothing carries `USED` and every unreachable object
    // would look like the tip of its own set. This pass walks each unreachable
    // object exactly once — `fsck_walk()` parses it first, which is what creates
    // its referents in `obj_hash` — and marks what it names `USED`. Reachable
    // objects are skipped: `traverse_reachable()` has already covered them.
    if opt.connectivity_only && (opt.show_dangling || opt.write_lost_and_found) {
        // The second `odb_for_each_object()` walk stops where the first did, and
        // says so again.
        for line in loose_unopenable(&repo) {
            eprintln!("{line}");
        }
        // ```c
        // struct object *obj = lookup_object(data, oid);
        //
        // if (!obj || !(obj->flags & HAS_OBJ))
        //         return 0; /* not part of our original set */
        // if (obj->flags & REACHABLE)
        //         return 0; /* reachable objects already traversed */
        // ```
        //
        // (`mark_unreachable_referents()`, builtin/fsck.c:210-221.) The callback
        // runs once per listing, repeats included, and its `lookup_object()`
        // comes first — so every listed object, reachable or not, moves back to
        // its home slot here. A repeat of an unreachable tree is walked again,
        // since the first walk freed its buffer (:237-238); a commit or tag the
        // first walk parsed stays parsed and looks nothing up again.
        //
        // The listing is walked source by source, each loose half then packed half,
        // and the packed half's order is the pack lists' at that moment (see
        // [`ReferentsPacks`]). Unreplayed, it is `all` in one piece.
        let mut parsed_here: HashSet<ObjectId> = HashSet::new();
        let conflicts_before = state.type_conflicts;
        let mut packs_now = pack_lists.as_ref().filter(|_| listing.is_some()).map(ReferentsPacks::new);
        if let Some(packs) = &mut packs_now {
            for &(read, frozen) in &state.pack_reads {
                packs.read(read, frozen);
            }
        }
        let halves = packs_now.as_ref().map_or(1, |packs| packs.sources.len() * 2);
        let hexsz = repo.object_hash().len_in_hex();
        for half in 0..halves {
            let (source, packed) = (half / 2, half % 2 == 1);
            let ids: Vec<ObjectId> = match &packs_now {
                None => all.clone(),
                Some(packs) if packed => packs.packed_listing(source),
                Some(packs) => loose_listing(&packs.sources[source].0, hexsz).unwrap_or_default(),
            };
            let frozen = packed.then_some(source);
            for id in ids {
                state.note(id);
                if state.reachable.contains(&id) {
                    continue;
                }
                // `fsck_walk_blob()` reads nothing and names nothing; an object the
                // odb cannot type at all is read three times over and the third read
                // is fatal — see [`unreadable_unreachable_object`]. Its failed reads
                // re-prepared the odb.
                let (header, read_lines) = gix::odb::store::capture_errors(|| repo.find_header(id));
                let header = match header {
                    Ok(header) => {
                        read_lines.iter().for_each(|line| crate::fatal::write_report("", line));
                        header
                    }
                    // An object the listing names but no read finds, as in a pack `is_pack_valid()`
                    // refuses. An untyped one is asked `odb_read_object_info()` here, and
                    // `fsck_walk()` hands it on untyped to `parse_object()`, whose two reads miss as
                    // well, and then has no type to walk it as (builtin/fsck.c:227-235,
                    // fsck.c:487-502, object.c:345-378). A typed one skips the first read, and its
                    // `repo_parse_tree()`, `repo_parse_commit()` or `parse_tag()` read gives up with
                    // `Could not read` (tree.c:194-199, commit.c:638-645, tag.c:214-217); a blob is
                    // not read at all.
                    Err(gix::object::find::existing::Error::NotFound { .. }) => {
                        if state.typed.contains(&id) {
                            match state.kinds.get(&id) {
                                Some(Kind::Blob) => {}
                                Some(_) => {
                                    let _ = repo.find_object(id);
                                    eprintln!("error: Could not read {id}");
                                }
                                None => bail!(
                                    "refusing to guess the output: {id} is listed, typed by a lookup this \
                                     port does not record the type of, and unreadable"
                                ),
                            }
                        } else {
                            read_lines.iter().for_each(|line| crate::fatal::write_report("", line));
                            // `parse_object()` opens with `lookup_object()` (object.c:335).
                            state.note(id);
                            let _ = repo.find_header(id);
                            let _ = repo.find_object(id);
                            eprintln!("error: Unknown object type for {}", names.describe(&id));
                        }
                        if let Some(packs) = &mut packs_now {
                            packs.read(None, frozen);
                        }
                        continue;
                    }
                    Err(_) => {
                        read_lines.iter().for_each(|line| crate::fatal::write_report("", line));
                        if let Some(code) = unreadable_unreachable_object(&repo, id, 3) {
                            return Ok(code);
                        }
                        if let Some(packs) = &mut packs_now {
                            packs.read(None, frozen);
                        }
                        continue;
                    }
                };
                let kind = header.kind();
                // `object_as_type(obj, type, 0)` on an untyped object (builtin/fsck.c:227-232).
                state.types.entry(id).or_insert(kind);
                // `odb_read_object_info()` for an object nothing has typed yet.
                if state.typed.insert(id) {
                    if let Some(packs) = &mut packs_now {
                        packs.read(Some(id), frozen);
                    }
                }
                if kind == Kind::Blob {
                    continue;
                }
                // `repo_parse_commit()` and `parse_tag()` return at once for an object
                // already parsed, leaving only the pointers the first parse stored.
                let parsed_before = kind != Kind::Tree && (pre_parsed.contains(&id) || !parsed_here.insert(id));
                // `fsck_walk_commit()`'s `repo_parse_commit()` asks the commit-graph first, as in
                // the reachability walk above; only a head was parsed before.
                let from_graph = match kind == Kind::Commit && !parsed_before {
                    true => match walk_parse_commit(&mut graph, id)? {
                        Some(parsed) => parsed,
                        None => continue,
                    },
                    false => None,
                };
                // The walk's parse reads, as in the reachability walk: a tree every time,
                // since each walk frees its buffer (builtin/fsck.c:237-238), a commit or tag
                // the first time unless the graph answered.
                let parse_reads = match kind {
                    Kind::Tree => true,
                    Kind::Commit if from_graph.is_some() => {
                        crate::setup::git_env_bool("GIT_COMMIT_GRAPH_PARANOIA", false)
                    }
                    _ => !parsed_before,
                };
                if parse_reads {
                    if let Some(packs) = &mut packs_now {
                        packs.read(Some(id), frozen);
                    }
                }
                // As in the reachability walk, a commit an argument's graph parse filled in
                // looks up its tree now.
                if let Some(tree) = graph_trees.remove(&id) {
                    state.note(tree);
                    state.typed.insert(tree);
                }
                // The graph parse looks up the parents and then, through
                // `repo_get_commit_tree()`, the tree (commit-graph.c:858-874, 1091-1120);
                // a buffer parse the tree first (commit.c:545-586).
                let graph_order = from_graph.is_some();
                // A commit or tag that will not parse prints what `parse_commit_buffer()` or
                // `parse_tag_buffer()` prints, and stays unparsed, so the next walk of it
                // parses and prints again (commit.c:527-544, tag.c:138-202, fsck.c:471-476).
                let decoded = match from_graph.map_or_else(|| decode(&repo, id), |d| Ok(Ok(d))) {
                    Ok(Ok(decoded)) => decoded,
                    Ok(Err(failed)) => {
                        if !parsed_before {
                            if let Some(line) = failed.diagnostic {
                                eprintln!("{line}");
                            }
                            parsed_here.remove(&id);
                        }
                        continue;
                    }
                    Err(_) => continue,
                };
                let children: Vec<ObjectId> = decoded.children.iter().map(|(child, _)| *child).collect();
                // The lookups that yielded NULL, after `object_as_type()`'s `error()`: a tree
                // entry is `mark_used()`'s NULL and stays unused (fsck.c:375-388,
                // builtin/fsck.c:200-206); a commit's or tag's link fails its parse, which
                // stays undone for the next walk (see [`State::lookup_links`]).
                let mut failed: HashSet<ObjectId> = HashSet::new();
                if !parsed_before {
                    if graph_order {
                        for child in children.iter().skip(1).chain(children.first()) {
                            state.note(*child);
                        }
                    } else if kind == Kind::Tree {
                        for (child, child_kind) in &decoded.children {
                            if let Err(line) = state.lookup_as(*child, *child_kind) {
                                eprintln!("{line}");
                                failed.insert(*child);
                            }
                        }
                    } else {
                        let grafted = kind == Kind::Commit && repo.commit_grafts().get(&id).is_some();
                        if let Err(lines) = state.lookup_links(id, kind, &decoded, grafted) {
                            lines.iter().for_each(|line| crate::fatal::write_report("", line));
                            parsed_here.remove(&id);
                            continue;
                        }
                    }
                    state.typed.extend(children.iter().copied());
                    for (child, kind) in &decoded.children {
                        state.kinds.entry(*child).or_insert(*kind);
                    }
                }
                for child in children {
                    if !failed.contains(&child) {
                        state.used.insert(child);
                    }
                }
            }
        }
        // Which of two lookups of one id comes first is the listing's order.
        if state.type_conflicts > conflicts_before && listing.is_none() {
            bail!(
                "refusing to guess the output: an object is looked up as two types, and which comes \
                 first is the object listing's order, which could not be reconstructed"
            );
        }
    }

    // ---- 7. the connectivity report ----------------------------------------
    let order = SlotOrder::new(
        &state.known,
        creation_modeled.then_some(state.ops.as_slice()),
    );
    // `check_reachable_object()`'s `has_object_pack()` (packfile.c:1922-1933) runs as
    // `check_connectivity()` reaches each object in slot order (builtin/fsck.c:341-349).
    // It asks each source's `find_pack_entry()`, which walks the pack list from its head,
    // steps over a pack `is_pack_valid()` refuses, and moves the pack that answers to the
    // head (odb/source-packed.c:22-46). So which of two packs holding an object answers,
    // and whether the refused one is opened and reported first, is the list's order at
    // that moment: [`PackLists`] after `odb_reprepare()`, then every read since
    // (`State::pack_reads`), then the earlier answers here. A miss here re-prepares
    // nothing: `has_object_pack()` asks the packed source alone, with no second read.
    // `--connectivity-only`'s `printable_type()` and `--lost-found`'s writes read too, in
    // the same loop, and are not replayed; nor is an order the slots leave open.
    let probe_ids: Vec<ObjectId> = pack_probes.iter().map(|(id, _)| *id).collect();
    let mut mru = pack_lists
        .as_ref()
        .filter(|_| !opt.connectivity_only && !opt.write_lost_and_found && !order.is_ambiguous_for(&probe_ids))
        .map(ReferentsPacks::new);
    if let Some(mru) = &mut mru {
        for &(read, frozen) in &state.pack_reads {
            mru.read(read, frozen);
        }
    }
    pack_probes.sort_by_key(|(id, _)| (order.slot_of(id), *id));
    for (id, missing_as) in pack_probes {
        let (in_pack, lines) = packed_half.has(&repo, id, &pack_check.bad, mru.as_ref())?;
        if !lines.is_empty() {
            state.pack_probe_lines.insert(id, lines);
        }
        match (in_pack, missing_as, &mut mru) {
            (true, _, Some(mru)) => mru.read(Some(id), None),
            (false, Some(kind), _) => {
                state.missing.insert(id, kind);
            }
            _ => {}
        }
    }

    // `check_reachable_object()` prints `missing` for anything reachable that
    // lacks `HAS_OBJ`, which an object the scan failed to parse does.
    for (&id, &kind) in &unparseable {
        if state.reachable.contains(&id) {
            state.missing.insert(id, kind);
        }
    }

    let mut lines: Vec<(ObjectId, String)> = Vec::new();
    if !state.missing.is_empty() {
        errors |= ERROR_REACHABLE;
    }
    for (&id, &kind) in &state.missing {
        lines.push((id, format!("missing {kind} {}", names.describe(&id))));
    }
    if opt.show_unreachable || opt.show_dangling || opt.write_lost_and_found {
        for &id in &all {
            // `check_unreachable_object()` returns immediately without
            // `HAS_OBJ`, so an object the scan could not parse is silent here.
            if state.reachable.contains(&id)
                || unparseable.contains_key(&id)
                || corrupt.contains(&id)
            {
                continue;
            }
            // `check_unreachable_object()`: a shown-unreachable object returns
            // before the dangling/lost-found block, so `--unreachable` never
            // writes lost-found.
            // Under `--connectivity-only` nothing has read this object, so it
            // can still turn out to be unreadable here. `printable_type()` asks
            // `odb_read_object_info()` for an object no lookup typed, and names the
            // type it cannot learn `unknown` (builtin/fsck.c:56-70); lost-found files
            // it under `other` (:298-301). Its read's lines come out as
            // `check_object()` reaches the object.
            let (header, read_lines) = gix::odb::store::capture_errors(|| repo.find_header(id));
            let kind: Option<Kind> = match header {
                // `printable_type()` names the type the `struct object` holds, and asks the odb
                // only for an untyped one (builtin/fsck.c:56-70).
                Ok(header) => Some(state.types.get(&id).copied().unwrap_or(header.kind())),
                Err(gix::object::find::existing::Error::NotFound { .. }) => match state.kinds.get(&id) {
                    Some(&kind) if state.typed.contains(&id) => Some(kind),
                    _ => None,
                },
                Err(_) => continue,
            };
            let printable = |kind: Option<Kind>| kind.map_or_else(|| "unknown".to_owned(), |kind| kind.to_string());
            let prints = opt.show_unreachable || (!state.used.contains(&id) && opt.show_dangling);
            if prints && !state.typed.contains(&id) && !read_lines.is_empty() {
                state.pack_probe_lines.entry(id).or_default().extend(read_lines);
            }
            if opt.show_unreachable {
                lines.push((id, format!("unreachable {} {}", printable(kind), names.describe(&id))));
            } else if !state.used.contains(&id) {
                // `!USED` — the tip of an unreachable set. `dangling` printing and
                // lost-found writing are independent: `--no-dangling --lost-found`
                // still writes the files.
                if opt.show_dangling {
                    lines.push((id, format!("dangling {} {}", printable(kind), names.describe(&id))));
                }
                if opt.write_lost_and_found {
                    write_lost_found(&repo, id, kind)?;
                }
            }
        }
    }

    let mut reported: Vec<ObjectId> = lines.iter().map(|(id, _)| *id).collect();
    // `check_object()` prints its `Checking` line ahead of `check_reachable_object()`'s
    // `has_object_pack()` (builtin/fsck.c:341-349), so under `--verbose` the pack lines
    // place their objects among the walk.
    if opt.verbose {
        reported.extend(state.pack_probe_lines.keys().copied());
    }
    if order.is_ambiguous_for(&reported) {
        anyhow::bail!(
            "refusing to guess the output order: git emits these {} lines in obj_hash slot order, \
             and two of them share a collision cluster whose order depends on git's internal \
             object-creation sequence, which this port does not model",
            lines.len()
        );
    }
    lines.sort_by_key(|(id, _)| order.slot_of(id));

    if opt.verbose {
        // `check_connectivity()` announces `get_max_object_index()`, which is the
        // size of `obj_hash` rather than the number of objects in it, then walks
        // every occupied slot in order.
        eprintln!(
            "Checking connectivity ({} objects)",
            obj_hash_size(state.known.len())
        );
        let mut walked: Vec<ObjectId> = state.known.iter().copied().collect();
        walked.sort_by_key(|id| (order.slot_of(id), *id));
        for id in walked {
            eprintln!("Checking {}", names.describe(&id));
            for line in state.pack_probe_lines.get(&id).into_iter().flatten() {
                eprintln!("{line}");
            }
        }
    } else {
        let mut probed: Vec<(&ObjectId, &Vec<String>)> = state.pack_probe_lines.iter().collect();
        probed.sort_by_key(|(id, _)| (order.slot_of(id), **id));
        for line in probed.into_iter().flat_map(|(_, lines)| lines) {
            eprintln!("{line}");
        }
    }

    for (_, line) in &lines {
        crate::cstdio::println!("{line}");
    }

    // ```c
    // if (repo->settings.core_commit_graph) {
    //         …
    //         for (source = repo->objects->sources; source; source = source->next) {
    //                 …
    //                 strvec_pushl(&commit_graph_verify.args, "commit-graph",
    //                              "verify", "--object-dir", source->path, NULL);
    //                 if (show_progress)
    //                         strvec_push(&commit_graph_verify.args, "--progress");
    //                 else
    //                         strvec_push(&commit_graph_verify.args, "--no-progress");
    //                 if (run_command(&commit_graph_verify))
    //                         errors_found |= ERROR_COMMIT_GRAPH;
    //         }
    // }
    // ```
    //
    // (builtin/fsck.c:985-999, the last step of `cmd_fsck()`.) The child runs for
    // every source, alternates included, whether or not `--full` scanned them,
    // and draws its own `Verifying commits in commit graph` meter.
    if repo.config_snapshot().boolean("core.commitGraph") != Some(false) {
        for source in odb_sources(&repo) {
            let source = source.canonicalize().unwrap_or(source);
            let progress = if show_progress { "--progress" } else { "--no-progress" };
            let args = [
                OsStr::new("commit-graph"),
                OsStr::new("verify"),
                OsStr::new("--object-dir"),
                source.as_os_str(),
                OsStr::new(progress),
            ];
            if run_git_cmd(&args) != 0 {
                errors |= ERROR_COMMIT_GRAPH;
            }
        }
    }

    Ok(ExitCode::from(errors))
}

/// `verify_reverse_indices()` (odb/source-packed.c:926-959) and `verify_bitmap_files()`
/// (pack-bitmap.c:3413-3433) over the source at `objdir`: every `.rev` that exists has to load and
/// to hold what the `.idx` says, every `.bitmap` has to match its trailing checksum. `false` after
/// the `error:` lines of those that do not. `advance` is told each pack the first one is done with.
fn verify_pack_companions(
    repo: &gix::Repository,
    objdir: &Path,
    pack_lists: Option<&PackLists>,
    midx_on: bool,
    mut advance: impl FnMut(usize),
) -> bool {
    let hash = repo.object_hash();
    let dir = objdir.join("pack");
    // Each pack's `.idx`, in list order where that is known and youngest first otherwise.
    let packs: Vec<PathBuf> = match pack_lists.and_then(|l| l.sources.iter().find(|(d, _)| d == objdir)) {
        Some((_, packs)) => packs.iter().map(|p| p.index.path().to_owned()).collect(),
        None => {
            let mut found: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "idx"))
                .filter_map(|path| Some((path.with_extension("pack").metadata().ok()?.modified().ok()?, path)))
                .collect();
            found.sort_by(|a, b| b.cmp(a));
            found.into_iter().map(|(_, path)| path).collect()
        }
    };
    let mut ok = true;
    for (nr, idx) in packs.iter().enumerate() {
        let pack = loose_label_of(repo, &idx.with_extension("pack"));
        match check_reverse_index(repo, idx, hash) {
            RevIndex::Good => {}
            RevIndex::Unloadable => {
                crate::fatal::write_report("error: ", &format!("unable to load rev-index for pack '{pack}'"));
                ok = false;
            }
            RevIndex::Wrong => {
                crate::fatal::write_report("error: ", &format!("invalid rev-index for pack '{pack}'"));
                ok = false;
            }
        }
        advance(nr + 1);
    }

    // `midx_bitmap_filename()` names the midx's own checksum.
    let midx_bitmap = std::fs::read(dir.join("multi-pack-index"))
        .ok()
        .filter(|data| midx_on && data.len() > hash.len_in_bytes())
        .map(|data| {
            let checksum = ObjectId::from_bytes_or_panic(&data[data.len() - hash.len_in_bytes()..]);
            dir.join(format!("multi-pack-index-{checksum}.bitmap"))
        });
    for bitmap in midx_bitmap.into_iter().chain(packs.iter().map(|idx| idx.with_extension("bitmap"))) {
        // "It is OK to not have the file."
        let Ok(data) = std::fs::read(&bitmap) else { continue };
        if !hashfile_checksum_valid(hash, &data) {
            crate::fatal::write_report("error: ", &format!("bitmap file '{}' has invalid checksum", loose_label_of(repo, &bitmap)));
            ok = false;
        }
    }
    ok
}

/// What [`check_reverse_index`] found.
enum RevIndex {
    /// It agrees with the `.idx`, or there is none.
    Good,
    /// `load_pack_revindex_from_disk()` failed.
    Unloadable,
    /// `verify_pack_revindex()` failed.
    Wrong,
}

/// `load_revindex_from_disk()` (pack-revindex.c:206-274) of the `.rev` beside `idx`, and
/// `verify_pack_revindex()` (pack-revindex.c:325-355) of what it loaded, printing their lines.
fn check_reverse_index(repo: &gix::Repository, idx: &Path, hash: gix::hash::Kind) -> RevIndex {
    const HEADER_LEN: usize = 12;
    let Ok(index) = pack::index::File::at(idx, hash) else { return RevIndex::Unloadable };
    let path = idx.with_extension("rev");
    let Ok(data) = std::fs::read(&path) else { return RevIndex::Good };
    let num_objects = index.num_objects() as usize;
    let min_size = HEADER_LEN + 2 * hash.len_in_bytes();
    let word = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().expect("4 bytes"));
    let problem = if data.len() < min_size {
        Some("is too small".to_string())
    } else if data.len() - min_size != num_objects * 4 {
        Some("is corrupt".to_string())
    } else if &data[..4] != b"RIDX" {
        Some("has unknown signature".to_string())
    } else if word(4) != 1 {
        Some(format!("has unsupported version {}", word(4)))
    } else if !matches!(word(8), 1 | 2) {
        Some(format!("has unsupported hash id {}", word(8)))
    } else {
        None
    };
    if let Some(problem) = problem {
        crate::fatal::write_report("error: ", &format!("reverse-index file {} {problem}", loose_label_of(repo, &path)));
        return RevIndex::Unloadable;
    }

    let mut found = RevIndex::Good;
    if !hashfile_checksum_valid(hash, &data) {
        crate::fatal::write_report("error: ", &format!("invalid checksum"));
        found = RevIndex::Wrong;
    }
    let mut by_offset: Vec<u32> = (0..index.num_objects()).collect();
    by_offset.sort_by_key(|&nr| index.pack_offset_at_index(nr));
    for (i, nr) in by_offset.into_iter().enumerate() {
        let stored = word(HEADER_LEN + 4 * i);
        if nr != stored {
            crate::fatal::write_report("error: ", &format!("invalid rev-index position at {i}: {nr} != {stored}"));
            found = RevIndex::Wrong;
        }
    }
    found
}

/// `hashfile_checksum_valid()` (csum-file.c:236-253).
fn hashfile_checksum_valid(hash: gix::hash::Kind, data: &[u8]) -> bool {
    let Some(len) = data.len().checked_sub(hash.len_in_bytes()) else { return false };
    let mut hasher = gix::hash::hasher(hash);
    hasher.update(&data[..len]);
    hasher.try_finalize().is_ok_and(|got| got.as_bytes() == &data[len..])
}

/// `verify_midx()`'s child for the source at `objdir` (odb/source-packed.c:961-982):
/// whether it exited 0.
fn verify_midx_child(objdir: &Path, progress: bool) -> bool {
    let objdir = objdir.canonicalize().unwrap_or_else(|_| objdir.to_path_buf());
    let args = [
        OsStr::new("multi-pack-index"),
        OsStr::new("verify"),
        OsStr::new("--object-dir"),
        objdir.as_os_str(),
        OsStr::new(if progress { "--progress" } else { "--no-progress" }),
    ];
    run_git_cmd(&args) == 0
}

/// `run_command()` on a `git_cmd = 1` child with every stream inherited, after
/// `start_command()`'s `fflush(NULL)` (run-command.c:743). The answer is
/// `wait_or_whine()`'s: the exit status, `-1` when the child could not be
/// started, and `128 + signo` for one killed by a signal (run-command.c:574-585).
fn run_git_cmd(args: &[&OsStr]) -> i32 {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    let Ok(exe) = crate::hosted::git_exe() else {
        return -1;
    };
    let _ = std::io::stdout().flush();
    crate::cstdio::before_spawn();
    match std::process::Command::new(exe).args(args).status() {
        Ok(status) => status
            .code()
            .unwrap_or_else(|| status.signal().map_or(-1, |sig| sig + 128)),
        Err(_) => -1,
    }
}

/// The full usage block `parse-options.c` prints for `-h` and after a usage
/// error, reproduced byte-for-byte from `git fsck -h` (git 2.55.0). Ends in two
/// newlines; print with `print!`/`eprint!` (no extra terminator).
const FSCK_USAGE: &str = "usage: git fsck [--tags] [--root] [--unreachable] [--cache] [--no-reflogs]\n                [--[no-]full] [--strict] [--verbose] [--lost-found]\n                [--[no-]dangling] [--[no-]progress] [--connectivity-only]\n                [--[no-]name-objects] [--[no-]references] [<object>...]\n\n    -v, --[no-]verbose    be verbose\n    --[no-]unreachable    show unreachable objects\n    --[no-]dangling       show dangling objects\n    --[no-]tags           report tags\n    --[no-]root           report root nodes\n    --[no-]cache          make index objects head nodes\n    --[no-]reflogs        make reflogs head nodes (default)\n    --[no-]full           also consider packs and alternate objects\n    --[no-]connectivity-only\n                          check only connectivity\n    --[no-]strict         enable more strict checking\n    --[no-]lost-found     write dangling objects in .git/lost-found\n    --[no-]progress       show progress\n    --[no-]name-objects   show verbose names for reachable objects\n    --[no-]references     check reference database consistency\n\n";

/// The `fsck_opts[]` long names, in table order — the order matters because
/// `register_abbrev()` treats the first prefix hit as the candidate and any
/// later hit as the ambiguity partner. Index maps to a field in `apply()`.
const FSCK_OPTS: [&str; 14] = [
    "verbose",
    "unreachable",
    "dangling",
    "tags",
    "root",
    "cache",
    "reflogs",
    "full",
    "connectivity-only",
    "strict",
    "lost-found",
    "progress",
    "name-objects",
    "references",
];

/// Whether option parsing wants the command to proceed or to stop with a code.
enum ParseControl {
    Proceed,
    Exit(u8),
}

/// The outcome of resolving one `--long` token, mirroring `parse_long_opt`'s
/// return values.
enum LongOutcome {
    /// An option (by `FSCK_OPTS` index) with its negation state.
    Apply { idx: usize, unset: bool },
    /// A prefix matched more than one option; carries git's exact message.
    Ambiguous(String),
    /// A boolean option was given `=value`; carries the canonical name.
    TakesNoValue(&'static str),
    /// No option matched.
    Unknown,
}

/// The flags `builtin/fsck.c` keeps as file-scope statics, with git's defaults.
struct Options {
    show_unreachable: bool,
    show_dangling: bool,
    show_root: bool,
    show_tags: bool,
    include_reflogs: bool,
    connectivity_only: bool,
    check_full: bool,
    check_references: bool,
    keep_cache_objects: bool,
    name_objects: bool,
    write_lost_and_found: bool,
    verbose: bool,
    progress: Option<bool>,
    /// `--strict`: promotes every *defaulted* message-layer warning to an error.
    strict: bool,
    objects: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            show_unreachable: false,
            show_dangling: true,
            show_root: false,
            show_tags: false,
            include_reflogs: true,
            connectivity_only: false,
            check_full: true,
            check_references: true,
            keep_cache_objects: false,
            name_objects: false,
            write_lost_and_found: false,
            verbose: false,
            progress: None,
            strict: false,
            objects: Vec::new(),
        }
    }
}

impl Options {
    fn parse(&mut self, args: &[String]) -> ParseControl {
        let mut only_positionals = false;
        for a in args {
            if only_positionals {
                self.objects.push(a.clone());
                continue;
            }
            let s = a.as_str();
            if s == "--" {
                only_positionals = true;
                continue;
            }
            // `git.c` intercepts `--help` into a man page and parse-options turns
            // `-h` into the usage block; neither is reproducible past the usage
            // text, so both print it to stdout and exit 0 like `-h` does.
            // `--help-all` is a `strcmp()` of its own in `parse_options_step()`,
            // ahead of `parse_long_opt()`: it never abbreviates and never takes
            // an `=<value>`. It renders `USAGE_FULL`, the same block as `-h`
            // here, since no entry of this table is `PARSE_OPT_HIDDEN`.
            if s == "-h" || s == "--help" || s == "--help-all" {
                return ParseControl::Exit(super::show_usage_status(FSCK_USAGE));
            }
            if let Some(long) = s.strip_prefix("--") {
                match resolve_long(long) {
                    LongOutcome::Apply { idx, unset } => self.apply(idx, unset),
                    // `parse_long_opt()` reports the reason with `error()` and
                    // returns `PARSE_OPT_HELP_ERROR` (parse-options.c:578-586),
                    // which `parse_options_step()` routes to `show_usage_stderr:`
                    // — the block on stderr after its explanation, at 129.
                    LongOutcome::Ambiguous(msg) => {
                        eprintln!("{msg}");
                        eprint!("{FSCK_USAGE}");
                        return ParseControl::Exit(129);
                    }
                    LongOutcome::TakesNoValue(name) => {
                        eprintln!("error: option `{name}' takes no value");
                        return ParseControl::Exit(129);
                    }
                    LongOutcome::Unknown => {
                        eprint!("error: unknown option `{long}'\n{FSCK_USAGE}");
                        return ParseControl::Exit(129);
                    }
                }
                continue;
            }
            if s.starts_with('-') && s.len() > 1 {
                // The only short option is `-v`; every other switch is unknown.
                for c in s[1..].chars() {
                    match c {
                        'v' => self.verbose = true,
                        'h' => {
                            return ParseControl::Exit(super::show_usage_status(FSCK_USAGE));
                        }
                        _ => {
                            eprint!("error: unknown switch `{c}'\n{FSCK_USAGE}");
                            return ParseControl::Exit(129);
                        }
                    }
                }
                continue;
            }
            self.objects.push(a.clone());
        }
        ParseControl::Proceed
    }

    /// Set the field named by `FSCK_OPTS[idx]`; `unset` is the `--no-` form.
    fn apply(&mut self, idx: usize, unset: bool) {
        let on = !unset;
        match idx {
            0 => self.verbose = on,
            1 => self.show_unreachable = on,
            2 => self.show_dangling = on,
            3 => self.show_tags = on,
            4 => self.show_root = on,
            5 => self.keep_cache_objects = on,
            6 => self.include_reflogs = on,
            // `check_full` gates `verify_pack()`, ported below as a pack integrity
            // check; `check_references` gates `git refs verify`, which the vendored
            // crates do not expose, so it is tracked only so `--progress` and the
            // packs guard behave.
            7 => self.check_full = on,
            8 => self.connectivity_only = on,
            9 => self.strict = on,
            10 => self.write_lost_and_found = on,
            11 => self.progress = Some(on),
            12 => self.name_objects = on,
            13 => self.check_references = on,
            _ => unreachable!(),
        }
    }
}

/// A faithful port of `parse-options.c::parse_long_opt` restricted to the fsck
/// option table (no aliases, no argument-taking options, `PARSE_OPT_NONEG`
/// nowhere). `arg` is the token with its leading `--` already removed.
fn resolve_long(arg: &str) -> LongOutcome {
    // `is_alias()` is always false here (fsck registers no alias groups), so a
    // second abbreviation registration always makes the previous one ambiguous.
    fn register(
        abbrev: &mut Option<(usize, bool)>,
        ambiguous: &mut Option<(usize, bool)>,
        idx: usize,
        unset: bool,
    ) {
        if let Some(prev) = *abbrev {
            *ambiguous = Some(prev);
        }
        *abbrev = Some((idx, unset));
    }

    let arg_end = arg.find('=').unwrap_or(arg.len());
    let mut arg_start = arg;
    let mut unset = false;
    let mut arg_starts_with_no_no = false;
    if let Some(rest) = arg_start.strip_prefix("no-") {
        arg_start = rest;
        if let Some(rest2) = arg_start.strip_prefix("no-") {
            arg_start = rest2;
            arg_starts_with_no_no = true;
        } else {
            unset = true;
        }
    }
    // Length of the name portion of `arg_start` (`arg_end - arg_start` in C).
    let consumed = arg.len() - arg_start.len();
    let abbrev_len = arg_end.saturating_sub(consumed);

    let mut abbrev: Option<(usize, bool)> = None;
    let mut ambiguous: Option<(usize, bool)> = None;

    for (i, &long_name) in FSCK_OPTS.iter().enumerate() {
        // No fsck long name starts with "no-", so a "no-no-" argument matches
        // nothing (`else if arg_starts_with_no_no: continue`).
        if arg_starts_with_no_no {
            continue;
        }
        // Exact / consumed prefix: `skip_prefix(arg_start, long_name, &rest)`.
        if let Some(rest) = arg_start.strip_prefix(long_name) {
            if rest.starts_with('=') {
                return LongOutcome::TakesNoValue(long_name);
            } else if !rest.is_empty() {
                continue;
            } else {
                return LongOutcome::Apply { idx: i, unset };
            }
        }
        // Abbreviated? `!strncmp(long_name, arg_start, abbrev_len)`.
        if abbrev_len <= long_name.len()
            && long_name.as_bytes()[..abbrev_len] == arg_start.as_bytes()[..abbrev_len]
        {
            register(&mut abbrev, &mut ambiguous, i, unset);
        }
        // Negated and abbreviated very much? `starts_with("no-", arg)` — i.e.
        // `arg` is a prefix of "no-".
        if "no-".starts_with(arg) {
            register(&mut abbrev, &mut ambiguous, i, true);
        }
    }

    if let Some((ai, au)) = ambiguous {
        let (bi, bu) = abbrev.expect("ambiguous implies an abbrev too");
        let an = if au { "no-" } else { "" };
        let bn = if bu { "no-" } else { "" };
        return LongOutcome::Ambiguous(format!(
            "error: ambiguous option: {arg} (could be --{an}{a} or --{bn}{b})",
            a = FSCK_OPTS[ai],
            b = FSCK_OPTS[bi],
        ));
    }
    if let Some((bi, bu)) = abbrev {
        if arg_end < arg.len() {
            return LongOutcome::TakesNoValue(FSCK_OPTS[bi]);
        }
        return LongOutcome::Apply { idx: bi, unset: bu };
    }
    LongOutcome::Unknown
}

/// Everything accumulated across the passes.
#[derive(Default)]
struct State {
    /// `--connectivity-only`, whose listing creates every object it lists untyped through
    /// `lookup_unknown_object()` (builtin/fsck.c:795-803): only `typed` then says an object
    /// has a type.
    untyped_listing: bool,
    /// Every object id git's `obj_hash` would hold: present objects plus every
    /// id merely referenced by one. Drives the output ordering.
    known: HashSet<ObjectId>,
    /// Every `lookup_<type>()` git would call, in call order.
    ///
    /// The creation sequence alone does not decide `obj_hash`: `lookup_object()`
    /// moves a hit back to the slot the probe started at, so a *lookup* of an
    /// already-created object reorders the table too. Both kinds of call go
    /// through the same `lookup_<type>()` front door, so one entry per call is
    /// enough to replay the table exactly — see [`replay_obj_hash`].
    ops: Vec<ObjectId>,
    /// Objects referenced by some other object — the complement of `dangling`.
    used: HashSet<ObjectId>,
    /// Objects reachable from the head set.
    reachable: HashSet<ObjectId>,
    /// Reachable but absent, with the type expected at the reference site.
    /// Only the reachable walk fills this: `check_reachable_object()` is the
    /// only place git prints a `missing` line.
    missing: HashMap<ObjectId, Kind>,
    /// The `error:` lines `check_reachable_object()`'s `has_object_pack()` prints for a
    /// reachable object without `HAS_OBJ` (builtin/fsck.c:265-269), when an `is_pack_valid()`
    /// on the way refused a pack: printed as the report reaches the object.
    pack_probe_lines: HashMap<ObjectId, Vec<String>>,
    /// The type each walk's `lookup_tree()` / `lookup_blob()` / `lookup_commit()` /
    /// `lookup_tag()` gave an object it named (fsck.c:364-478, commit.c:545-586, tag.c:166-176),
    /// the first one winning as `object_as_type()` keeps it. A head or listed object popped
    /// after such a lookup is walked as that type rather than parsed from scratch
    /// (fsck.c:487-498), which matters only for one no read finds.
    kinds: HashMap<ObjectId, Kind>,
    /// Every odb read after `odb_reprepare()` that `find_pack_entry()` may answer, in order:
    /// `Some(id)` moves the pack holding `id` to the front of its source's list
    /// (odb/source-packed.c:38-45), `None` is a read that missed and so re-prepared every
    /// source, which re-sorts its list (odb.c:576-588, odb/source-packed.c:94-95). The second
    /// half is the source being listed when the read was made, whose packs do not move
    /// (`skip_mru_updates`, odb/source-packed.c:456-485): `add_promisor_object()` reads inside
    /// the promisor pass's listing. Under `--connectivity-only` this decides the pack order
    /// `mark_unreachable_referents()`'s listing walks; see [`ReferentsPacks`].
    pack_reads: Vec<(Option<ObjectId>, Option<usize>)>,
    /// Trees whose buffer is held, so `repo_parse_tree()` / `parse_object()` read nothing:
    /// a tree head `snapshot_ref()` parsed, or a cache-tree node, until the reachability
    /// walk frees it (builtin/fsck.c:174-183).
    parsed_trees: HashSet<ObjectId>,
    /// Ids whose `struct object` has a type, so `mark_unreachable_referents()` reads nothing
    /// to learn it (builtin/fsck.c:227-232). An unreachable object is typed only by
    /// `add_promisor_object()` or by an earlier walk of the same pass: every other typed
    /// lookup names a head or something a head reaches.
    typed: HashSet<ObjectId>,
    /// `obj->type` of every object a `lookup_commit()` / `lookup_tree()` / `lookup_blob()` /
    /// `lookup_tag()` or a parse has typed. The first type an id is looked up as is the one
    /// `obj_hash` keeps: a later `lookup_<type>()` for another type is `object_as_type()`'s
    /// `object %s is a %s, not a %s` error and a NULL (object.c:165-183), which each caller
    /// turns into its own failure — see [`State::lookup_as`]. An object only
    /// `lookup_unknown_object()` or `lookup_object()` created is `OBJ_NONE` and absent here.
    types: HashMap<ObjectId, Kind>,
    /// How many of those lookups failed. Which lookup of an id comes first is the scan's
    /// order, so a failure where that order is not reconstructed is refused.
    type_conflicts: usize,
}

impl State {
    /// `lookup_<kind>(id)`: [`note`](Self::note) it, then `object_as_type()` (object.c:165-183).
    /// An id already typed as something else yields NULL after git's `error()`, whose line
    /// is returned for the caller to print where git prints it.
    fn lookup_as(&mut self, id: ObjectId, kind: Kind) -> Result<(), String> {
        self.note(id);
        self.object_as_type(id, kind)
    }

    /// `object_as_type(obj, kind, 0)` on an object that exists: an untyped one takes `kind`,
    /// one of `kind` is returned, and any other is the error (object.c:165-183).
    fn object_as_type(&mut self, id: ObjectId, kind: Kind) -> Result<(), String> {
        match self.types.get(&id) {
            Some(&bound) if bound != kind => {
                self.type_conflicts += 1;
                Err(format!("error: object {id} is a {bound}, not a {kind}"))
            }
            Some(_) => Ok(()),
            None => {
                self.types.insert(id, kind);
                Ok(())
            }
        }
    }

    /// The links `parse_commit_buffer()` and `parse_tag_buffer()` look up, in their order: a
    /// commit's tree, then each parent the graft leaves, a tag's tagged object as its `type`
    /// header names it (commit.c:543-586, tag.c:166-183). The first lookup that yields NULL
    /// ends the parse with its `error()`, after `object_as_type()`'s; the lookups before it
    /// stay made. `grafted` is a commit `lookup_commit_graft()` found, whose parents are the
    /// graft's.
    fn lookup_links(&mut self, id: ObjectId, kind: Kind, decoded: &Decoded, grafted: bool) -> Result<(), Vec<String>> {
        for (n, &(child, child_kind)) in decoded.children.iter().enumerate() {
            if let Err(line) = self.lookup_as(child, child_kind) {
                let why = match kind {
                    Kind::Commit if n == 0 => format!("error: bad tree pointer {child} in commit {id}"),
                    Kind::Commit if grafted => format!("error: bad graft parent {child} in commit {id}"),
                    Kind::Commit => format!("error: bad parent {child} in commit {id}"),
                    _ => format!("error: bad tag pointer to {child} in {id}"),
                };
                return Err(vec![line, why]);
            }
        }
        Ok(())
    }

    /// Record one `lookup_<type>(id)` — which creates `id` when it is new and
    /// otherwise finds it. Returns whether it is new.
    fn note(&mut self, id: ObjectId) -> bool {
        self.ops.push(id);
        self.known.insert(id)
    }

    /// Undo every [`note`](Self::note) of `id` — for an id git turns out never
    /// to have looked up at all. Keeps `ops` in step with `known`, which the
    /// slot replay depends on.
    fn forget(&mut self, id: &ObjectId) {
        if self.known.remove(id) {
            self.ops.retain(|c| c != id);
        }
    }
}

/// Where in `git fsck`'s stderr a message-layer line lands.
///
/// `cmd_fsck` runs `fsck_source()` over every odb source and only then
/// `fsck_finish()`, so every finish line follows every scan line. Within the
/// scan, `for_each_loose_file_in_source()` walks the 256 subdirectories in
/// numeric order, which is the first byte of the id. Within `fsck_finish()` the
/// `.gitmodules` sweep runs before the `.gitattributes` one.
///
/// A blob a tree named `.gitmodules` is linted twice over in git — once by
/// `fsck_blob()` if the scan reaches the blob after the naming tree, once by
/// `fsck_finish()` otherwise — and `gitmodules_done` keeps it to one. Which of
/// the two happens is decided by comparing the two first bytes, so the slot is
/// derivable; a blob and its naming tree in the *same* subdirectory is the
/// unorderable case the caller refuses.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Slot {
    /// `fsck_source()`, keyed by the `.git/objects/??` subdirectory.
    Scan(u8),
    /// `fsck_finish()`'s `gitmodules_found` sweep.
    FinishGitmodules,
    /// `fsck_finish()`'s `gitattributes_found` sweep.
    FinishGitattributes,
}

/// What one decoded object contributes.
#[derive(Clone)]
struct Decoded {
    /// The objects it refers to, paired with the type expected at each site —
    /// which is what git names in a `missing <type> <oid>` line.
    children: Vec<(ObjectId, Kind)>,
    /// For a tree, the entry name behind each element of [`children`](Self::children),
    /// which `fsck_walk_tree()` appends to the tree's own name under
    /// `--name-objects` (fsck.c:375-388). Empty for every other type.
    child_paths: Vec<Vec<u8>>,
    /// A commit with no parents, which `--root` reports.
    is_root_commit: bool,
    /// `(target kind, target id, tag name)`, which `--tags` reports.
    tag: Option<(Kind, ObjectId, String)>,
    /// The message `fsck_walk_tree()`'s tree-entry decoder printed, and whether
    /// it was the `init_tree_desc_gently()` failure that makes `fsck_walk()`
    /// return `-1` — which is what `fsck_obj()` turns into `broken links`.
    walk_error: Option<(String, bool)>,
}

/// Why `parse_object_buffer()` returned NULL. git prints its own diagnostic
/// first for some failures and stays quiet for the rest, then `fsck_loose()`
/// adds `fsck_obj()`'s `object corrupt or missing` line either way.
pub(super) struct ParseFailed {
    /// The `error:` line `parse_commit_buffer()`/`parse_tag_buffer()` printed
    /// before giving up, if it printed one.
    pub(super) diagnostic: Option<String>,
}

/// `load_commit_graph_info()` for a commit `parse_object()` just parsed from the object database
/// (`parse_commit_buffer()` with `check_graph` set, commit.c:593-594). The first one loads the
/// graph, so the loader's `error()` / `warning()` lines are printed here, where git prints them;
/// a corrupt generation chunk dies.
fn commit_graph_info_now(graph: &mut ProcessGraph<'_>, id: ObjectId) -> Result<()> {
    let mut out = Vec::new();
    let result = graph.load_commit_graph_info(id, &mut out);
    for line in out {
        eprintln!("{line}");
    }
    result.map_err(crate::fatal::die)
}

/// The `obj_hash` side of one `parse_object()` call made while the arguments are
/// read. Its `lookup_object()` finds or creates the object; a call that finds it
/// parsed returns there (object.c:335-337). A parse creates the links it stores —
/// `parse_commit_buffer()` the tree and then every parent, `parse_tag_buffer()` the
/// tagged object — each with its type. A tree's entries are *not* created:
/// `parse_tree_buffer()` only keeps the buffer, and the walk decodes it later.
fn parse_object_ops(
    repo: &gix::Repository,
    state: &mut State,
    pre_parsed: &mut HashSet<ObjectId>,
    graph: &mut ProcessGraph<'_>,
    id: ObjectId,
    parses: bool,
) -> Result<Result<(), Vec<String>>> {
    state.note(id);
    if !parses {
        return Ok(Ok(()));
    }
    let kind = repo.find_header(id).map(|h| h.kind()).ok();
    // `parse_object_buffer()`'s `lookup_<type>()` of the object itself, then the lookups its
    // parse makes; a NULL from either is `parse_object()`'s (see [`State::lookup_links`]).
    if let Some(kind) = kind {
        if let Err(line) = state.object_as_type(id, kind) {
            return Ok(Err(vec![line]));
        }
    }
    if matches!(kind, Some(Kind::Commit) | Some(Kind::Tag)) {
        if let Ok(Ok(parsed)) = decode(repo, id) {
            state.typed.insert(id);
            let grafted = kind == Some(Kind::Commit) && repo.commit_grafts().get(&id).is_some();
            let linked = state.lookup_links(id, kind.expect("matched"), &parsed, grafted);
            for (child, kind) in &parsed.children {
                state.typed.insert(*child);
                state.kinds.entry(*child).or_insert(*kind);
            }
            if linked.is_err() {
                return Ok(linked);
            }
            pre_parsed.insert(id);
            if kind == Some(Kind::Commit) {
                commit_graph_info_now(graph, id)?;
            }
        }
    }
    Ok(Ok(()))
}

/// `repo_parse_commit()` from `fsck_walk_commit()` (fsck.c:410) on a commit nothing has parsed
/// yet, as far as the commit-graph answers it (commit.c:625-640): `Some(Some(_))` is the tree
/// and parents the graph holds, `Some(None)` sends the caller to the object database, and `None`
/// is a failed parse, after its `error()`. A corrupt edge dies; `die()` then flushes the stdout
/// `fsck_obj()` and `mark_object()` wrote so far, which [`crate::cstdio`] holds.
fn walk_parse_commit(graph: &mut ProcessGraph<'_>, id: ObjectId) -> Result<Option<Option<Decoded>>> {
    let mut out = Vec::new();
    let result = graph.parse_commit(id, &mut out);
    for line in out {
        eprintln!("{line}");
    }
    match result {
        Ok(GraphParse::Parsed { tree, parents }) => Ok(Some(Some(Decoded {
            children: std::iter::once((tree, Kind::Tree))
                .chain(parents.into_iter().map(|p| (p, Kind::Commit)))
                .collect(),
            child_paths: Vec::new(),
            is_root_commit: false,
            tag: None,
            walk_error: None,
        }))),
        Ok(GraphParse::NotInGraph) => Ok(Some(None)),
        Ok(GraphParse::Paranoid(line)) => {
            eprintln!("{line}");
            Ok(None)
        }
        Err(msg) => Err(crate::fatal::die(msg)),
    }
}

/// The message of a read that failed because the object is only in packs that gave up on it, the
/// answer `odb_read_object()` dies on (odb.c:597-603).
pub(crate) fn corrupt_packed_message(err: &gix::object::find::existing::Error) -> Option<String> {
    match err {
        gix::object::find::existing::Error::Find(inner) => match inner.downcast_ref::<gix::odb::store::find::Error>() {
            Some(e @ gix::odb::store::find::Error::PackedObjectCorrupt { .. }) => Some(e.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// `object.c::parse_object_buffer` for the four types, reduced to what
/// `builtin/fsck.c` uses of the result: the links `fsck_walk()` follows and the
/// two fields `--root`/`--tags` print. Blobs and trees always parse — a tree's
/// entries are only decoded later, by the walk — so only a commit or a tag can
/// fail here.
///
/// Gitlink tree entries are skipped: they name commits of a different
/// repository, which is also what git's `fsck_walk_tree()` does.
fn decode(repo: &gix::Repository, id: ObjectId) -> Result<Result<Decoded, ParseFailed>> {
    let object = repo.find_object(id)?;
    let kind = object.kind;
    Ok(parse_object_buffer(id, kind, &object.data, repo.object_hash().len_in_hex())
        .map(|decoded| apply_commit_graft(repo, id, kind, decoded)))
}

/// The graft half of `parse_commit_buffer()` (commit.c:554-590), applied to what
/// [`parse_object_buffer`] decoded from the bytes alone.
///
/// ```c
/// graft = lookup_commit_graft(r, &item->object.oid);
/// while (... !memcmp(bufptr, "parent ", 7)) {
///         ...
///         if (graft && (graft->nr_parent < 0 || !grafts_keep_true_parents))
///                 continue;
///         ...
/// }
/// if (graft)
///         for (i = 0; i < graft->nr_parent; i++)
///                 pptr = &commit_list_insert(lookup_commit(r, &graft->parent[i]), pptr)->next;
/// ```
///
/// A commit `<GIT_DIR>/info/grafts` or `<GIT_DIR>/shallow` names keeps its tree and has the
/// table's parents in place of its own `parent` lines, which were still validated by the
/// decode. `fsck` never sets `grafts_keep_true_parents` (only `pack-objects
/// --keep-true-parents` does), so the true parents are always dropped: they are neither
/// created nor marked used, a graft parent is both, and `--root` (`!commit->parents`,
/// builtin/fsck.c) names a commit grafted to no parents.
fn apply_commit_graft(repo: &gix::Repository, id: ObjectId, kind: Kind, mut decoded: Decoded) -> Decoded {
    if kind != Kind::Commit {
        return decoded;
    }
    if let Some(graft) = repo.commit_grafts().get(&id) {
        // `children[0]` is the tree `set_commit_tree()` stored before the parents.
        decoded.children.truncate(1);
        decoded.children.extend(graft.parents().iter().map(|p| (*p, Kind::Commit)));
        decoded.is_root_commit = graft.parents().is_empty();
    }
    decoded
}

/// The buffer half of [`decode`], so `receive-pack` can reuse it.
///
/// `hexsz` is git's `the_hash_algo->hexsz` — 40 in a sha1 repository, 64 in a
/// sha256 one. Every header offset below is expressed in terms of it, exactly as
/// `commit.c`/`tag.c` write them, so the same code parses either format.
fn parse_object_buffer(
    id: ObjectId,
    kind: Kind,
    data: &[u8],
    hexsz: usize,
) -> Result<Decoded, ParseFailed> {
    let mut children = Vec::new();
    let mut child_paths: Vec<Vec<u8>> = Vec::new();
    let mut is_root_commit = false;
    let mut tag = None;
    let mut walk_error = None;
    match kind {
        Kind::Commit => {
            let (tree, parents) = parse_commit_buffer(id, data, hexsz)?;
            children.push((tree, Kind::Tree));
            is_root_commit = parents.is_empty();
            children.extend(parents.into_iter().map(|p| (p, Kind::Commit)));
        }
        Kind::Tree => {
            // `parse_tree_buffer()` only hands the buffer to the tree object;
            // a malformed entry is not noticed until `fsck_walk_tree()` decodes
            // it, which is what the rest of this arm is.
            let (entries, stop) = tree_entries(data, hexsz);
            for entry in &entries {
                // `fsck_walk_tree()` canonicalizes the mode (its `tree_desc`
                // has no `TREE_DESC_RAW_MODES`) and skips gitlinks.
                let kind = match entry.mode & 0o170000 {
                    0o040000 => Kind::Tree,
                    0o120000 | 0o100000 => Kind::Blob,
                    _ => continue,
                };
                children.push((ObjectId::from_bytes_or_panic(entry.oid), kind));
                child_paths.push(entry.name.to_vec());
            }
            walk_error = match stop {
                TreeStop::End => None,
                TreeStop::AtInit(msg) => {
                    // `init_tree_desc_gently()` failed, so not one entry was
                    // walked and `fsck_walk()` reports the whole tree broken.
                    children.clear();
                    child_paths.clear();
                    Some((format!("error: {msg}"), true))
                }
                TreeStop::AtUpdate(msg) => {
                    // `tree_entry_gently()` reports end-of-tree, so the entry
                    // the advance failed on is never handed to the walker.
                    children.pop();
                    child_paths.pop();
                    Some((format!("error: {msg}"), false))
                }
            };
        }
        Kind::Tag => {
            let (target, target_kind, name) = parse_tag_buffer(id, data, hexsz)?;
            children.push((target, target_kind));
            tag = Some((target_kind, target, name));
        }
        Kind::Blob => {}
    }
    Ok(Decoded {
        children,
        child_paths,
        is_root_commit,
        tag,
        walk_error,
    })
}

/// The length of a `tree <hex>` line without its newline
/// (`the_hash_algo->hexsz + 5`), for a repository whose hex digest is `hexsz`
/// characters wide.
fn tree_entry_len(hexsz: usize) -> usize {
    hexsz + 5
}
/// The `parent <hex>` counterpart of [`tree_entry_len`]
/// (`the_hash_algo->hexsz + 7`).
fn parent_entry_len(hexsz: usize) -> usize {
    hexsz + 7
}

/// `commit.c::parse_commit_buffer`, which reads only the `tree` line and the
/// `parent` lines and leaves every other header to the message layer. Its
/// `lookup_*` failures need the process's type table, so the callers make them
/// with [`State::lookup_links`].
pub(super) fn parse_commit_buffer(
    id: ObjectId,
    data: &[u8],
    hexsz: usize,
) -> Result<(ObjectId, Vec<ObjectId>), ParseFailed> {
    let tree_entry_len = tree_entry_len(hexsz);
    let parent_entry_len = parent_entry_len(hexsz);
    let bogus = || ParseFailed { diagnostic: Some(format!("error: bogus commit object {id}")) };
    if data.len() <= tree_entry_len + 1
        || !data.starts_with(b"tree ")
        || data[tree_entry_len] != b'\n'
    {
        return Err(bogus());
    }
    let tree = ObjectId::from_hex(&data[5..tree_entry_len]).map_err(|_| ParseFailed {
        diagnostic: Some(format!("error: bad tree pointer in commit {id}")),
    })?;

    let mut at = tree_entry_len + 1;
    let mut parents = Vec::new();
    while at + parent_entry_len < data.len() && data[at..].starts_with(b"parent ") {
        let bad = || ParseFailed { diagnostic: Some(format!("error: bad parents in commit {id}")) };
        if data.len() <= at + parent_entry_len + 1 || data[at + parent_entry_len] != b'\n' {
            return Err(bad());
        }
        parents.push(ObjectId::from_hex(&data[at + 7..at + parent_entry_len]).map_err(|_| bad())?);
        at += parent_entry_len + 1;
    }
    Ok((tree, parents))
}

/// `tag.c::parse_tag_buffer`, which reads only the `object`, `type` and `tag`
/// headers. Every failure but the unknown type is silent — it returns `-1`
/// without printing. Its `bad tag pointer`, which needs the process's type table, is
/// [`State::lookup_links`]'s.
fn parse_tag_buffer(
    id: ObjectId,
    data: &[u8],
    hexsz: usize,
) -> Result<(ObjectId, Kind, String), ParseFailed> {
    let silent = || ParseFailed { diagnostic: None };
    // `hexsz + 24`: the shortest buffer that could hold all three headers.
    if data.len() < hexsz + 24 || !data.starts_with(b"object ") {
        return Err(silent());
    }
    // `object ` is 7 bytes, so the hex digest ends at `7 + hexsz` and the `type`
    // header starts one newline later.
    let object_end = 7 + hexsz;
    let target = ObjectId::from_hex(&data[7..object_end]).map_err(|_| silent())?;
    if data[object_end] != b'\n' || !data[object_end + 1..].starts_with(b"type ") {
        return Err(silent());
    }
    let after_type = &data[object_end + 6..];
    let nl = after_type.iter().position(|&b| b == b'\n').ok_or_else(silent)?;
    // `char type[20]`, so a type name of 19 characters is the longest that fits.
    if nl >= 20 {
        return Err(silent());
    }
    let target_kind = Kind::from_bytes(&after_type[..nl]).map_err(|_| ParseFailed {
        diagnostic: Some(format!(
            "error: unknown tag type '{}' in {id}",
            String::from_utf8_lossy(&after_type[..nl])
        )),
    })?;

    let rest = &after_type[nl + 1..];
    // `bufptr + 4 < tail`: a `tag ` header needs at least one more byte.
    if rest.len() <= 4 || !rest.starts_with(b"tag ") {
        return Err(silent());
    }
    let name = &rest[4..];
    let nl = name.iter().position(|&b| b == b'\n').ok_or_else(silent)?;
    Ok((target, target_kind, String::from_utf8_lossy(&name[..nl]).into_owned()))
}

/// `snapshot_refs()`'s default head set: every reference plus `HEAD`, minus
/// reflogs and the index. Returns how many heads it contributed, which is git's
/// `default_refs`.
///
/// This is the *snapshot*, and git takes it before it opens a single object —
/// which is why this runs ahead of the object scan and why the `invalid sha1
/// pointer` lines below precede the scan's. `snapshot_ref()` opens with
/// `parse_object()`, so a reference to an id that is not in the odb reports
/// against the reference and contributes no head at all, and a reference to a
/// commit or a tag creates that object's links here rather than in the scan —
/// which is what `pre_parsed` records for the scan to know.
fn collect_default_heads(
    repo: &gix::Repository,
    state: &mut State,
    heads: &mut Vec<ObjectId>,
    names: &mut ObjectNames,
    pre_parsed: &mut HashSet<ObjectId>,
    graph: &mut ProcessGraph<'_>,
    promisor: &HashSet<ObjectId>,
    errors: &mut u8,
    missed: &mut bool,
    reads: &mut Vec<ObjectId>,
    midx_retry: &mut MidxRetry,
) -> Result<usize> {
    let mut count = 0usize;
    // One `snapshot_ref()` call: `parse_object()` first, which creates the object
    // and then the links its parse stores — a commit's tree and parents, a tag's
    // target. A tree's entries are not created here; `parse_tree_buffer()` only
    // keeps the buffer. A NULL return is the *id's* problem rather than the
    // reference's: git reports it, sets `ERROR_REACHABLE`, leaves `default_refs`
    // alone and puts nothing in the snapshot — except for a promisor object,
    // which still counts as a head because the remote can produce it.
    let mut snapshot_ref = |state: &mut State,
                            heads: &mut Vec<ObjectId>,
                            pre_parsed: &mut HashSet<ObjectId>,
                            errors: &mut u8,
                            name: &str,
                            id: ObjectId|
     -> Result<usize> {
        // `parse_object()` of the null id that stands for an unresolvable ref returns
        // before any source is asked (odb.c:554-555).
        if !id.is_null() {
            midx_retry.read();
            reads.push(id);
        }
        // `parse_object()` asks `odb_read_object_info()` and, when that misses, `odb_read_object()`
        // (object.c:345-378), each a read with its second pass (odb.c:571-584): a pack
        // `is_pack_valid()` refuses is reported on every pass of both.
        let (mut present, refused) = gix::odb::store::capture_errors(|| repo.has_object(id));
        if !present && !refused.is_empty() {
            let info = repo.find_header(id).is_ok();
            present = repo.find_object(id).is_ok() && info;
        } else {
            refused.iter().for_each(|line| crate::fatal::write_report("", line));
        }
        if !present {
            // Its `lookup_object()` (object.c:335) finds an object created already and creates
            // nothing.
            if state.known.contains(&id) {
                state.note(id);
            }
            if !id.is_null() {
                midx_retry.parse_object_miss();
            }
            die_if_unreadable_loose(repo, id)?;
            *missed = true;
            if promisor.contains(&id) {
                return Ok(1);
            }
            eprintln!("error: {name}: invalid sha1 pointer {id}");
            *errors |= ERROR_REACHABLE;
            return Ok(0);
        }
        state.note(id);
        let kind = repo.find_header(id).map(|h| h.kind()).ok();
        // `parse_object()` returns an object already parsed as it stands (object.c:335-337);
        // any other goes through `parse_object_buffer()`'s `lookup_<type>()` and the lookups
        // its parse makes, and a NULL from one is this reference's `invalid sha1 pointer`
        // (builtin/fsck.c:534-556).
        let parsed_already = pre_parsed.contains(&id);
        let typed = match kind {
            Some(kind) if !parsed_already => state.object_as_type(id, kind).map_err(|line| vec![line]),
            _ => Ok(()),
        };
        let decoded = match (typed, kind) {
            (Ok(()), Some(kind @ (Kind::Commit | Kind::Tag))) if !parsed_already => match decode(repo, id) {
                Ok(Ok(parsed)) => {
                    let grafted = kind == Kind::Commit && repo.commit_grafts().get(&id).is_some();
                    state.lookup_links(id, kind, &parsed, grafted).map(|()| Some(parsed))
                }
                _ => Ok(None),
            },
            (typed, _) => typed.map(|()| None),
        };
        let decoded = match decoded {
            Ok(decoded) => decoded,
            Err(lines) => {
                lines.iter().for_each(|line| crate::fatal::write_report("", line));
                eprintln!("error: {name}: invalid sha1 pointer {id}");
                *errors |= ERROR_REACHABLE;
                return Ok(0);
            }
        };
        // ```c
        // if (obj->type != OBJ_COMMIT && is_branch(ref->name)) {
        //         error(_("%s: not a commit"), ref->name);
        //         errors_found |= ERROR_REFS;
        // }
        // ```
        //
        // (`snapshot_ref()`, builtin/fsck.c:569-572.) `is_branch()` is `HEAD` or
        // anything under `refs/heads/` (refs.c:1072-1075). The reference still
        // counts towards `default_refs` and still joins the snapshot.
        if kind != Some(Kind::Commit) && (name == "HEAD" || name.starts_with("refs/heads/")) {
            eprintln!("error: {name}: not a commit");
            *errors |= ERROR_REFS;
        }
        if decoded.is_some() {
            pre_parsed.insert(id);
            if kind == Some(Kind::Commit) {
                commit_graph_info_now(graph, id)?;
            }
        }
        heads.push(id);
        Ok(1)
    };

    // References, taking each ref's direct target rather than its fully peeled
    // one, so an annotated tag object counts as reachable in its own right.
    for reference in repo.references()?.all()? {
        // `snapshot_refs()` ignores what `refs_for_each_ref_ext()` returns
        // (builtin/fsck.c:613-614), so a reftable iterator that fails — every read of a
        // stack that would not open reports `refs->err` (refs/reftable-backend.c:824-842)
        // — just ends the walk with no refs taken.
        if let Err(err) = &reference {
            if matches!(
                err.downcast_ref::<gix::refs::file::iter::loose_then_packed::Error>(),
                Some(gix::refs::file::iter::loose_then_packed::Error::Reftable(_))
            ) {
                break;
            }
        }
        // `REFS_FOR_EACH_INCLUDE_BROKEN` (builtin/fsck.c:581-583): a loose ref whose
        // file will not parse reaches `snapshot_ref()` with the null id, which
        // `parse_object()` cannot produce, so it is `invalid sha1 pointer <null>`
        // like any other unresolvable ref.
        let mut reference = match crate::fatal::ref_walk_entry(reference)? {
            crate::fatal::RefWalkEntry::Ref(reference) => reference,
            crate::fatal::RefWalkEntry::Broken(name) => {
                count += snapshot_ref(state, heads, pre_parsed, errors, &name, ObjectId::null(repo.object_hash()))?;
                continue;
            }
            crate::fatal::RefWalkEntry::Omitted => continue,
        };
        let name = reference.name().as_bstr().to_string();
        // `ref->oid`: what the reference resolves to, a tag unpeeled. It is the null id for one the
        // store cannot resolve, a symbolic ref whose target is gone, which `parse_object()` cannot
        // produce either.
        let id = match reference.follow_to_object() {
            Ok(id) => id.detach(),
            Err(_) => ObjectId::null(repo.object_hash()),
        };
        count += snapshot_ref(state, heads, pre_parsed, errors, &name, id)?;
        // `fsck_handle_ref()` names the head with the reference it came from
        // (builtin/fsck.c:590-591). It runs over the *snapshot*, i.e. only the
        // references `snapshot_ref()` kept, and in snapshot order.
        if heads.last() == Some(&id) {
            names.put(id, || name.clone());
        }
    }

    // HEAD is a pseudo-ref and is not part of the `refs/` iteration above:
    // `snapshot_refs()` resolves it per worktree after the `for_each_ref` walk.
    if let Ok(head) = repo.head() {
        if let Some(id) = head.id() {
            let id = id.detach();
            count += snapshot_ref(state, heads, pre_parsed, errors, "HEAD", id)?;
            if heads.last() == Some(&id) {
                names.put(id, || "HEAD".to_string());
            }
        }
    }
    // Then each linked worktree's, in `get_worktrees()` order and under the name
    // `strbuf_worktree_ref()` gives it (builtin/fsck.c:616-641).
    // `refs_resolve_ref_unsafe()` with no flags yields nothing for a HEAD that
    // will not parse and the null id for an unborn branch, both skipped; a
    // detached HEAD naming an object the odb lacks goes through `snapshot_ref()`
    // like any ref, and is `invalid sha1 pointer <oid>`.
    if let Ok(worktrees) = repo.worktrees() {
        for proxy in worktrees {
            let name = format!("worktrees/{}/HEAD", proxy.id());
            let Ok(wt) = proxy.into_repo_with_possibly_inaccessible_worktree() else {
                continue;
            };
            let Some(id) = wt.head().ok().and_then(|head| head.id().map(|id| id.detach())) else {
                continue;
            };
            count += snapshot_ref(state, heads, pre_parsed, errors, &name, id)?;
            if heads.last() == Some(&id) {
                names.put(id, || name.clone());
            }
        }
    }

    Ok(count)
}

/// Reflog entries as heads: `refs_for_each_reflog(get_worktree_ref_store(wt),
/// fsck_handle_reflog, wt)` over every worktree (builtin/fsck.c:668-676), each
/// name spelt by `strbuf_worktree_ref()` and its entries read through the main
/// ref store (`fsck_handle_reflog()`, :497-508).
///
/// A reflog id that is not in the odb is an error for git (`ERROR_REACHABLE`)
/// rather than a head, and — because `fsck_handle_reflog_oid()` calls
/// `lookup_object()`, which does not create — it never enters `obj_hash`.
fn collect_reflog_heads(
    repo: &gix::Repository,
    state: &mut State,
    heads: &mut Vec<ObjectId>,
    names: &mut ObjectNames,
    has_obj: &HashSet<ObjectId>,
    promisor: &HashSet<ObjectId>,
    verbose: bool,
) -> Result<u8> {
    // `now = time(NULL)` once the refs are snapshot (:644-645): an entry dated
    // later is ignored (:485-486).
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut errors = 0u8;
    for wt in super::prune::get_worktrees(repo) {
        // What `refs_for_each_reflog()` returns is ignored as well (:672-673): a
        // reftable stack that would not open lists no reflogs, and nothing is said.
        let log_names = match wt.reflog_names(repo) {
            Err(err)
                if matches!(
                    err.downcast_ref::<gix::repository::reftable::Error>(),
                    Some(gix::repository::reftable::Error::Backend(_))
                ) =>
            {
                Vec::new()
            }
            other => other?,
        };
        for log_name in log_names {
            let name = wt.ref_name(log_name.as_ref()).to_string();
            crate::refstore::for_each_reflog_entry(repo, &name, false, |entry| {
                if now != 0 && entry.timestamp > now {
                    return std::ops::ControlFlow::Continue(());
                }
                // `fsck_handle_reflog_ent()` announces the entry before either end
                // of it is handled, null ids included.
                if verbose {
                    eprintln!("Checking reflog {}->{}", entry.old_oid, entry.new_oid);
                }
                // `fsck_handle_reflog_ent()` passes `0` for the old id's timestamp
                // and the entry's own for the new one (builtin/fsck.c:492-493), and
                // `fsck_handle_reflog_oid()` only names when that timestamp is
                // non-zero (:463-466).
                for (id, timestamp) in [(entry.old_oid, 0), (entry.new_oid, entry.timestamp)] {
                    if id.is_null() {
                        continue;
                    }
                    // ```c
                    // obj = lookup_object(repo, oid);
                    // if (obj && (obj->flags & HAS_OBJ)) { … mark_object_reachable(obj); }
                    // else if (!is_promisor_object(repo, oid)) {
                    //         error(_("%s: invalid reflog entry %s"), refname, oid_to_hex(oid));
                    //         errors_found |= ERROR_REACHABLE;
                    // }
                    // ```
                    //
                    // (`fsck_handle_reflog_oid()`, builtin/fsck.c:454-475.) This is a
                    // *lookup*, not a read: the test is whether the object-directory
                    // scan created the object and set `HAS_OBJ`, not whether the odb
                    // could produce it. `--no-full` therefore turns every reflog
                    // entry naming a packed object into an error.
                    if has_obj.contains(&id) {
                        if timestamp != 0 {
                            names.put(id, || format!("{name}@{{{timestamp}}}"));
                        }
                        state.note(id);
                        heads.push(id);
                        continue;
                    }
                    // The `lookup_object()` finds an object created without `HAS_OBJ` all the
                    // same, and moves it back to its home slot (object.c:92-118).
                    if state.known.contains(&id) {
                        state.note(id);
                    }
                    if !promisor.contains(&id) {
                        eprintln!("error: {name}: invalid reflog entry {id}");
                        errors |= ERROR_REACHABLE;
                    }
                }
                std::ops::ControlFlow::Continue(())
            })?;
        }
    }
    Ok(errors)
}

/// Index entries and cache-tree ids as heads, which is `fsck_index()`. Gitlink
/// entries are skipped, matching git's `S_ISGITLINK` guard.
fn collect_index_heads(
    repo: &gix::Repository,
    state: &mut State,
    heads: &mut Vec<ObjectId>,
    index_blobs: &mut HashSet<ObjectId>,
    names: &mut ObjectNames,
    label: Option<&str>,
    verbose: bool,
) -> anyhow::Result<u8> {
    verify_index_hdr(repo, &label.map_or_else(|| index_path_label(repo), str::to_owned))?;
    let Ok(index) = repo.index_or_empty() else {
        return Ok(0);
    };
    for entry in index.entries() {
        if entry.mode.is_submodule() {
            continue;
        }
        // `if (!blob) continue;` (builtin/fsck.c:778-781): an id something typed otherwise is
        // `object_as_type()`'s `error()` and no head.
        if let Err(line) = state.lookup_as(entry.id, Kind::Blob) {
            eprintln!("{line}");
            continue;
        }
        // `fsck_index()` reaches an index entry through `lookup_blob()`
        // (builtin/fsck.c:894-898), so the object it creates carries `OBJ_BLOB`
        // whether or not the odb has it — which is the type
        // `check_reachable_object()` names if it turns out to be missing.
        //
        // ```c
        // fsck_put_object_name(&fsck_walk_options, &obj->oid, "%s:%s",
        //                      is_current_worktree ? "" : index_path,
        //                      istate->cache[i]->name);
        // ```
        //
        // (builtin/fsck.c:900-903.) The current worktree's index contributes a
        // bare `:<path>`; a linked worktree's spells its index path first.
        let prefix = label.unwrap_or("");
        names.put(entry.id, || {
            format!("{prefix}:{}", entry.path(&index))
        });
        index_blobs.insert(entry.id);
        heads.push(entry.id);
    }
    // `fsck_index()` hands its own `index_path` to `fsck_cache_tree()`
    // (builtin/fsck.c:790-791).
    if let Some(tree) = index.tree() {
        let path = label.map_or_else(|| index_path_label(repo), str::to_owned);
        return collect_cache_tree(repo, tree, state, heads, names, &path, verbose);
    }
    Ok(0)
}

/// The header checks `read_index_from()` makes before it decodes a single entry,
/// with `verify_index_checksum` on, as `cmd_fsck()` sets it (builtin/fsck.c:955)
/// before reading each worktree's index.
///
/// ```c
/// if (mmap_size < sizeof(struct cache_header) + the_hash_algo->rawsz)
///         die(_("%s: index file smaller than expected"), path);
/// ...
/// if (verify_hdr(hdr, mmap_size) < 0)
///         goto unmap;
/// ...
/// unmap:
///         munmap((void *)mmap, mmap_size);
///         die(_("index file corrupt"));
/// ```
///
/// (`do_read_index()`, read-cache.c:2244-2255 and :2345-2347; `verify_hdr()` at
/// :1715-1743.) The trailer is checked with the repository's hash over everything
/// before it, and a null trailer — `index.skipHash` — is accepted unchecked. A
/// missing index is no index (`must_exist` is 0); any other failure to read it is
/// left to the decode that follows.
fn verify_index_hdr(repo: &gix::Repository, path: &str) -> anyhow::Result<()> {
    let Ok(data) = std::fs::read(repo.index_path()) else {
        return Ok(());
    };
    let hash = repo.object_hash();
    let rawsz = hash.len_in_bytes();
    if data.len() < 12 + rawsz {
        return Err(crate::fatal::die(format!("{path}: index file smaller than expected")));
    }
    let corrupt = |message: String| {
        eprintln!("error: {message}");
        Err(crate::fatal::die("index file corrupt"))
    };
    // `hdr->hdr_signature` is printed as read, without `ntohl()`.
    let signature: [u8; 4] = data[..4].try_into().expect("length checked above");
    if &signature != b"DIRC" {
        return corrupt(format!("bad signature 0x{:08x}", u32::from_ne_bytes(signature)));
    }
    // `INDEX_FORMAT_LB` and `INDEX_FORMAT_UB` (read-cache-ll.h).
    let version = i32::from_be_bytes(data[4..8].try_into().expect("length checked above"));
    if !(2..=4).contains(&version) {
        return corrupt(format!("bad index version {version}"));
    }
    let (body, trailer) = data.split_at(data.len() - rawsz);
    if trailer.iter().all(|b| *b == 0) {
        return Ok(());
    }
    let mut hasher = gix::hash::hasher(hash);
    hasher.update(body);
    if hasher.try_finalize()?.as_slice() != trailer {
        return corrupt("bad index file sha1 signature".into());
    }
    Ok(())
}

/// The index path as `fsck_index()` names it — git runs from the top of the
/// worktree, so its `.git/index` is the worktree-relative spelling.
fn index_path_label(repo: &gix::Repository) -> String {
    let path = repo.index_path();
    let rela = repo
        .workdir()
        .and_then(|work| path.strip_prefix(work).ok())
        .unwrap_or(path.as_path());
    rela.display().to_string()
}

/// `fsck_cache_tree()`: an entry with a valid count names a tree that is a head.
/// An invalid count (git's negative `entry_count`, gix's `None`) is skipped, but
/// its children are still walked.
///
/// ```c
/// if (0 <= it->entry_count) {
///         struct object *obj = parse_object(repo, &it->oid);
///         if (!obj) {
///                 error(_("%s: invalid sha1 pointer in cache-tree of %s"),
///                       oid_to_hex(&it->oid), index_path);
///                 errors_found |= ERROR_REFS;
///                 return 1;
///         }
///         …
/// }
/// for (i = 0; i < it->subtree_nr; i++)
///         err |= fsck_cache_tree(repo, it->down[i]->cache_tree, index_path);
/// ```
///
/// (builtin/fsck.c:821-836.) The `return 1` is taken *before* the subtree loop,
/// so a node whose id the odb cannot produce takes its children down with it.
fn collect_cache_tree(
    repo: &gix::Repository,
    tree: &gix::index::extension::Tree,
    state: &mut State,
    heads: &mut Vec<ObjectId>,
    names: &mut ObjectNames,
    index_path: &str,
    verbose: bool,
) -> anyhow::Result<u8> {
    // `fsck_cache_tree()` announces itself once per node, subtrees included, and
    // before the entry-count guard below.
    if verbose {
        eprintln!("Checking cache tree of {index_path}");
    }
    if tree.num_entries.is_some() {
        // `parse_object()` (builtin/fsck.c:705-710) asks `odb_read_object_info()` for an object
        // with no type other than blob and then `odb_read_object()` (object.c:335-378), each a
        // read with its second pass (odb.c:571-584): a pack `is_pack_valid()` refuses is
        // reported on every pass, and the miss re-prepares the odb, which re-sorts each pack
        // list. An object a scanned tree named is a typed tree already, and is read once.
        let typed = state.known.contains(&tree.id)
            && (!state.untyped_listing || state.typed.contains(&tree.id))
            && state.kinds.get(&tree.id) != Some(&Kind::Blob);
        let (mut present, refused) = gix::odb::store::capture_errors(|| repo.has_object(tree.id));
        if !present && !refused.is_empty() {
            let info = typed || repo.find_header(tree.id).is_ok();
            present = repo.find_object(tree.id).is_ok() && info;
        } else {
            refused.iter().for_each(|line| crate::fatal::write_report("", line));
        }
        if !present {
            state.pack_reads.push((None, None));
            die_if_unreadable_loose(repo, tree.id)?;
            eprintln!(
                "error: {}: invalid sha1 pointer in cache-tree of {index_path}",
                tree.id
            );
            return Ok(ERROR_REFS);
        }
        // `parse_object()` reads a tree whose buffer is not held, and keeps it. That read is
        // `odb_read_object()`'s, which dies where the data cannot be unpacked, as at an offset
        // beyond the end of the pack (object.c:368, packfile.c:620-660). A refused pack the
        // lookup above reported is refused again here; with none, what this read prints is
        // `odb_read_object_info()`'s, as the `unknown object type` of an entry
        // `packed_to_object_type()` cannot use before a loose copy answers (object.c:345-346,
        // packfile.c:1124-1129), and the entry it marked bad is passed over after.
        let mut read_kind = None;
        if !state.parsed_trees.contains(&tree.id) {
            let (object, lines) = gix::odb::store::capture_errors(|| repo.find_object(tree.id));
            if refused.is_empty() {
                lines.iter().for_each(|line| crate::fatal::write_report("", line));
            }
            read_kind = object.ok().map(|object| object.kind);
        }
        // The read hands the object to `parse_object_buffer()`, whose `lookup_<type>()` yields
        // NULL for one a lookup typed as anything else (object.c:280-315, :345-378): the same
        // `invalid sha1 pointer`, after `object_as_type()`'s `error()`, and no name.
        state.note(tree.id);
        if let Some(kind) = read_kind {
            if let Err(line) = state.object_as_type(tree.id, kind) {
                eprintln!("{line}");
                eprintln!("error: {}: invalid sha1 pointer in cache-tree of {index_path}", tree.id);
                return Ok(ERROR_REFS);
            }
        }
        // `fsck_put_object_name(&fsck_walk_options, &it->oid, ":")`
        // (builtin/fsck.c:830) — every cache-tree node, root or subtree, is
        // named with a bare colon.
        names.put(tree.id, || ":".to_string());
        if state.parsed_trees.insert(tree.id) {
            state.pack_reads.push((Some(tree.id), None));
        }
        heads.push(tree.id);
    }
    let mut errors = 0u8;
    for child in &tree.children {
        errors |= collect_cache_tree(repo, child, state, heads, names, index_path, verbose)?;
    }
    Ok(errors)
}

/// `--full`: git's `verify_pack()` over every pack `get_all_packs()` yields — the
/// main object directory first, then each alternate — see
/// [`super::pack_check`] for the port. The result is gathered before the object
/// scan, because the objects a pack could not produce never gain `HAS_OBJ` and
/// the scan must treat them as absent, and printed where git prints it, after
/// the loose objects' lines.
///
/// One ordering difference remains: git interleaves each pack's `verify_pack()`
/// lines with the message-layer findings its `fsck_obj_buffer()` callback
/// prints for the same pack's good objects, while this port prints those
/// findings with the scan and the pack's lines here.
fn verify_packs(repo: &gix::Repository) -> super::pack_check::PackCheck {
    let hash = repo.object_hash();
    let mut objdirs: Vec<PathBuf> = vec![repo.objects.store_ref().path().to_path_buf()];
    if let Ok(alts) = repo.objects.store_ref().alternate_db_paths() {
        objdirs.extend(alts);
    }

    let mut check = super::pack_check::PackCheck::default();
    for objdir in objdirs {
        let dir = objdir.join("pack");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        // `get_all_packs()` iterates a stable list; the order only sequences the
        // error lines, so a deterministic sort by name is enough.
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();

        for name in names {
            let Some(base) = name.strip_suffix(".idx") else {
                continue;
            };
            let index_path = dir.join(&name);
            let data_path = dir.join(format!("{base}.pack"));
            // `get_all_packs()` only lists a pack whose `.pack` is present next to
            // its `.idx`; a stray index is not a pack and is not verified, exactly
            // as `porcelain::prune_packed`'s `pack_indices()` skips it.
            match std::fs::metadata(&data_path) {
                Ok(md) if md.is_file() => {}
                _ => continue,
            }
            let opened = pack::index::File::at(&index_path, hash)
                .ok()
                .zip(std::fs::read(&index_path).ok())
                .zip(std::fs::read(&data_path).ok());
            let Some(((index, idx_bytes), pack_bytes)) = opened else {
                // The `.pack` exists but a file will not open/parse — a pack
                // failure in its own right, as `verify_pack()` treats an
                // unopenable pack.
                check.lines.push(format!("error: unable to open pack '{}'", data_path.display()));
                check.failed = true;
                continue;
            };
            let pack_name = loose_label_of(repo, &data_path);
            super::pack_check::verify_pack(repo, &index, &idx_bytes, &pack_bytes, &pack_name, &data_path, &mut check);
        }
    }
    check
}


/// Whether the odb has any pack, which changes git's `--progress` output.
fn has_packs(repo: &gix::Repository) -> bool {
    std::fs::read_dir(repo.common_dir().join("objects").join("pack"))
        .map(|d| {
            d.filter_map(Result::ok)
                .any(|e| e.path().extension().is_some_and(|x| x == "pack"))
        })
        .unwrap_or(false)
}

/// `has_object_pack()` (packfile.c:1922-1933): whether the packed half of any
/// source holds `id`, whatever its loose copies. It is the guard
/// `check_reachable_object()` puts in front of its `missing` line
/// (builtin/fsck.c:268-269), which only matters once something in the odb can
/// lack `HAS_OBJ`: a pack, or an alternate's loose object, under `--no-full`.
/// Every source's packs are those `add_packed_git()` lists — an `.idx` beside a
/// `.pack` that is a regular file (packfile.c:710-776) — and `bad` is
/// `mark_bad_packed_object()`'s set, which `find_pack_entry()` skips.
///
/// Each source is asked through `find_pack_entry()` with no object info
/// (odb/source-packed.c:22-46, :76-104): the multi-pack-index first, whose
/// `midx_fill_entry()` answers only once `is_pack_valid()` passes the owning pack
/// (midx.c:592-631), then every pack the multi-pack-index does not cover, through
/// `packfile_fill_entry()`'s own `is_pack_valid()` (packfile.c:1840-1866). A pack
/// that fails it is opened, and reported, again on every ask, since
/// `open_packed_git()` keeps nothing of a pack it refused; one that passes stays
/// open (packfile.c:1820-1838).
struct PackedHalf {
    sources: Vec<HalfSource>,
    /// Packs `is_pack_valid()` passed, which it answers from the open descriptor from
    /// then on.
    valid: std::cell::RefCell<HashSet<PathBuf>>,
}

struct HalfSource {
    pack_dir: PathBuf,
    /// The source's multi-pack-index: `Some(None)` for none, `None` for one
    /// [`SourceMidx::open`] does not replay, whose source is then asked only through
    /// the `.idx` files, with no `is_pack_valid()`.
    midx: Option<Option<SourceMidx>>,
    /// The packs `prepare_pack()` lists itself, each `.pack` path and its index: every
    /// pack when the multi-pack-index is not replayed.
    packs: Vec<(PathBuf, pack::index::File)>,
}

impl PackedHalf {
    fn load(repo: &gix::Repository, midx_on: bool) -> Self {
        let mut sources = Vec::new();
        for objdir in odb_sources(repo) {
            let pack_dir = objdir.join("pack");
            let midx = match midx_on {
                true => SourceMidx::open(&pack_dir, repo.object_hash()),
                false => Some(None),
            };
            let mut packs = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&pack_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.ends_with(".idx") || matches!(&midx, Some(Some(m)) if m.contains(&name)) {
                        continue;
                    }
                    if let Some(Some(pack)) = listed_pack(repo, &pack_dir, &name, false) {
                        packs.push((pack_dir.join(name).with_extension("pack"), pack.index));
                    }
                }
            }
            sources.push(HalfSource { pack_dir, midx, packs });
        }
        Self {
            sources,
            valid: Default::default(),
        }
    }

    /// Whether some source's packed half answers `id`, and the `error:` lines the
    /// `is_pack_valid()` calls on the way printed. When `id` is in more than one pack
    /// outside a multi-pack-index and `is_pack_valid()` refuses one of them, the answer
    /// and the packs opened on the way are the order of the source's list: `mru` is
    /// that list as it stands, and `Err` is returned without it.
    fn has(
        &self,
        repo: &gix::Repository,
        id: ObjectId,
        bad: &HashSet<ObjectId>,
        mru: Option<&ReferentsPacks<'_>>,
    ) -> Result<(bool, Vec<String>)> {
        let mut lines = Vec::new();
        if bad.contains(&id) {
            return Ok((false, lines));
        }
        let store = repo.objects.store_ref();
        let mut pack_is_valid = |path: &Path, index: Option<&pack::index::File>, lines: &mut Vec<String>| {
            if self.valid.borrow().contains(path) {
                return true;
            }
            let (valid, printed) = gix::odb::store::capture_errors(|| store.is_pack_valid(path, index));
            lines.extend(printed);
            if valid {
                self.valid.borrow_mut().insert(path.to_owned());
            }
            valid
        };
        for (nth, source) in self.sources.iter().enumerate() {
            let Some(midx) = &source.midx else {
                if source.packs.iter().any(|(_, index)| index.lookup(id).is_some()) {
                    return Ok((true, lines));
                }
                continue;
            };
            if let Some(owner) = midx.as_ref().and_then(|m| m.owner(id).map(|n| m.pack_name(n))) {
                let path = source.pack_dir.join(owner).with_extension("pack");
                if pack_is_valid(&path, None, &mut lines) {
                    return Ok((true, lines));
                }
            }
            let mut holders: Vec<&(PathBuf, pack::index::File)> =
                source.packs.iter().filter(|(_, index)| index.lookup(id).is_some()).collect();
            if holders.len() > 1 {
                let valid: Vec<bool> = holders
                    .iter()
                    .map(|(path, index)| {
                        let (valid, _) = gix::odb::store::capture_errors(|| store.is_pack_valid(path, Some(index)));
                        valid
                    })
                    .collect();
                let listed = mru.and_then(|mru| mru.sources.get(nth)).map(|(_, packs)| {
                    let at = |path: &Path| packs.iter().position(|pack| pack.index.path().with_extension("pack") == path);
                    holders.iter().map(|(path, _)| at(path)).collect::<Option<Vec<usize>>>()
                });
                if let Some(Some(at)) = listed {
                    let mut by_list: Vec<(usize, &(PathBuf, pack::index::File))> = at.into_iter().zip(holders).collect();
                    by_list.sort_by_key(|(at, _)| *at);
                    holders = by_list.into_iter().map(|(_, holder)| holder).collect();
                } else if valid.contains(&true) && valid.contains(&false) {
                    bail!(
                        "refusing to guess the output: {id} is in {} packs of {}, and which of them \
                         has_object_pack() opens first is the order of git's most-recently-used pack list",
                        holders.len(),
                        source.pack_dir.display()
                    );
                }
            }
            for (path, index) in holders {
                if pack_is_valid(path, Some(index), &mut lines) {
                    return Ok((true, lines));
                }
            }
        }
        Ok((false, lines))
    }
}


/// Whether any odb source's pack index lists `id`, loose copies aside.
fn in_pack_index(repo: &gix::Repository, id: ObjectId) -> bool {
    odb_sources(repo).into_iter().any(|objdir| {
        std::fs::read_dir(objdir.join("pack")).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.path().extension().is_some_and(|x| x == "idx")
                    && pack::index::File::at(e.path(), repo.object_hash())
                        .is_ok_and(|index| index.lookup(id).is_some())
            })
        })
    })
}

/// Whether `id` exists as a loose object in any odb source — which decides
/// whether git found it through `fsck_object_dir()` or through `verify_pack()`,
/// and so which error bit its messages set.
fn is_loose(repo: &gix::Repository, id: ObjectId) -> bool {
    let hex = id.to_hex().to_string();
    odb_sources(repo)
        .into_iter()
        .any(|objdir| objdir.join(&hex[..2]).join(&hex[2..]).is_file())
}

/// The loose object file backing `id`, in the odb source that holds it. `None`
/// when the object is not loose — git reaches those through `verify_pack()`,
/// which reports differently.
fn loose_object_path(repo: &gix::Repository, id: ObjectId) -> Option<PathBuf> {
    let hex = id.to_hex().to_string();
    odb_sources(repo)
        .into_iter()
        .map(|objdir| objdir.join(&hex[..2]).join(&hex[2..]))
        .find(|p| p.is_file())
}

/// The path `fsck_loose()` names in its diagnostics, as [`loose_object_path`]
/// spells it.
///
/// git chdirs to the top of the worktree during setup, so its object directory
/// is `.git/objects` for an ordinary repository; the workdir prefix is stripped
/// here to reproduce that spelling from an absolute path.
fn loose_object_label(repo: &gix::Repository, id: ObjectId) -> Option<String> {
    let full = loose_object_path(repo, id)?;
    Some(loose_label_of(repo, &full))
}

/// `mark_unreachable_referents()` meeting an object the odb lists but cannot
/// read: the diagnostics git prints, and `ExitCode::from(128)` when the last of
/// its reads dies. `None` when the object turns out to be readable after all.
///
/// Three reads, because three callers ask in a row and none of them caches a
/// failure:
///
/// 1. `mark_unreachable_referents()` itself, for the type
///    (`odb_read_object_info`);
/// 2. `fsck_walk()`, which parses an `OBJ_NONE` object before dispatching on its
///    type — `parse_object()` asks for the type again;
/// 3. `parse_object()`'s `odb_read_object()`, which for a loose object that
///    exists and will not inflate ends in
///    `die(_("loose object %s (stored in %s) is corrupt"))`.
///
/// Each read prints zlib's complaint and then `unable to unpack %s header`
/// naming the **oid** — `read_loose_object()`'s scan-time walk is the one that
/// names the file instead (see [`read_loose_object`]).
///
/// `reads` is how many of them the caller makes: three from the unreachable-object walk, two from
/// `snapshot_ref()`'s `parse_object()` of an explicit `<object>` argument (the type probe in
/// front of it only `lstat()`s).
fn unreadable_unreachable_object(
    repo: &gix::Repository,
    id: ObjectId,
    reads: usize,
) -> Option<ExitCode> {
    let corrupt = corrupt_loose_object(repo, id)?;
    for _ in 0..if corrupt.body { 1 } else { reads } {
        for line in &corrupt.errors {
            eprintln!("{line}");
        }
    }
    eprintln!("fatal: {}", corrupt.fatal);
    Some(ExitCode::from(128))
}

/// What reading a loose object that exists but will not inflate prints: the
/// `error:` lines of one read, which every further read repeats, and the
/// `die()` message `odb_read_object()` ends in.
pub(super) struct CorruptLoose {
    /// One read's `error:` lines, `error: ` prefix included.
    pub(super) errors: Vec<String>,
    /// The message `die()` prints after `fatal: `.
    pub(super) fatal: String,
    /// The header reads and the contents do not, so only a read of the contents prints `errors`.
    pub(super) body: bool,
}

/// The read of `id` that `OBJECT_INFO_DIE_IF_CORRUPT` turns into a `die()`, for a
/// loose object that exists and will not inflate (see
/// [`unreadable_unreachable_object`]). `None` when the object reads after all,
/// or is not loose.
pub(super) fn corrupt_loose_object(repo: &gix::Repository, id: ObjectId) -> Option<CorruptLoose> {
    let path = loose_object_path(repo, id)?;
    let map = std::fs::read(&path).ok()?;
    let mut diag: Vec<String> = Vec::new();
    let mut body = false;
    // `read_object_info_from_path()` refuses an empty file before it inflates
    // anything, naming the file (odb/source-loose.c:138-143).
    if map.is_empty() {
        diag.push(format!("error: object file {} is empty", loose_label_of(repo, &path)));
    } else {
        let mut z = gix::zlib::Decompress::new();
        let mut hdr = [0u8; MAX_HEADER_LEN];
        match unpack_loose_header(&mut z, &map, &mut hdr, &mut diag) {
            // A header that parses to no known type dies on the first read,
            // before anything is printed (odb/source-loose.c:166-172).
            LooseHeader::Ok => match parse_loose_header(&hdr) {
                Some((None, _)) => {
                    return Some(CorruptLoose { errors: Vec::new(), fatal: "invalid object type".into(), body: false });
                }
                // `unpack_loose_rest()` (odb/source-loose.c:174-180).
                Some((Some(_), size)) => {
                    if unpack_loose_rest(&mut z, &map, &hdr, size, id, &mut diag).is_some() {
                        return None;
                    }
                    body = true;
                }
                None => diag.push(format!("error: unable to parse {id} header")),
            },
            LooseHeader::Bad => diag.push(format!("error: unable to unpack {id} header")),
            LooseHeader::TooLong => diag.push(format!(
                "error: header for {id} too long, exceeds {MAX_HEADER_LEN} bytes"
            )),
        }
    }
    Some(CorruptLoose {
        errors: diag,
        fatal: format!("loose object {id} (stored in {}) is corrupt", loose_label_of(repo, &path)),
        body,
    })
}

/// `odb_read_object()` (odb.c:737-752): the object, or `None` when no source holds it. One that
/// exists and cannot be read prints its `error:` lines and comes back as the message of the
/// `die()` that `OBJECT_INFO_DIE_IF_CORRUPT` makes of it (odb.c:597-605).
pub(super) fn read_object_or_die<'r>(repo: &'r gix::Repository, id: ObjectId) -> Result<Option<gix::Object<'r>>, String> {
    if let Ok(object) = repo.find_object(id) {
        return Ok(Some(object));
    }
    match corrupt_loose_object(repo, id) {
        Some(corrupt) => {
            corrupt.errors.iter().for_each(|line| crate::fatal::write_report("", line));
            Err(corrupt.fatal)
        }
        None => match die_if_unreadable_loose(repo, id) {
            Ok(()) => Ok(None),
            Err(err) => Err(err.to_string()),
        },
    }
}

/// `odb_read_object_info()` (odb.c:715-735): the type, or `None` after the `error:` lines of a
/// source that holds the object and cannot read its header.
pub(super) fn read_type(repo: &gix::Repository, id: ObjectId) -> Option<Kind> {
    if let Ok(header) = repo.find_header(id) {
        return Some(header.kind());
    }
    if let Some(corrupt) = corrupt_loose_object(repo, id).filter(|corrupt| !corrupt.body) {
        corrupt.errors.iter().for_each(|line| crate::fatal::write_report("", line));
    }
    None
}

/// `parse_object()` of an id the odb does not produce, when a loose file for it
/// exists but cannot be opened (an unreadable fan-out directory, say).
///
/// `parse_object_with_flags()` first asks `odb_read_object_info(…, NULL)`
/// (object.c:345-346), whose loose read only `lstat()`s and fails silently
/// (odb/source-loose.c:100-107). `odb_read_object()` then reads with
/// `OBJECT_INFO_DIE_IF_CORRUPT`: each source's `git_open()` that fails with an
/// errno other than `ENOENT` prints `unable to open loose object %s`
/// (odb/source-loose.c:121-129), once on the first read and once on the second
/// (odb.c:574-585), and the first failure's message becomes the die
/// (odb.c:597-605, odb/source-loose.c:196-198).
fn die_if_unreadable_loose(repo: &gix::Repository, id: ObjectId) -> anyhow::Result<()> {
    let hex = id.to_hex().to_string();
    let failing: Vec<(PathBuf, std::io::Error)> = odb_sources(repo)
        .into_iter()
        .map(|objdir| objdir.join(&hex[..2]).join(&hex[2..]))
        .filter_map(|path| match std::fs::File::open(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Some((path, err)),
            _ => None,
        })
        .collect();
    let Some((first, _)) = failing.first() else {
        return Ok(());
    };
    for _ in 0..2 {
        for (_, err) in &failing {
            eprintln!("error: unable to open loose object {id}: {}", super::config::errno_text(err));
        }
    }
    Err(crate::fatal::die(format!(
        "loose object {id} (stored in {}) is corrupt",
        loose_label_of(repo, first)
    )))
}

/// See [`loose_object_label`].
fn loose_label_of(repo: &gix::Repository, full: &Path) -> String {
    let rela = repo
        .workdir()
        .and_then(|work| full.strip_prefix(work).ok())
        .unwrap_or(full);
    rela.display().to_string()
}

/// `object-file.h`'s `MAX_HEADER_LEN` — the `<type> <size>\0` buffer
/// `unpack_loose_header()` inflates into.
pub(super) const MAX_HEADER_LEN: usize = 32;

/// `object-file.c`'s `enum unpack_loose_header_result`.
pub(super) enum LooseHeader {
    /// The whole `<type> <size>\0` header landed in the buffer.
    Ok,
    /// zlib refused the stream.
    Bad,
    /// The header is longer than [`MAX_HEADER_LEN`].
    TooLong,
}

/// `git-zlib.c::zerr_to_string` over the error codes `gix-zlib` distinguishes.
fn zerr_to_string(e: &gix::zlib::DecompressError) -> &'static str {
    use gix::zlib::DecompressError as E;
    match e {
        E::InsufficientMemory => "out of memory",
        E::NeedDict => "needs dictionary",
        E::DataError => "data stream error",
        E::StreamError => "stream consistency error",
    }
}

/// `git-zlib.c::git_inflate`'s diagnostic for a status below `Z_OK`.
///
/// `stream` is the whole zlib stream, which the message is read from.
pub(super) fn inflate_error_line(stream: &[u8], e: &gix::zlib::DecompressError) -> String {
    format!(
        "error: inflate: {} ({})",
        zerr_to_string(e),
        gix::zlib::Decompress::stream_error_message(stream).unwrap_or("no message")
    )
}

/// `object-file.c::unpack_loose_header`: one `git_inflate()` of the mapped file
/// into a [`MAX_HEADER_LEN`] buffer, which either contains the terminating NUL
/// or does not. Appends `git_inflate()`'s own line to `diag` when zlib errors.
pub(super) fn unpack_loose_header(
    z: &mut gix::zlib::Decompress,
    map: &[u8],
    hdr: &mut [u8; MAX_HEADER_LEN],
    diag: &mut Vec<String>,
) -> LooseHeader {
    let status = match z.decompress(map, hdr, gix::zlib::FlushDecompress::None) {
        Ok(s) => s,
        Err(e) => {
            diag.push(inflate_error_line(map, &e));
            return LooseHeader::Bad;
        }
    };
    // `if (status != Z_OK && status != Z_STREAM_END) return ULHR_BAD;`
    if matches!(status, gix::zlib::Status::BufError) {
        return LooseHeader::Bad;
    }
    let produced = z.total_out() as usize;
    if hdr[..produced].contains(&0) {
        LooseHeader::Ok
    } else {
        LooseHeader::TooLong
    }
}

/// `object-file.c::parse_loose_header`: `<type> <size>\0` by hand, refusing a
/// non-canonical decimal size. `None` is the function's `-1`; the type is `None`
/// when the format is valid but the type name is not (`OBJ_BAD`).
fn parse_loose_header(hdr: &[u8]) -> Option<(Option<Kind>, usize)> {
    let space = hdr.iter().position(|&c| c == b' ' || c == 0)?;
    if hdr[space] != b' ' {
        return None;
    }
    let kind = Kind::from_bytes(&hdr[..space]).ok();

    let rest = &hdr[space + 1..];
    let mut at = 0usize;
    let mut size = usize::from(*rest.first()? & 0xff);
    size = size.checked_sub(usize::from(b'0'))?;
    if size > 9 {
        return None;
    }
    at += 1;
    if size != 0 {
        while let Some(&c) = rest.get(at) {
            if !c.is_ascii_digit() {
                break;
            }
            at += 1;
            size = size.checked_mul(10)?.checked_add(usize::from(c - b'0'))?;
        }
    }
    // "The length must be followed by a zero byte".
    if *rest.get(at)? != 0 {
        return None;
    }
    Some((kind, size))
}

/// `object-file.c::unpack_loose_rest`: the body bytes already sitting in the
/// header buffer, plus however much more zlib yields, checked for a clean
/// `Z_STREAM_END` and for no trailing input.
fn unpack_loose_rest(
    z: &mut gix::zlib::Decompress,
    map: &[u8],
    hdr: &[u8; MAX_HEADER_LEN],
    size: usize,
    id: ObjectId,
    diag: &mut Vec<String>,
) -> Option<Vec<u8>> {
    let header_len = hdr.iter().position(|&c| c == 0)? + 1;
    let mut buf = vec![0u8; size];
    let mut bytes = (z.total_out() as usize - header_len).min(size);
    buf[..bytes].copy_from_slice(&hdr[header_len..header_len + bytes]);

    let mut status = gix::zlib::Status::Ok;
    while matches!(status, gix::zlib::Status::Ok) {
        let (before_in, before_out) = (z.total_in() as usize, z.total_out() as usize);
        match z.decompress(
            &map[before_in..],
            &mut buf[bytes..],
            gix::zlib::FlushDecompress::Finish,
        ) {
            Ok(s) => status = s,
            Err(e) => {
                diag.push(inflate_error_line(map, &e));
                break;
            }
        }
        bytes += z.total_out() as usize - before_out;
        // zlib cannot make progress on an exhausted stream; C's `avail_in`/
        // `avail_out` bookkeeping ends the loop through `Z_BUF_ERROR` instead.
        if z.total_in() as usize == before_in && z.total_out() as usize == before_out {
            break;
        }
    }

    if !matches!(status, gix::zlib::Status::StreamEnd) {
        diag.push(format!("error: corrupt loose object '{id}'"));
        return None;
    }
    if (z.total_in() as usize) < map.len() {
        diag.push(format!("error: garbage at end of loose object '{id}'"));
        return None;
    }
    Some(buf)
}

/// `object-file.c::read_loose_object` as `fsck_loose()` uses it, followed by
/// `fsck_loose()`'s own two messages. `Ok` is the object's type and contents;
/// `Err` is every `error:` line git would have printed, in order, so the caller
/// can place them in the object-directory scan's output slot instead of
/// printing them where they were produced.
///
/// The one branch not ported is the streaming one: git checks a blob larger
/// than `core.bigFileThreshold` with `check_stream_oid()` rather than holding
/// it in memory, which only changes which of `corrupt loose object` /
/// `garbage at end of loose object` / `hash mismatch for <path>` it prints
/// ahead of the identical `object corrupt or missing` line below.
fn read_loose_object(path: &Path, label: &str, id: ObjectId) -> Result<(Kind, Vec<u8>), Vec<String>> {
    let mut diag: Vec<String> = Vec::new();
    // `fsck_loose()` reports `object corrupt or missing` for every failure that
    // did not produce contents whose hash disagrees with the file's name.
    let corrupt_or_missing = || format!("error: {id}: object corrupt or missing: {label}");

    let map = match std::fs::read(path) {
        Ok(m) => m,
        Err(e) => {
            diag.push(format!("error: unable to mmap {label}: {}", strerror(&e)));
            diag.push(corrupt_or_missing());
            return Err(diag);
        }
    };
    // `map_fd()`: "mmap() is forbidden on empty files", so an empty object file
    // is reported and mapped to NULL (object-file.c:163-170), which
    // `read_loose_object()` then reports again through `error_errno()`
    // (:1207-1213). Nothing between the two sets `errno` — `git_open()`,
    // `fstat()` and `close()` all succeed — so the suffix is the one an earlier
    // failed lookup left behind, and every probe before the scan that fails at
    // all (an absent `packed-refs`, `info/alternates`, `objects/??`
    // subdirectory, …) fails with `ENOENT`.
    if map.is_empty() {
        diag.push(format!("error: object file {label} is empty"));
        diag.push(format!(
            "error: unable to mmap {label}: {}",
            strerror(&std::io::Error::from_raw_os_error(libc::ENOENT))
        ));
        diag.push(corrupt_or_missing());
        return Err(diag);
    }

    let mut z = gix::zlib::Decompress::new();
    let mut hdr = [0u8; MAX_HEADER_LEN];
    match unpack_loose_header(&mut z, &map, &mut hdr, &mut diag) {
        LooseHeader::Ok => {}
        LooseHeader::Bad | LooseHeader::TooLong => {
            diag.push(format!("error: unable to unpack header of {label}"));
            diag.push(corrupt_or_missing());
            return Err(diag);
        }
    }

    let Some((kind, size)) = parse_loose_header(&hdr) else {
        diag.push(format!("error: unable to parse header of {label}"));
        diag.push(corrupt_or_missing());
        return Err(diag);
    };
    let Some(kind) = kind else {
        let name = String::from_utf8_lossy(&hdr[..hdr.iter().position(|&c| c == 0).unwrap_or(0)])
            .into_owned();
        diag.push(format!("error: unable to parse type from header '{name}' of {label}"));
        diag.push(corrupt_or_missing());
        return Err(diag);
    };

    let Some(contents) = unpack_loose_rest(&mut z, &map, &hdr, size, id, &mut diag) else {
        diag.push(format!("error: unable to unpack contents of {label}"));
        diag.push(corrupt_or_missing());
        return Err(diag);
    };

    // `read_loose_object()` leaves the hash comparison to its caller, which is
    // the one failure that gets `fsck_loose()`'s other message.
    match gix::objs::compute_hash(id.kind(), kind, &contents) {
        Ok(real) if real == id => Ok((kind, contents)),
        Ok(real) => Err(vec![format!("error: {real}: hash-path mismatch, found at: {label}")]),
        Err(_) => Err(vec![corrupt_or_missing()]),
    }
}

/// `strerror(errno)`, which is what git's `error_errno()` appends.
fn strerror(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }
            .to_string_lossy()
            .into_owned(),
        None => e.to_string(),
    }
}

/// The object as the object-directory scan reads it: `fsck_loose()` for a loose
/// object, `verify_pack()`'s `fsck_obj_buffer()` for a packed one. `Err` is the
/// `error:` lines git prints before setting `ERROR_OBJECT` and moving on to the
/// next object — neither path aborts the walk, which is the whole point of
/// `git fsck` on a damaged repository.
fn read_for_fsck(repo: &gix::Repository, scan_packs: &mut ScanPacks, id: ObjectId) -> Result<(Kind, Vec<u8>), Vec<String>> {
    if let Some(path) = loose_object_path(repo, id) {
        let label = loose_label_of(repo, &path);
        return read_loose_object(&path, &label, id);
    }
    // A packed object git reads through `verify_packfile()`, whose per-object
    // failures surface as `fsck_obj_buffer()`'s pathless line.
    if let Some(read) = scan_packs.read(repo, id) {
        return read.ok_or_else(|| vec![format!("error: {id}: object corrupt or missing")]);
    }
    match repo.find_object(id) {
        Ok(o) => Ok((o.kind, o.data.clone())),
        Err(_) => Err(vec![format!("error: {id}: object corrupt or missing")]),
    }
}

/// The packs `verify_pack()` hands the scan its packed objects from: each pack is read through its own
/// `.idx` (pack-check.c:52-70, 183-196), so a multi-pack-index plays no part in what the scan reads, and
/// an offset a damaged one gets wrong is only met by the reads of the walk after it.
#[derive(Default)]
struct ScanPacks {
    bundles: Option<Vec<gix::odb::pack::Bundle>>,
    inflate: gix::zlib::Inflate,
}

impl ScanPacks {
    /// The first pack copy of `id`, `Some(None)` when that copy will not decode, `None` when no pack
    /// holds it.
    fn read(&mut self, repo: &gix::Repository, id: ObjectId) -> Option<Option<(Kind, Vec<u8>)>> {
        let bundles = self.bundles.get_or_insert_with(|| {
            let hash = repo.object_hash();
            let mut out = Vec::new();
            for objdir in odb_sources(repo) {
                let Ok(rd) = std::fs::read_dir(objdir.join("pack")) else { continue };
                let mut idx: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "idx") && p.with_extension("pack").is_file())
                    .collect();
                idx.sort();
                out.extend(idx.iter().filter_map(|p| gix::odb::pack::Bundle::at(p, hash).ok()));
            }
            out
        });
        let bundle = bundles.iter().find(|b| b.index.lookup(id).is_some())?;
        let mut buf = Vec::new();
        Some(
            bundle
                .find(&id, &mut buf, &mut self.inflate, &mut gix::odb::pack::cache::Never)
                .ok()
                .flatten()
                .map(|(obj, _)| (obj.kind, obj.data.to_vec())),
        )
    }
}

/// `fsck.c::fsck_blob` for every blob some tree named `.gitmodules` or
/// `.gitattributes`, plus `fsck_finish()`'s two `fsck_blobs()` sweeps for the
/// ones that are absent or are not blobs at all. Appends every reported line to
/// `msg_lines` in the slot git would print it from, and returns the error bits.
fn lint_special_blobs(
    repo: &gix::Repository,
    msg_config: &MsgConfig,
    gitmodules_found: &HashMap<ObjectId, u8>,
    gitattributes_found: &HashMap<ObjectId, u8>,
    promised: Option<&HashSet<ObjectId>>,
    asked_promisor: &mut bool,
    msg_lines: &mut Vec<(Slot, ObjectId, String)>,
) -> u8 {
    let mut errors = 0u8;
    // `read_loose_object()` is the only reader on this path that streams past
    // `core.bigFileThreshold`; a packed object reaches `fsck_obj_buffer()` with a
    // real buffer no matter how big it is. Confirmed against git 2.55.0: the same
    // 501-byte `.gitmodules` at `core.bigFileThreshold=100` reports
    // `gitmodulesLarge` while loose and reports nothing once `git repack -ad` has
    // packed it.
    let threshold = big_file_threshold(repo);
    let mut candidates: Vec<ObjectId> =
        gitmodules_found.keys().chain(gitattributes_found.keys()).copied().collect();
    candidates.sort();
    candidates.dedup();

    for id in candidates {
        let as_modules = gitmodules_found.contains_key(&id);
        let as_attrs = gitattributes_found.contains_key(&id);
        // The sweep that would reach this id first, for the ids `fsck_blobs()`
        // reports itself.
        let finish_slot = if as_modules { Slot::FinishGitmodules } else { Slot::FinishGitattributes };

        let (kind, data) = match repo.find_object(id) {
            Ok(object) => (object.kind, object.data.clone()),
            Err(_) => {
                // `fsck_blobs()`: an unreadable blob is first put to
                // `is_promisor_object()` (fsck.c:1338-1340), which is only ever
                // non-empty with a promisor remote (packfile.c:2787).
                if let Some(promised) = promised {
                    *asked_promisor = true;
                    if promised.contains(&id) {
                        continue;
                    }
                }
                // `fsck_blobs()`: unreadable, and reported once per sweep.
                for (present, slot, msg, label) in [
                    (as_modules, Slot::FinishGitmodules, &GITMODULES_MISSING, ".gitmodules"),
                    (as_attrs, Slot::FinishGitattributes, &GITATTRIBUTES_MISSING, ".gitattributes"),
                ] {
                    if !present {
                        continue;
                    }
                    let finding = Finding {
                        msg,
                        text: format!("unable to read {label} blob"),
                    };
                    errors |= emit_blob_finding(msg_config, &finding, id, Kind::Blob, slot, msg_lines);
                }
                continue;
            }
        };
        if kind != Kind::Blob {
            for (present, slot, msg, label) in [
                (as_modules, Slot::FinishGitmodules, &GITMODULES_BLOB, ".gitmodules"),
                (as_attrs, Slot::FinishGitattributes, &GITATTRIBUTES_BLOB, ".gitattributes"),
            ] {
                if !present {
                    continue;
                }
                let finding = Finding {
                    msg,
                    text: format!("non-blob found at {label}"),
                };
                errors |= emit_blob_finding(msg_config, &finding, id, kind, slot, msg_lines);
            }
            continue;
        }

        // Which slot `fsck_blob()` itself runs in: the blob's own scan slot when
        // the naming tree came first, `fsck_finish()`'s otherwise.
        let earliest_tree = [
            as_modules.then(|| gitmodules_found[&id]),
            as_attrs.then(|| gitattributes_found[&id]),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(u8::MAX);
        let slot = match earliest_tree.cmp(&id.as_bytes()[0]) {
            std::cmp::Ordering::Less => Slot::Scan(id.as_bytes()[0]),
            _ => finish_slot,
        };
        // Only the *scan* slot can see a streamed blob, and only for a loose one.
        // `fsck_loose()` is where `read_loose_object()` hands `fsck_object()` a
        // null buffer for a blob over `core.bigFileThreshold`
        // (`object-file.c:1645`); `fsck_finish()`'s sweep reaches the same blob
        // through `fsck_blobs()`, which always calls `odb_read_object()`
        // (`fsck.c:1337`) and so always has the whole thing. A packed object
        // never streams here either — `verify_packfile()` decodes it in full.
        //
        // So `gitmodulesLarge` is scan-order dependent in git itself, and
        // observably so. Confirmed against git 2.55.0 at
        // `core.bigFileThreshold=100` with a 501-byte `.gitmodules`: with the
        // naming tree in fanout `94` and the blob in `b6` the id is reported,
        // and with the blob in `b5` and the tree in `d2` — the blob scanned
        // first, so linted by `fsck_finish()` — it is not.
        let streamed = matches!(slot, Slot::Scan(_)) && is_loose(repo, id);
        let buffer = if streamed { blob_buffer(&data, threshold) } else { Some(&data[..]) };
        for finding in check_blob(buffer, as_modules, as_attrs) {
            errors |= emit_blob_finding(msg_config, &finding, id, Kind::Blob, slot, msg_lines);
        }
    }
    errors
}

/// Render one blob finding at its resolved severity, the way `fsck_obj()`'s
/// error callback does. `fsck_finish()`'s failures are always `ERROR_OBJECT`,
/// and so are `fsck_blob()`'s here: a `.gitmodules` blob git found through a
/// pack is still reported by `fsck_finish()`, which is outside `verify_pack()`.
fn emit_blob_finding(
    msg_config: &MsgConfig,
    finding: &Finding,
    id: ObjectId,
    kind: Kind,
    slot: Slot,
    msg_lines: &mut Vec<(Slot, ObjectId, String)>,
) -> u8 {
    match msg_config.severity(finding, &id) {
        Severity::Ignore => 0,
        Severity::Info | Severity::Warn => {
            msg_lines.push((
                slot,
                id,
                format!("warning in {kind} {id}: {}: {}", finding.msg.id, finding.text),
            ));
            0
        }
        Severity::Error | Severity::Fatal => {
            msg_lines.push((
                slot,
                id,
                format!("error in {kind} {id}: {}: {}", finding.msg.id, finding.text),
            ));
            ERROR_OBJECT
        }
    }
}

/// Every object directory git would search, `repo->objects->sources`: the
/// repository's own, then each alternate in the order `prepare_alt_odb()` links
/// them (odb.c). That walk is depth-first pre-order — an entry is linked before
/// its own `info/alternates` is read — and `gix-odb`'s alternate resolution is
/// its port, so the loose-object scan and the `commit-graph verify` child per
/// source (builtin/fsck.c:985-999) visit them in git's order, transitive
/// alternates included.
fn odb_sources(repo: &gix::Repository) -> Vec<PathBuf> {
    let mut out = vec![repo.common_dir().join("objects")];
    out.extend(repo.objects.store_ref().alternate_db_paths().unwrap_or_default());
    out
}

/// The meters `odb_fsck()` (odb.c:1161-1167) draws under `ODB_FSCK_PROGRESS`,
/// source by source: `odb_source_files_fsck()` skips a non-local source unless
/// `--full` (odb/source-files.c:918-919), then runs the loose half and the
/// packed half (:921-922).
///
/// The loose half is `odb_source_loose_fsck()` (odb/source-loose.c:1108-1130):
/// a 256-step meter that `fsck_subdir()` advances to `nr + 1` after each
/// `.git/objects/??` directory `opendir()` could open (object-file.c:1062-1104)
/// — a missing one is skipped silently and any other failure ends the walk —
/// and that is then set to 256 and closed.
///
/// The packed half draws `verify_packs()`' "Checking objects" meter only under
/// `--full` (odb/source-packed.c:990): its total is every pack's object count
/// (:902-911), and `verify_packfile()` draws at each multiple of 1024 of the
/// running count and once after the pack's last object (pack-check.c:170-178).
/// Packs are walked in list order, so the intermediate counts depend on it.
/// `verify_reverse_indices()` follows with or without `--full` (:993-994): a
/// delayed meter over the source's packs (:933-938), advanced once per pack
/// (:953). Under the default `GIT_PROGRESS_DELAY` it closes long before its
/// first update tick and never draws; with `GIT_PROGRESS_DELAY=0` it does.
/// `verify_midx()` closes the packed half (:996-997) with its child, which
/// draws its own meters under `--progress`; `false` when one failed.
///
/// `loose_lines` are the first source's scan lines, each with the `objects/??`
/// subdirectory it was printed in: `fsck_subdir()` draws once a subdirectory
/// has been walked (odb/source-loose.c:1101-1106), so its lines come first,
/// and a subdirectory that would not open prints its error and ends the walk
/// undrawn (object-file.c:1061-1066).
fn odb_fsck_progress(
    repo: &gix::Repository,
    check_full: bool,
    midx_on: bool,
    pack_lists: Option<&PackLists>,
    loose_lines: Vec<(u16, String)>,
) -> Result<bool> {
    use crate::progress::Meter;
    let mut ok = true;
    let mut loose_lines = loose_lines.into_iter().peekable();
    let mut print_through = |nr: usize| {
        while let Some((_, line)) = loose_lines.next_if(|&(sub, _)| usize::from(sub) <= nr) {
            eprintln!("{line}");
        }
    };

    for (nth, objdir) in odb_sources(repo).into_iter().enumerate() {
        // Only the repository's own object directory is `local`.
        if !check_full && nth > 0 {
            continue;
        }

        let mut meter = Meter::counted("Checking object directories", 256, true);
        for nr in 0..256usize {
            match std::fs::read_dir(objdir.join(format!("{nr:02x}"))) {
                Ok(_) => {
                    print_through(nr);
                    meter.set(nr + 1);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    print_through(nr);
                    break;
                }
            }
        }
        print_through(usize::MAX);
        meter.set(256);
        meter.stop("done");

        if check_full {
            check_objects_progress(repo, &objdir, pack_lists)?;
        }

        // `verify_reverse_indices()`: `packfile_store_get_packs()` counted
        // for the total, then `display_progress(progress, ++pack_count)` per
        // pack.
        let packs = match pack_lists {
            Some(lists) => lists
                .sources
                .iter()
                .find(|(dir, _)| *dir == objdir)
                .map_or(0, |(_, packs)| packs.len()),
            None => pack_sizes(repo, &objdir).len(),
        };
        let mut meter = Meter::delayed("Verifying reverse pack-indexes", packs, true)?;
        ok &= verify_pack_companions(repo, &objdir, pack_lists, midx_on, |nr| meter.set(nr));
        meter.stop("done");
        if midx_on {
            ok &= verify_midx_child(&objdir, true);
        }
    }
    Ok(ok)
}

/// `verify_packs()`' "Checking objects" meter for one source, under `--full`.
fn check_objects_progress(repo: &gix::Repository, objdir: &Path, pack_lists: Option<&PackLists>) -> Result<()> {
    use crate::progress::Meter;

    let sizes = match pack_lists {
        Some(lists) => lists
            .sources
            .iter()
            .find(|(dir, _)| dir == objdir)
            .map(|(_, packs)| packs.iter().map(|p| p.index.num_objects() as usize).collect())
            .unwrap_or_default(),
        None => {
            // The list order could not be reconstructed. It only shows in
            // the counts when the packs differ in size.
            let sizes = pack_sizes(repo, objdir);
            if sizes.windows(2).any(|pair| pair[0] != pair[1]) {
                bail!("--progress --full is not ported here: git's \"Checking objects\" meter counts packs in its pack-list order, which could not be reconstructed for this repository");
            }
            sizes
        }
    };
    let mut meter = Meter::counted("Checking objects", sizes.iter().sum(), true);
    let mut base = 0usize;
    for n in sizes {
        // `if (((base_count + i) & 1023) == 0) display_progress(…)` for every
        // `i` in `0..n`, then `display_progress(progress, base_count + i)`.
        let mut at = base.next_multiple_of(1024);
        while at < base + n {
            meter.set(at);
            at += 1024;
        }
        meter.set(base + n);
        base += n;
    }
    meter.stop("done");
    Ok(())
}

/// The objects `snapshot_refs()` reads, in order, for explicit `<object>`
/// arguments (builtin/fsck.c:592-603): `repo_get_oid()` on each argument (see
/// [`GetOid`]), then `snapshot_ref()`'s `parse_object()` on what it resolved
/// to, which reads only an object no earlier call parsed (object.c:335-337).
/// `None` when an argument takes a step [`GetOid`] does not model, or resolves
/// to an id no source holds, whose reads miss and re-prepare every source.
fn explicit_arg_reads(repo: &gix::Repository, traces: &[ArgTrace]) -> Option<Vec<ObjectId>> {
    let mut reads: Vec<ObjectId> = Vec::new();
    for trace in traces {
        if !trace.complete {
            return None;
        }
        reads.extend(trace.ops.iter().filter_map(|op| match op {
            ArgOp::Read(id) => Some(*id),
            _ => None,
        }));
        if let Some(id) = trace.resolved {
            if !repo.has_object(id) {
                return None;
            }
            if trace.snapshot_parses {
                reads.push(id);
            }
        }
    }
    Some(reads)
}

/// One step `repo_get_oid()` takes on an `<object>` argument, which [`fsck`]
/// replays in order.
enum ArgOp {
    /// An odb read that finds the object, through `find_pack_entry()` for a
    /// packed one (packfile.c:2149-2168).
    Read(ObjectId),
    /// `parse_object()`, and whether it parses the object (see [`parse_object_ops`]).
    Parse(ObjectId, bool),
    /// `repo_parse_commit()` of a commit nothing parsed yet, answered from the
    /// object database: `parse_commit_buffer()` with `check_graph` clear
    /// (commit.c:600-660, :593-594), which creates the tree and every parent.
    ParseCommit(ObjectId),
    /// `repo_parse_commit()`'s `parse_commit_in_graph()` (commit.c:625-640), which
    /// prepares the commit-graph (commit-graph.c:1064-1079) and, for a commit the
    /// graph holds, `fill_commit_in_graph()` creates each parent through
    /// `insert_parent_or_die()`'s `lookup_commit()` and leaves the tree unset
    /// (commit-graph.c:858-874, :925-995). A commit it does not hold is followed by
    /// the object-database parse.
    GraphParse(ObjectId),
    /// `repo_get_commit_tree()` of a commit the graph parsed: `load_tree_for_commit()`'s
    /// `lookup_tree()` (commit-graph.c:1091-1120).
    GraphTree(ObjectId),
    /// `lookup_unknown_object()` or `lookup_commit()`, which find or create.
    Lookup(ObjectId),
    /// `object_as_type()` typing an object `lookup_unknown_object()` created.
    Typed(ObjectId),
    /// An `error()` line, without its `error: ` prefix.
    Error(String),
    /// A `warning()` line, without its `warning: ` prefix.
    Warning(String),
    /// An `advise()` line, without its `hint: ` prefix.
    Advice(String),
    /// `parse_tag()`'s `parse_tag_buffer()` on a tag `lookup_tag()` created: the tagged object
    /// is looked up as the type the tag names (tag.c:130-204).
    ParseTag(ObjectId),
    /// A `die()`, which ends the command there.
    Fatal(String),
    /// `odb_reprepare()`, which re-sorts every source's pack list (stable, so the
    /// order of two packs of one mtime is kept, odb/source-packed.c:832-853).
    Reprepare,
    /// An odb read no source answers, re-prepared and asked again (odb.c:571-586).
    Miss,
}

/// What `repo_get_oid()` did for one argument.
struct ArgTrace {
    /// Its steps, in order: every one when `complete`, else those up to the
    /// first step not modelled.
    ops: Vec<ArgOp>,
    /// Whether `ops` is every step the C takes.
    complete: bool,
    /// What the argument resolved to.
    resolved: Option<ObjectId>,
    /// Whether `snapshot_ref()`'s `parse_object()` of `resolved` parses it.
    snapshot_parses: bool,
}

/// A step [`GetOid`] does not model: a read of an object no source holds, a
/// disambiguation whose type hint reads its candidates, a ref store other
/// than the files backend, a corrupt object, or a name shape not ported.
struct Unmodelled;

/// `get_short_oid()`'s disambiguation hint (object-name.c:142-198): the
/// `GET_OID_<type>` bit its caller passes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hint {
    None,
    Commit,
    Committish,
    Treeish,
}

/// `struct disambiguate_state`'s candidate bookkeeping (object-name.c:36-49).
#[derive(Default)]
struct Disambiguation {
    candidate: Option<ObjectId>,
    checked: bool,
    ok: bool,
    fn_used: bool,
    ambiguous: bool,
}

/// A step's result: `Ok(None)` is the C's own failure, `Err` a step not modelled.
type Step<T> = std::result::Result<T, Unmodelled>;

/// `git_qsort_s()` (compat/qsort_s.c:9-63), the merge sort `QSORT_S()` is on every platform
/// git is built for without `HAVE_ISO_QSORT_S` (compat/posix.h:492-501): each half sorted, then
/// merged taking from the left half while `cmp` says `<= 0`. Its calls to `cmp` are the order a
/// comparator that reads sees its reads in.
fn git_qsort_s<T: Copy>(b: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering) {
    let n = b.len();
    if n <= 1 {
        return;
    }
    let n1 = n / 2;
    git_qsort_s(&mut b[..n1], cmp);
    git_qsort_s(&mut b[n1..], cmp);
    let mut tmp: Vec<T> = Vec::with_capacity(n);
    let (mut i, mut j) = (0, n1);
    while i < n1 && j < n {
        if cmp(&b[i], &b[j]) != std::cmp::Ordering::Greater {
            tmp.push(b[i]);
            i += 1;
        } else {
            tmp.push(b[j]);
            j += 1;
        }
    }
    // What is left of the right half is in place already.
    tmp.extend_from_slice(&b[i..n1]);
    b[..tmp.len()].copy_from_slice(&tmp);
}

/// `repo_get_oid()` (object-name.c:1729-1860) over the `<object>` arguments, with
/// the parsed-object table its reads, parses and lookups share across them.
///
/// Modelled: a full-length hex id, a name `repo_dwim_ref()` or `repo_dwim_log()`
/// finds with its reflog selector, `@{-<n>}` and `@{u}` marks (`get_oid_basic()`,
/// object-name.c:667-825, which reads nothing), an abbreviated id or describe name
/// one object answers or, with no hint, reports ambiguous (`get_short_oid()` /
/// `get_describe_name()`, :455-545, :1056-1081), and over those `~<n>` / `^<n>` (`get_nth_ancestor()` /
/// `get_parent()`, :827-880), `^{<type>}` and `^{/<regex>}` (`peel_onion()`,
/// :907-1000), `<rev>:<path>` (`get_tree_entry()`, tree-walk.c:568-635),
/// `:[<n>:]<path>` (the index) and `:/<text>` (every ref, :1758-1775), with `./`
/// and `../` paths (`resolve_relative_path()`, :1700-1712). `repo_parse_commit()`
/// asks the commit-graph first, as the C does (commit.c:625-640).
struct GetOid<'r> {
    repo: &'r gix::Repository,
    /// `r->objects->commit_graph`, which answers `repo_parse_commit()` for a commit
    /// it holds.
    graph: ProcessGraph<'r>,
    /// `obj->parsed`.
    parsed: HashSet<ObjectId>,
    /// An object whose `obj->type` is set.
    typed: HashSet<ObjectId>,
    /// The tree and parents of each commit the graph parsed.
    graph_links: HashMap<ObjectId, (ObjectId, Vec<ObjectId>)>,
    /// Commits the graph parsed whose `maybe_tree` is still unset.
    tree_pending: HashSet<ObjectId>,
    ops: Vec<ArgOp>,
}

impl<'r> GetOid<'r> {
    /// Every argument's trace, in argument order, up to the first that dies.
    fn trace_args(repo: &'r gix::Repository, args: &[String]) -> Vec<ArgTrace> {
        let mut sim = GetOid {
            repo,
            graph: ProcessGraph::new(repo),
            parsed: HashSet::new(),
            typed: HashSet::new(),
            graph_links: HashMap::new(),
            tree_pending: HashSet::new(),
            ops: Vec::new(),
        };
        let mut traces = Vec::new();
        for arg in args {
            let trace = sim.trace(arg);
            let dies = trace.ops.iter().any(|op| matches!(op, ArgOp::Fatal(_)));
            traces.push(trace);
            if dies {
                break;
            }
        }
        traces
    }

    fn trace(&mut self, arg: &str) -> ArgTrace {
        // `repo_get_oid()` turns a full-length hex id into an object id without
        // consulting the odb, so an id that names nothing still reaches
        // `snapshot_ref()`; every shorter or symbolic form has to resolve.
        let resolved = crate::objname::resolve_quiet(self.repo, arg).or_else(|| ObjectId::from_hex(arg.as_bytes()).ok());
        let saved = (self.parsed.clone(), self.typed.clone(), self.graph_links.clone(), self.tree_pending.clone());
        let result = self.repo_get_oid(arg);
        let dies = self.ops.iter().any(|op| matches!(op, ArgOp::Fatal(_)));
        let complete = dies || matches!(result, Ok(id) if id == resolved);
        let ops = std::mem::take(&mut self.ops);
        if !complete {
            // What an unmodelled step would have parsed is unknown, so the later
            // arguments are traced as if this one had parsed nothing.
            (self.parsed, self.typed, self.graph_links, self.tree_pending) = saved;
        }
        let snapshot_parses = match resolved {
            Some(id) if self.repo.has_object(id) => {
                let parses = self.parsed.insert(id);
                if parses {
                    self.typed.insert(id);
                    if let Ok(Ok(decoded)) = decode(self.repo, id) {
                        self.typed.extend(decoded.children.iter().map(|(child, _)| *child));
                    }
                }
                parses
            }
            _ => false,
        };
        ArgTrace { ops, complete, resolved, snapshot_parses }
    }

    /// Whether a `die()` ended the trace.
    fn died(&self) -> bool {
        self.ops.iter().any(|op| matches!(op, ArgOp::Fatal(_)))
    }

    /// `resolve_relative_path()` (object-name.c:1700-1712): a `./` or `../` path
    /// rewritten against the prefix, `prefix_path()`'s `die()` as an op.
    fn relative_path(&mut self, path: &str) -> Option<String> {
        match crate::objpath::resolve_relative_path(self.repo, path) {
            Ok(rewritten) => Some(rewritten.unwrap_or_else(|| path.to_owned())),
            Err(msg) => {
                self.ops.push(ArgOp::Fatal(msg));
                None
            }
        }
    }

    /// `get_oid_with_context_1(repo, name, 0, NULL, …)` (object-name.c:1729-1860).
    fn repo_get_oid(&mut self, name: &str) -> Step<Option<ObjectId>> {
        if let Some(id) = self.get_oid_1(name, Hint::None)? {
            return Ok(Some(id));
        }
        if self.died() {
            return Ok(None);
        }
        let bytes = name.as_bytes();
        if let Some(rest) = name.strip_prefix(':') {
            if bytes.len() > 2 && bytes[1] == b'/' {
                return self.oneline_from_refs(&name[2..]);
            }
            let (stage, path) = match bytes.len() >= 3 && bytes[2] == b':' && (b'0'..=b'3').contains(&bytes[1]) {
                true => (u32::from(bytes[1] - b'0'), &name[3..]),
                false => (0, rest),
            };
            let Some(path) = self.relative_path(path) else {
                return Ok(None);
            };
            let index = self.repo.index_or_empty().map_err(|_| Unmodelled)?;
            for entry in index.entries() {
                if entry.path(&index) == path.as_bytes() && entry.stage_raw() == stage {
                    // `reject_tree_in_index()` refuses a sparse directory entry.
                    if entry.mode.is_sparse() {
                        return Err(Unmodelled);
                    }
                    return Ok(Some(entry.id));
                }
            }
            return Ok(None);
        }
        // The first `:` outside a `^{…}` or `@{…}` ends the revision.
        let mut depth = 0usize;
        let mut at = 0usize;
        while at < bytes.len() {
            match bytes[at] {
                b'@' | b'^' if bytes.get(at + 1) == Some(&b'{') => {
                    at += 1;
                    depth += 1;
                }
                b'}' if depth > 0 => depth -= 1,
                b':' if depth == 0 => break,
                _ => {}
            }
            at += 1;
        }
        if at == bytes.len() {
            return Ok(None);
        }
        let Some(tree) = self.get_oid_1(&name[..at], Hint::Treeish)? else {
            return Ok(None);
        };
        let Some(path) = self.relative_path(&name[at + 1..]) else {
            return Ok(None);
        };
        self.get_tree_entry(tree, path.as_bytes())
    }

    /// `get_oid_1()` (object-name.c:1083-1140).
    fn get_oid_1(&mut self, name: &str, hint: Hint) -> Step<Option<ObjectId>> {
        // "name~3" is "name^^^", "name~" is "name~1", and "name^" is "name^1".
        let bytes = name.as_bytes();
        let mut cp = bytes.len();
        while cp > 0 && bytes[cp - 1].is_ascii_digit() {
            cp -= 1;
        }
        if cp > 0 && matches!(bytes[cp - 1], b'~' | b'^') {
            let len1 = cp - 1;
            let mut num: u32 = 0;
            for &digit in &bytes[cp..] {
                match num.checked_mul(10).and_then(|n| n.checked_add(u32::from(digit - b'0'))) {
                    Some(n) => num = n,
                    None => return Ok(None),
                }
            }
            if num == 0 && cp == bytes.len() {
                num = 1;
            } else if num > i32::MAX as u32 {
                return Ok(None);
            }
            return match bytes[len1] {
                b'^' => self.get_parent(&name[..len1], num),
                _ => self.get_nth_ancestor(&name[..len1], num),
            };
        }
        if let Some(id) = self.peel_onion(name)? {
            return Ok(Some(id));
        }
        if self.died() {
            return Ok(None);
        }
        if let Some(id) = self.get_oid_basic(name)? {
            return Ok(Some(id));
        }
        if self.died() {
            return Ok(None);
        }
        // It could be describe output that is "SOMETHING-gXXXX".
        if let Some(id) = self.get_describe_name(name)? {
            return Ok(Some(id));
        }
        self.get_short_oid(name, hint, false)
    }

    /// `get_short_oid()` (object-name.c:501-610). The candidates are listed from
    /// the indexes and loose directories alone, which reads nothing; a lone
    /// candidate is the answer without the hint being asked (:121-138), and none
    /// at all is listed again after `odb_reprepare()`. Two or more with no hint are
    /// reported (see [`Self::show_ambiguous`]); two or more a hint has to read are not
    /// modelled past the lines they print.
    fn get_short_oid(&mut self, name: &str, hint: Hint, quietly: bool) -> Step<Option<ObjectId>> {
        // `init_object_disambiguation()`: `MINIMUM_ABBREV` to `GIT_MAX_HEXSZ` hex digits.
        if name.len() < 4 || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let mut candidates: HashSet<ObjectId> = HashSet::new();
        if name.len() <= self.repo.object_hash().len_in_hex() {
            let prefix = gix::hash::Prefix::from_hex(&name.to_ascii_lowercase()).map_err(|_| Unmodelled)?;
            self.repo.objects.lookup_prefix(prefix, Some(&mut candidates)).map_err(|_| Unmodelled)?;
        }
        match candidates.len() {
            0 => {
                self.ops.push(ArgOp::Reprepare);
                Ok(None)
            }
            1 => Ok(candidates.into_iter().next()),
            _ => {
                let want = match hint {
                    Hint::None => crate::objname::disambiguate_filter(self.repo),
                    Hint::Commit => Some("commit"),
                    Hint::Committish => Some("committish"),
                    Hint::Treeish => Some("treeish"),
                };
                let Some(want) = want else {
                    if quietly {
                        return Ok(None);
                    }
                    self.show_ambiguous(name, candidates, None)?;
                    return Ok(None);
                };
                // `odb_for_each_object_ext()` hands `update_disambiguate_state()` each source's
                // loose candidates and then its packed ones (odb/source-files.c:121-136), and
                // `ds.fn` reads the ones it is asked about. Only the order one source with at
                // most one pack and no multi-pack-index gives is replayed here; what the others
                // print is still known.
                let Some(order) = self.enumeration_order(&candidates) else {
                    if !quietly {
                        if let Some(mut listed) = crate::objname::short_oid_candidates(self.repo, name, Some(want)) {
                            crate::objname::sort_ambiguous(self.repo, &mut listed);
                            for line in crate::objname::ambiguity_lines(self.repo, name, &listed) {
                                self.push_line(&line);
                            }
                        }
                    }
                    return Err(Unmodelled);
                };
                let mut ds = Disambiguation::default();
                for current in order {
                    if self.update_disambiguate_state(&mut ds, current, want)? {
                        break;
                    }
                }
                if let Some(id) = self.finish_object_disambiguation(&mut ds, want)? {
                    return Ok(Some(id));
                }
                if !quietly {
                    // `if (!ds.ambiguous) ds.fn = NULL;` (object-name.c:523-524)
                    self.show_ambiguous(name, candidates, ds.ambiguous.then_some(want))?;
                }
                Ok(None)
            }
        }
    }

    /// The order `odb_for_each_object_ext()` lists `candidates` in for one source with at most
    /// one pack and no multi-pack-index: the loose cache's, an `oidtree` walked in object-name
    /// order (odb/source-loose.c:480-483), then the pack's index from `bsearch_pack()`'s first
    /// match on (odb/source-packed.c:288-336). An object stored both ways is listed twice.
    fn enumeration_order(&self, candidates: &HashSet<ObjectId>) -> Option<Vec<ObjectId>> {
        let sources = odb_sources(self.repo);
        let [objdir] = sources.as_slice() else {
            return None;
        };
        if !matches!(SourceMidx::open(&objdir.join("pack"), self.repo.object_hash()), Some(None))
            || pack_sizes(self.repo, objdir).len() > 1
        {
            return None;
        }
        let mut sorted: Vec<ObjectId> = candidates.iter().copied().collect();
        sorted.sort();
        let loose = sorted.iter().copied().filter(|id| is_loose(self.repo, *id));
        let packed = sorted.iter().copied().filter(|id| in_pack_index(self.repo, *id));
        Some(loose.chain(packed).collect())
    }

    /// `update_disambiguate_state()` (object-name.c:52-102) with `ds.fn` set: whether the
    /// listing stops here.
    fn update_disambiguate_state(&mut self, ds: &mut Disambiguation, current: ObjectId, want: &str) -> Step<bool> {
        let Some(candidate) = ds.candidate else {
            ds.candidate = Some(current);
            return Ok(false);
        };
        if candidate == current {
            return Ok(false);
        }
        if !ds.checked {
            ds.ok = self.disambiguate_fn(candidate, want)?;
            ds.fn_used = true;
            ds.checked = true;
        }
        if !ds.ok {
            ds.candidate = Some(current);
            ds.checked = false;
            return Ok(false);
        }
        if self.disambiguate_fn(current, want)? {
            ds.ok = false;
            ds.ambiguous = true;
            return Ok(true);
        }
        Ok(false)
    }

    /// `finish_object_disambiguation()` (object-name.c:104-136) over two or more candidates:
    /// the one it settles on, `None` for `SHORT_NAME_AMBIGUOUS`.
    fn finish_object_disambiguation(&mut self, ds: &mut Disambiguation, want: &str) -> Step<Option<ObjectId>> {
        if ds.ambiguous {
            return Ok(None);
        }
        let candidate = ds.candidate.ok_or(Unmodelled)?;
        if !ds.checked {
            ds.ok = !ds.fn_used || self.disambiguate_fn(candidate, want)?;
        }
        Ok(ds.ok.then_some(candidate))
    }

    /// `disambiguate_<want>_only()` (object-name.c:138-200): `odb_read_object_info()`, and for a
    /// tag under `committish` / `treeish` the `deref_tag(parse_object())` that follows it
    /// (tag.c:76-95).
    fn disambiguate_fn(&mut self, id: ObjectId, want: &str) -> Step<bool> {
        let kind = self.kind_of(id)?;
        self.ops.push(ArgOp::Read(id));
        let passes = |kind: Kind| match want {
            "commit" | "committish" => kind == Kind::Commit,
            "tree" => kind == Kind::Tree,
            "treeish" => matches!(kind, Kind::Tree | Kind::Commit),
            "blob" => kind == Kind::Blob,
            _ => true,
        };
        if passes(kind) || kind != Kind::Tag || !matches!(want, "committish" | "treeish") {
            return Ok(passes(kind));
        }
        let mut o = id;
        let mut kind = self.parse_object(o)?;
        while kind == Kind::Tag {
            o = self.tag_target(o)?.0;
            kind = self.parse_object(o)?;
        }
        Ok(passes(kind))
    }

    /// `get_short_oid()`'s report (object-name.c:507-543): the `error()`, then
    /// `repo_for_each_abbrev()`'s candidates in object-name order (`oid_array_for_each_unique()`,
    /// object-name.c:547-568), `sort_ambiguous_oid_array()`'s merge sort, whose comparator reads
    /// both objects' types each time it is called (object-name.c:416-453, compat/qsort_s.c), and
    /// `show_ambiguous_object()` on each in that order (object-name.c:292-401): it skips one
    /// `ds.fn`, when `filter` names it, turns down, reads the type, `lookup_commit()`s a commit
    /// and reads its buffer once for `%ad` and once for `%s`, since `cmd_fsck()` keeps no commit
    /// buffer (builtin/fsck.c:880, commit.c:391-410), and `lookup_tag()`s a tag and
    /// `parse_tag()`s it, a read unless it is parsed already (tag.c:206-227). `advise()` prints
    /// the block last.
    fn show_ambiguous(&mut self, name: &str, candidates: HashSet<ObjectId>, filter: Option<&str>) -> Step<()> {
        let mut listed: Vec<ObjectId> = candidates.into_iter().collect();
        listed.sort();
        let error_at = self.ops.len();
        let kind_of = |repo: &gix::Repository, id: ObjectId| repo.find_header(id).ok().map(|h| h.kind());
        let (repo, ops) = (self.repo, &mut self.ops);
        git_qsort_s(&mut listed, &mut |a: &ObjectId, b: &ObjectId| {
            let (a_type, b_type) = (kind_of(repo, *a), kind_of(repo, *b));
            ops.push(if a_type.is_some() { ArgOp::Read(*a) } else { ArgOp::Miss });
            ops.push(if b_type.is_some() { ArgOp::Read(*b) } else { ArgOp::Miss });
            if a_type == b_type {
                return a.cmp(b);
            }
            match crate::objname::type_sort_order(a_type) > crate::objname::type_sort_order(b_type) {
                true => std::cmp::Ordering::Greater,
                false => std::cmp::Ordering::Less,
            }
        });
        let mut shown: Vec<ObjectId> = Vec::new();
        for id in listed {
            if let Some(want) = filter {
                if !self.disambiguate_fn(id, want)? {
                    continue;
                }
            }
            shown.push(id);
            let Some(kind) = kind_of(self.repo, id) else {
                self.ops.push(ArgOp::Miss);
                continue;
            };
            self.ops.push(ArgOp::Read(id));
            match kind {
                Kind::Commit => {
                    self.ops.push(ArgOp::Lookup(id));
                    self.ops.push(ArgOp::Typed(id));
                    self.typed.insert(id);
                    self.ops.push(ArgOp::Read(id));
                    self.ops.push(ArgOp::Read(id));
                }
                Kind::Tag => {
                    self.ops.push(ArgOp::Lookup(id));
                    self.ops.push(ArgOp::Typed(id));
                    self.typed.insert(id);
                    if !self.parsed.contains(&id) {
                        self.ops.push(ArgOp::Read(id));
                        self.parse_links(id)?;
                        self.ops.push(ArgOp::ParseTag(id));
                    }
                }
                Kind::Tree | Kind::Blob => {}
            }
        }
        let mut lines = crate::objname::ambiguity_lines(self.repo, name, &shown).into_iter();
        // The `error()` comes before the sort's reads, the block after the listing.
        if let Some(line) = lines.next() {
            let at = self.ops.len();
            self.push_line(&line);
            let error = self.ops.remove(at);
            self.ops.insert(error_at, error);
        }
        for line in lines {
            self.push_line(&line);
        }
        Ok(())
    }

    /// One whole `error()` or `advise()` line, as an op.
    fn push_line(&mut self, line: &str) {
        match line.strip_prefix("error: ") {
            Some(text) => self.ops.push(ArgOp::Error(text.to_owned())),
            None => self.ops.push(ArgOp::Advice(line.strip_prefix("hint: ").unwrap_or(line).to_owned())),
        }
    }

    /// `get_describe_name()` (object-name.c:1056-1081): the hex after the last
    /// `-g` of a `<ref>-<n>-g<hex>` name, as a commit.
    fn get_describe_name(&mut self, name: &str) -> Step<Option<ObjectId>> {
        let bytes = name.as_bytes();
        for cp in (2..bytes.len()).rev() {
            if !bytes[cp].is_ascii_hexdigit()
                && bytes[cp] == b'g'
                && bytes[cp - 1] == b'-'
                && ref_and_count_parts_valid(&bytes[..cp - 1])
            {
                return self.get_short_oid(&name[cp + 1..], Hint::Commit, true);
            }
        }
        Ok(None)
    }

    /// `get_oid_basic()` (object-name.c:667-825), which reads no object: a
    /// full-length hex id, else the ref `repo_dwim_ref()` finds or the log
    /// `repo_dwim_log()` finds for a reflog selector, `read_ref_at()`'s warnings
    /// and `die()`, and the ambiguity warning, whose `get_short_oid()` lists
    /// candidates without reading them.
    fn get_oid_basic(&mut self, name: &str) -> Step<Option<ObjectId>> {
        let hexsz = self.repo.object_hash().len_in_hex();
        if name.len() == hexsz {
            if let Ok(id) = ObjectId::from_hex(name.as_bytes()) {
                return Ok(Some(id));
            }
        }
        // basic@{time or number or -number} format to query ref-log
        let bytes = name.as_bytes();
        let mut len = bytes.len();
        let mut reflog = false;
        if len >= 4 && bytes[len - 1] == b'}' {
            let mut at = len - 4;
            loop {
                if bytes[at] == b'@' && bytes[at + 1] == b'{' {
                    if bytes[at + 2] != b'-' {
                        if !at_mark(&name[at..], &["@{upstream}", "@{u}", "@{push}"]) {
                            reflog = true;
                            len = at;
                        }
                        break;
                    }
                    // @{-N} not at start
                    if at != 0 {
                        return Ok(None);
                    }
                }
                if at == 0 {
                    break;
                }
                at -= 1;
            }
        }
        // Accept only unambiguous ref paths.
        if len > 0 && ambiguous_path(&bytes[..len]) {
            return Ok(None);
        }
        // `substitute_branch_name()`, which `repo_dwim_ref()` / `repo_dwim_log()`
        // run first, dies on an `@{u}` / `@{push}` that names nothing.
        if let Some(msg) = crate::objname::upstream_mark_fatal(self.repo, name) {
            self.ops.push(ArgOp::Fatal(msg));
            return Ok(None);
        }
        let base = &name[..len];
        let refs_found = match (len, reflog) {
            (0, true) => crate::porcelain::rev_parse::dwim_ref_matches(self.repo, "HEAD").len(),
            (_, true) => crate::objname::dwim_log_matches(self.repo, base),
            _ => crate::porcelain::rev_parse::dwim_ref_matches(self.repo, base).len(),
        };
        // `interpret_nth_prior_checkout()` names a detached HEAD by its id, which is
        // the answer before any ref is looked up (object-name.c:725-734).
        if refs_found == 0 && name.starts_with("@{-") {
            return Ok(crate::objname::resolve_quiet(self.repo, name));
        }
        if refs_found == 0 {
            return Ok(None);
        }
        if crate::refname::warn_ambiguous_refs(self.repo)
            && (refs_found > 1 || self.get_short_oid(base, Hint::None, true)?.is_some())
        {
            self.ops.push(ArgOp::Warning(format!("refname '{base}' is ambiguous.")));
        }
        if reflog {
            // `read_ref_at()`'s own warning comes from a frame deeper than the
            // `log for … only goes back to` one and the `die()` (refs.c:1135-1145,
            // object-name.c:790-820).
            if let Some(msg) = crate::objname::read_ref_at_warning_of(self.repo, name) {
                self.ops.push(ArgOp::Warning(msg));
            }
            match crate::objname::reflog_reach_of(self.repo, name) {
                Some(crate::objname::ReflogReach::Warning(msg)) => self.ops.push(ArgOp::Warning(msg)),
                Some(crate::objname::ReflogReach::Fatal(msg)) => {
                    self.ops.push(ArgOp::Fatal(msg));
                    return Ok(None);
                }
                None => {}
            }
        }
        match crate::objname::resolve_quiet(self.repo, name) {
            Some(id) => Ok(Some(id)),
            None => Err(Unmodelled),
        }
    }

    /// `peel_onion()` (object-name.c:907-1000).
    fn peel_onion(&mut self, name: &str) -> Step<Option<ObjectId>> {
        let bytes = name.as_bytes();
        if bytes.len() < 4 || bytes[bytes.len() - 1] != b'}' {
            return Ok(None);
        }
        let Some(open) = (1..bytes.len()).rev().find(|&at| bytes[at] == b'{' && bytes[at - 1] == b'^') else {
            return Ok(None);
        };
        let sp = &name[open + 1..];
        // `None` peels tags only (`OBJ_NONE`), `Some(None)` takes any type.
        let expected: Option<Option<Kind>> = if sp.starts_with("commit}") || sp.starts_with('/') {
            Some(Some(Kind::Commit))
        } else if sp.starts_with("tag}") {
            Some(Some(Kind::Tag))
        } else if sp.starts_with("tree}") {
            Some(Some(Kind::Tree))
        } else if sp.starts_with("blob}") {
            Some(Some(Kind::Blob))
        } else if sp.starts_with("object}") {
            Some(None)
        } else if sp.starts_with('}') {
            None
        } else {
            return Ok(None);
        };
        // `lookup_flags &= ~GET_OID_DISAMBIGUATORS`, then the peel's own hint.
        let inner_hint = match expected {
            Some(Some(Kind::Commit)) => Hint::Committish,
            Some(Some(Kind::Tree)) => Hint::Treeish,
            _ => Hint::None,
        };
        let Some(outer) = self.get_oid_1(&name[..open - 1], inner_hint)? else {
            return Ok(None);
        };
        let mut kind = self.parse_object(outer)?;
        let mut o = outer;
        let Some(expected) = expected else {
            // `deref_tag()` (tag.c:76-95) parses each tagged object in turn.
            while kind == Kind::Tag {
                o = self.tag_target(o)?.0;
                kind = self.parse_object(o)?;
            }
            return Ok(Some(o));
        };
        // `repo_peel_to_type()` (object-name.c:882-905).
        loop {
            if !self.parsed.contains(&o) {
                kind = self.parse_object(o)?;
            }
            if expected.is_none_or(|want| want == kind) {
                break;
            }
            o = match kind {
                Kind::Tag => self.tag_target(o)?.0,
                Kind::Commit => self.repo_get_commit_tree(o)?,
                Kind::Tree | Kind::Blob => {
                    let want = expected.map_or("any", type_name);
                    let have = type_name(kind);
                    self.ops.push(ArgOp::Error(format!(
                        "{name}: expected {want} type, but the object dereferences to {have} type"
                    )));
                    return Ok(None);
                }
            };
            kind = self.kind_of(o)?;
        }
        match sp.strip_prefix('/') {
            None | Some("}") => Ok(Some(o)),
            Some(text) => self.get_oid_oneline(&text[..text.len() - 1], vec![o]),
        }
    }

    /// The `:/<text>` arm of `get_oid_with_context_1()` (object-name.c:1763-1775):
    /// `refs_for_each_ref()` hands every ref under `refs/` in name order and
    /// `refs_head_ref()` then HEAD (refs.c:1813-1830), each to `handle_one_ref()`
    /// (:1164-1180), whose `commit_list_insert()` prepends. `GIT_REF_PARANOIA`,
    /// on by default, lists a ref whose object is missing and drops a dangling
    /// symref (refs.c:1859-1868); with it off, `ref_resolves_to_object()`'s
    /// `odb_has_object()` checks each ref first (refs/files-backend.c:1028-1032,
    /// refs.c:419-432).
    fn oneline_from_refs(&mut self, text: &str) -> Step<Option<ObjectId>> {
        // The files backend's iterator is what this follows; a linked worktree's
        // per-worktree refs are not listed here.
        if crate::refstore::is_reftable(self.repo)
            || self.repo.worktrees().map(|w| !w.is_empty()).unwrap_or(true)
        {
            return Err(Unmodelled);
        }
        let mut refs: Vec<(String, Option<ObjectId>)> = Vec::new();
        for reference in self.repo.references().map_err(|_| Unmodelled)?.all().map_err(|_| Unmodelled)? {
            let reference = reference.map_err(|_| Unmodelled)?;
            let refname = reference.name().as_bstr().to_string();
            // A symbolic ref that does not resolve is `REF_ISBROKEN`, skipped
            // without a word.
            refs.push((refname, reference.clone().follow_to_object().ok().map(|id| id.detach())));
        }
        refs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut list: Vec<ObjectId> = Vec::new();
        let paranoia = crate::setup::git_env_bool("GIT_REF_PARANOIA", true);
        for (refname, oid) in refs {
            let Some(oid) = oid else { continue };
            if !self.repo.has_object(oid) {
                self.ops.push(ArgOp::Miss);
                match paranoia {
                    // `parse_object()`'s `odb_read_object_info()` and `odb_read_object()`
                    // both miss, and the ref is passed over (object.c:345-378).
                    true => self.ops.push(ArgOp::Miss),
                    false => self.ops.push(ArgOp::Error(format!("{refname} does not point to a valid object!"))),
                }
                continue;
            }
            if !paranoia {
                self.ops.push(ArgOp::Read(oid));
            }
            self.handle_one_ref(oid, &mut list)?;
        }
        if let Ok(Some(head)) = self.repo.head_id().map(|id| Some(id.detach())).or_else(|_| Ok::<_, ()>(None)) {
            self.handle_one_ref(head, &mut list)?;
        }
        self.get_oid_oneline(text, list)
    }

    /// `handle_one_ref()` (object-name.c:1164-1180): `parse_object()`, `deref_tag()`
    /// for a tag, and the commit prepended to the list.
    fn handle_one_ref(&mut self, oid: ObjectId, list: &mut Vec<ObjectId>) -> Step<()> {
        let mut kind = self.parse_object(oid)?;
        let mut o = oid;
        while kind == Kind::Tag {
            o = self.tag_target(o)?.0;
            kind = self.parse_object(o)?;
        }
        if kind == Kind::Commit {
            list.insert(0, o);
        }
        Ok(())
    }

    /// `get_oid_oneline()` (object-name.c:1183-1236) over a commit list: the
    /// queue pops the newest commit first, a date tie in insertion order
    /// (prio-queue.c), every listed commit put once per appearance, and
    /// `pop_most_recent_commit()` (commit.c:782-797) parses each parent before
    /// the popped commit's buffer is read, which `save_commit_buffer = 0`
    /// (builtin/fsck.c:880) leaves to `repo_get_commit_buffer()`'s
    /// `odb_read_object()` (commit.c:380-399).
    fn get_oid_oneline(&mut self, text: &str, list: Vec<ObjectId>) -> Step<Option<ObjectId>> {
        let (pattern, negative) = match text.strip_prefix('!') {
            None => (text, false),
            Some(rest) if rest.starts_with('-') => (&rest[1..], true),
            Some(rest) if rest.starts_with('!') => (rest, false),
            Some(_) => return Ok(None),
        };
        // A pattern the `regex` crate refuses may still be one `regcomp()` accepts.
        let regex = crate::revfilter::build_regex(
            pattern,
            crate::revfilter::Dialect::Extended,
            false,
            crate::revfilter::Origin::CommandLine,
        )
        .map_err(|_| Unmodelled)?;
        let mut queue: Vec<(i64, usize, ObjectId)> = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::new();
        let mut ctr = 0usize;
        for commit in list {
            seen.insert(commit);
            queue.push((self.commit_date(commit)?, ctr, commit));
            ctr += 1;
        }
        while !queue.is_empty() {
            let newest = (0..queue.len())
                .max_by(|&a, &b| queue[a].0.cmp(&queue[b].0).then(queue[b].1.cmp(&queue[a].1)))
                .expect("non-empty");
            let (_, _, commit) = queue.swap_remove(newest);
            for parent in self.commit_links(commit)?.1 {
                if self.repo_parse_commit(parent)? && seen.insert(parent) {
                    queue.push((self.commit_date(parent)?, ctr, parent));
                    ctr += 1;
                }
            }
            self.parse_object(commit)?;
            self.ops.push(ArgOp::Read(commit));
            let data = self.repo.find_object(commit).map_err(|_| Unmodelled)?.data.clone();
            let matches = match data.windows(2).position(|w| w == b"\n\n") {
                Some(at) => regex.is_match(&data[at + 2..]),
                None => false,
            };
            if matches != negative {
                return Ok(Some(commit));
            }
        }
        Ok(None)
    }

    /// `get_parent()` (object-name.c:827-855).
    fn get_parent(&mut self, name: &str, idx: u32) -> Step<Option<ObjectId>> {
        let Some(id) = self.get_oid_1(name, Hint::Committish)? else {
            return Ok(None);
        };
        let Some(commit) = self.lookup_commit_reference(id)? else {
            return Ok(None);
        };
        if idx == 0 {
            return Ok(Some(commit));
        }
        Ok(self.commit_links(commit)?.1.get(idx as usize - 1).copied())
    }

    /// `get_nth_ancestor()` (object-name.c:857-880).
    fn get_nth_ancestor(&mut self, name: &str, generation: u32) -> Step<Option<ObjectId>> {
        let Some(id) = self.get_oid_1(name, Hint::Committish)? else {
            return Ok(None);
        };
        let Some(mut commit) = self.lookup_commit_reference(id)? else {
            return Ok(None);
        };
        for _ in 0..generation {
            if !self.repo_parse_commit(commit)? {
                return Ok(None);
            }
            match self.commit_links(commit)?.1.first() {
                Some(&parent) => commit = parent,
                None => return Ok(None),
            }
        }
        Ok(Some(commit))
    }

    /// `lookup_commit_reference()` (commit.c:42-79): `peel_object_ext()`
    /// (object.c:211-253) looks the id up, reads its type if it has none, and
    /// parses its way down a tag chain; then `lookup_commit()` and
    /// `repo_parse_commit_gently()`.
    fn lookup_commit_reference(&mut self, id: ObjectId) -> Step<Option<ObjectId>> {
        self.ops.push(ArgOp::Lookup(id));
        let mut kind = self.kind_of(id)?;
        if self.typed.insert(id) {
            self.ops.push(ArgOp::Read(id));
            self.ops.push(ArgOp::Typed(id));
        }
        let mut peeled = id;
        while kind == Kind::Tag {
            self.parse_object(peeled)?;
            let (target, declared) = self.tag_target(peeled)?;
            if self.kind_of(target)? != declared {
                return Err(Unmodelled);
            }
            (peeled, kind) = (target, declared);
        }
        if kind != Kind::Commit {
            self.ops.push(ArgOp::Error(format!("object {id} is a {}, not a commit", type_name(kind))));
            return Ok(None);
        }
        self.ops.push(ArgOp::Lookup(peeled));
        Ok(self.repo_parse_commit(peeled)?.then_some(peeled))
    }

    /// `repo_parse_commit()` (commit.c:600-660): nothing for a parsed commit;
    /// else `parse_commit_in_graph()` (commit-graph.c:1064-1079), which fills a
    /// commit the graph holds without reading it, `GIT_COMMIT_GRAPH_PARANOIA`'s
    /// `odb_has_object()` aside; else a read and `parse_commit_buffer()`.
    fn repo_parse_commit(&mut self, id: ObjectId) -> Step<bool> {
        if self.parsed.contains(&id) {
            return Ok(true);
        }
        self.ops.push(ArgOp::GraphParse(id));
        match self.graph.parse_commit(id, &mut Vec::new()) {
            Ok(GraphParse::Parsed { tree, parents }) => {
                if crate::setup::git_env_bool("GIT_COMMIT_GRAPH_PARANOIA", false) {
                    self.ops.push(ArgOp::Read(id));
                }
                self.parsed.insert(id);
                self.typed.insert(id);
                self.typed.extend(parents.iter().copied());
                self.graph_links.insert(id, (tree, parents));
                self.tree_pending.insert(id);
                return Ok(true);
            }
            Ok(GraphParse::NotInGraph) => {}
            Ok(GraphParse::Paranoid(_)) | Err(_) => return Err(Unmodelled),
        }
        if self.kind_of(id)? != Kind::Commit {
            return Err(Unmodelled);
        }
        self.ops.push(ArgOp::Read(id));
        self.parse_links(id)?;
        self.ops.push(ArgOp::ParseCommit(id));
        Ok(true)
    }

    /// `repo_get_commit_tree()` (commit.c:445-454): the tree a buffer parse
    /// created, or for a commit the graph parsed, the one `load_tree_for_commit()`
    /// looks up the first time it is asked (commit-graph.c:1091-1120).
    fn repo_get_commit_tree(&mut self, id: ObjectId) -> Step<ObjectId> {
        let tree = self.commit_links(id)?.0;
        if self.tree_pending.remove(&id) {
            self.ops.push(ArgOp::GraphTree(id));
            self.typed.insert(tree);
        }
        Ok(tree)
    }

    /// `parse_object()` (object.c:322-378): returns at once for a parsed
    /// object, else reads it and parses it, a commit's or tag's links created
    /// with their types. Returns the object's type.
    fn parse_object(&mut self, id: ObjectId) -> Step<Kind> {
        let kind = self.kind_of(id)?;
        if self.parsed.contains(&id) {
            self.ops.push(ArgOp::Parse(id, false));
            return Ok(kind);
        }
        self.ops.push(ArgOp::Read(id));
        match kind {
            Kind::Commit | Kind::Tag => self.parse_links(id)?,
            Kind::Tree | Kind::Blob => {
                self.parsed.insert(id);
                self.typed.insert(id);
            }
        }
        self.ops.push(ArgOp::Parse(id, true));
        Ok(kind)
    }

    /// The parse of a commit or tag: it and every link it stores become typed.
    /// A buffer the parse would reject is not modelled.
    fn parse_links(&mut self, id: ObjectId) -> Step<()> {
        let Ok(Ok(decoded)) = decode(self.repo, id) else {
            return Err(Unmodelled);
        };
        self.parsed.insert(id);
        self.typed.insert(id);
        self.typed.extend(decoded.children.iter().map(|(child, _)| *child));
        Ok(())
    }

    /// The object's type; an object no source holds is a read that misses.
    fn kind_of(&self, id: ObjectId) -> Step<Kind> {
        self.repo.find_header(id).map(|h| h.kind()).map_err(|_| Unmodelled)
    }

    /// A parsed tag's `tagged` object and the type the tag declares for it.
    fn tag_target(&self, id: ObjectId) -> Step<(ObjectId, Kind)> {
        match decode(self.repo, id) {
            Ok(Ok(decoded)) => decoded.children.first().copied().ok_or(Unmodelled),
            _ => Err(Unmodelled),
        }
    }

    /// A parsed commit's tree and parents: as the graph filled them in, else as
    /// `parse_commit_buffer()` stored them, grafts applied.
    fn commit_links(&self, id: ObjectId) -> Step<(ObjectId, Vec<ObjectId>)> {
        if let Some(links) = self.graph_links.get(&id) {
            return Ok(links.clone());
        }
        let Ok(Ok(decoded)) = decode(self.repo, id) else {
            return Err(Unmodelled);
        };
        let mut links = decoded.children.iter().map(|(child, _)| *child);
        let tree = links.next().ok_or(Unmodelled)?;
        Ok((tree, links.collect()))
    }

    /// `commit->date`, the committer timestamp `parse_commit_date()` reads.
    fn commit_date(&self, id: ObjectId) -> Step<i64> {
        let commit = self.repo.find_commit(id).map_err(|_| Unmodelled)?;
        commit.time().map(|t| t.seconds).map_err(|_| Unmodelled)
    }

    /// `get_tree_entry()` (tree-walk.c:605-635): `odb_read_object_peeled()`
    /// (odb.c:760-808) reads `start` and follows a commit's tree or a tag's
    /// target until it reads a tree, and `find_tree_entry()` (tree-walk.c:568-603)
    /// walks its entries, recursing into the subtree a `<dir>/<rest>` names.
    /// Raw buffers only: nothing is parsed or looked up.
    fn get_tree_entry(&mut self, start: ObjectId, name: &[u8]) -> Step<Option<ObjectId>> {
        let mut id = start;
        let tree = loop {
            let object = self.repo.find_object(id).map_err(|_| Unmodelled)?;
            self.ops.push(ArgOp::Read(id));
            id = match object.kind {
                Kind::Tree => break object.into_tree(),
                Kind::Commit => object.into_commit().tree_id().map_err(|_| Unmodelled)?.detach(),
                Kind::Tag => object.into_tag().target_id().map_err(|_| Unmodelled)?.detach(),
                Kind::Blob => return Ok(None),
            };
        };
        if name.is_empty() {
            return Ok(Some(id));
        }
        let entries: Vec<(Vec<u8>, ObjectId, bool)> = tree
            .decode()
            .map_err(|_| Unmodelled)?
            .entries
            .iter()
            .map(|e| (e.filename.to_vec(), e.oid.to_owned(), e.mode.is_tree()))
            .collect();
        for (entry, oid, is_dir) in entries {
            let len = entry.len();
            if len > name.len() {
                continue;
            }
            match name[..len].cmp(&entry[..]) {
                std::cmp::Ordering::Greater => continue,
                std::cmp::Ordering::Less => break,
                std::cmp::Ordering::Equal => {}
            }
            if len == name.len() {
                return Ok(Some(oid));
            }
            if name[len] != b'/' {
                continue;
            }
            if !is_dir {
                break;
            }
            if len + 1 == name.len() {
                return Ok(Some(oid));
            }
            return self.get_tree_entry(oid, &name[len + 1..]);
        }
        Ok(None)
    }
}

/// `at_mark()` (object-name.c:641-653): whether `string` starts with one of the
/// marks, compared case-insensitively.
fn at_mark(string: &str, marks: &[&str]) -> bool {
    marks
        .iter()
        .any(|mark| string.len() >= mark.len() && string.as_bytes()[..mark.len()].eq_ignore_ascii_case(mark.as_bytes()))
}

/// `ambiguous_path()` (object-name.c:615-639): a name that is empty, a run of
/// `.` and `/`, or that ends in `/` or has `//` in it, is not a ref path.
fn ambiguous_path(path: &[u8]) -> bool {
    let mut slash = true;
    for &c in path {
        match c {
            0 => break,
            b'/' if slash => break,
            b'/' => slash = true,
            b'.' => {}
            _ => slash = false,
        }
    }
    slash
}

/// `ref_and_count_parts_valid()` (object-name.c:1022-1054) over the `<ref>-<n>`
/// before a describe name's `-g`: at least one hex digit after the last `-`,
/// and a well-formed one-level refname before it.
fn ref_and_count_parts_valid(name: &[u8]) -> bool {
    let len = name.len();
    if len < 2 || !name[len - 1].is_ascii_hexdigit() {
        return false;
    }
    let mut cp = len - 2;
    while cp > 0 {
        if name[cp] == b'-' {
            break;
        }
        if !name[cp].is_ascii_hexdigit() {
            return false;
        }
        cp -= 1;
    }
    if name[cp] != b'-' {
        return false;
    }
    super::check_ref_format::check_refname_format_onelevel(&name[..cp])
}

/// `type_name()`.
fn type_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Commit => "commit",
        Kind::Tree => "tree",
        Kind::Blob => "blob",
        Kind::Tag => "tag",
    }
}

/// The `obj_hash` side of one argument's [`ArgTrace`], and its `error()` and
/// `warning()` lines and `die()`; the first odb read also prepares the source (see
/// [`MidxRetry`]). An incomplete trace replays only its lines, which the steps
/// before the first one not modelled printed.
fn replay_arg_ops(
    repo: &gix::Repository,
    state: &mut State,
    pre_parsed: &mut HashSet<ObjectId>,
    graph_trees: &mut HashMap<ObjectId, ObjectId>,
    graph: &mut ProcessGraph<'_>,
    midx_retry: &mut MidxRetry,
    trace: &ArgTrace,
) -> Result<()> {
    for op in &trace.ops {
        match op {
            ArgOp::Error(line) => eprintln!("error: {line}"),
            ArgOp::Warning(line) => eprintln!("warning: {line}"),
            ArgOp::Advice(line) => eprintln!("hint: {line}"),
            ArgOp::Fatal(msg) => return Err(crate::fatal::die(msg.clone())),
            _ if !trace.complete => {}
            ArgOp::Read(_) => midx_retry.read(),
            ArgOp::Parse(id, parses) => {
                if parse_object_ops(repo, state, pre_parsed, graph, *id, *parses)?.is_err() {
                    bail!("refusing to guess the output: resolving the argument parses {id}, which a lookup already typed as another type");
                }
            }
            ArgOp::ParseCommit(id) => {
                if let Ok(Ok(decoded)) = decode(repo, *id) {
                    state.typed.insert(*id);
                    for (child, kind) in &decoded.children {
                        if state.lookup_as(*child, *kind).is_err() {
                            bail!("refusing to guess the output: resolving the argument parses a link a lookup already typed as another type");
                        }
                        state.typed.insert(*child);
                        state.kinds.entry(*child).or_insert(*kind);
                    }
                    pre_parsed.insert(*id);
                }
            }
            ArgOp::Lookup(id) => {
                state.note(*id);
            }
            ArgOp::Typed(id) => {
                state.typed.insert(*id);
            }
            ArgOp::ParseTag(id) => {
                if let Ok(Ok(decoded)) = decode(repo, *id) {
                    for (child, kind) in &decoded.children {
                        if state.lookup_as(*child, *kind).is_err() {
                            bail!("refusing to guess the output: resolving the argument parses a link a lookup already typed as another type");
                        }
                        state.typed.insert(*child);
                        state.kinds.entry(*child).or_insert(*kind);
                    }
                    pre_parsed.insert(*id);
                }
            }
            ArgOp::GraphParse(id) => {
                let mut out = Vec::new();
                let result = graph.parse_commit(*id, &mut out);
                for line in out {
                    eprintln!("{line}");
                }
                if let GraphParse::Parsed { tree, parents } = result.map_err(crate::fatal::die)? {
                    state.typed.insert(*id);
                    for parent in parents {
                        state.note(parent);
                        state.typed.insert(parent);
                    }
                    pre_parsed.insert(*id);
                    graph_trees.insert(*id, tree);
                }
            }
            ArgOp::GraphTree(id) => {
                if let Some(tree) = graph_trees.remove(id) {
                    state.note(tree);
                    state.typed.insert(tree);
                }
            }
            ArgOp::Reprepare => midx_retry.reprepare(),
            ArgOp::Miss => midx_retry.miss(),
        }
    }
    Ok(())
}

/// Every pack's object count in `objdir`, for a source whose list order is not
/// known; `add_packed_git()` lists only a pack whose `.pack` is a regular file.
fn pack_sizes(repo: &gix::Repository, objdir: &Path) -> Vec<usize> {
    let dir = objdir.join("pack");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let base = name.strip_suffix(".idx")?;
            std::fs::metadata(dir.join(format!("{base}.pack"))).ok().filter(|m| m.is_file())?;
            pack::index::File::at(dir.join(&name), repo.object_hash())
                .ok()
                .map(|index| index.num_objects() as usize)
        })
        .collect()
}

/// Every linked worktree's index as heads, matching `cmd_fsck()`'s
/// `fsck_index()` over every worktree (builtin/fsck.c:947-981). The main
/// worktree's index is collected by the caller, every worktree's HEAD by
/// [`collect_default_heads`] and every worktree's reflogs by
/// [`collect_reflog_heads`]. Returns the errors found.
fn collect_linked_worktree_heads(
    repo: &gix::Repository,
    state: &mut State,
    heads: &mut Vec<ObjectId>,
    index_blobs: &mut HashSet<ObjectId>,
    names: &mut ObjectNames,
    opt: &Options,
    explicit_heads: bool,
) -> Result<u8> {
    let mut errors = 0u8;
    let worktrees = match repo.worktrees() {
        Ok(w) => w,
        // No `worktrees/` directory is the common case: nothing to add.
        Err(_) => return Ok(errors),
    };
    for proxy in worktrees {
        // The worktree's working tree may be missing (a prunable worktree); its
        // HEAD and index still live in the git dir and are read regardless.
        let Ok(wt) = proxy.into_repo_with_possibly_inaccessible_worktree() else {
            continue;
        };
        if !explicit_heads || opt.keep_cache_objects {
            // `worktree_git_path(wt, "index")` lives under the common dir,
            // which git names from the main worktree's top level. gix spells
            // that dir with a `.` component git's path does not have.
            let path: PathBuf = wt
                .index_path()
                .components()
                .filter(|part| !matches!(part, std::path::Component::CurDir))
                .collect();
            let label = repo
                .workdir()
                .and_then(|work| path.strip_prefix(work).ok())
                .unwrap_or(path.as_path())
                .display()
                .to_string();
            errors |= collect_index_heads(
                &wt,
                state,
                heads,
                index_blobs,
                names,
                Some(&label),
                opt.verbose,
            )?;
        }
    }
    Ok(errors)
}

/// `--lost-found`: write a dangling object into `$GIT_DIR/lost-found/`. Commits
/// go under `commit/`, everything else under `other/`. A blob's file holds its
/// content; every other type's file holds its id followed by a newline. Mirrors
/// `check_unreachable_object()`'s write branch.
/// `kind` is `None` for an object whose type is still `OBJ_NONE`, which is neither a commit
/// nor a blob (builtin/fsck.c:298-310).
fn write_lost_found(repo: &gix::Repository, id: ObjectId, kind: Option<Kind>) -> Result<()> {
    let subdir = if kind == Some(Kind::Commit) { "commit" } else { "other" };
    let dir = repo.git_dir().join("lost-found").join(subdir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(id.to_string());
    if kind == Some(Kind::Blob) {
        let object = repo.find_object(id)?;
        std::fs::write(&path, &object.data)?;
    } else {
        std::fs::write(&path, format!("{id}\n"))?;
    }
    Ok(())
}

/// One completed `struct progress` as git renders it on a non-tty: the final
/// percentage line terminated by a carriage return, then the same line with
/// `, done.` and a newline.
fn progress_block(label: &str, total: u64) {
    eprint!("{label}: 100% ({total}/{total})\r");
    eprintln!("{label}: 100% ({total}/{total}), done.");
}

/// git's `obj_hash` table, reconstructed far enough to order the report.
///
/// Two reconstructions live here. The exact one replays git's own
/// `lookup_<type>()` call sequence — creations, growth, rehashing and
/// `lookup_object()`'s move-to-front alike — and so knows the slot every object
/// actually landed in. It is only available when that sequence is reproducible
/// (see `creation_modeled` in [`fsck`]); without it the weaker home-slot
/// argument applies, which orders every object whose cluster holds no repeated
/// home slot and refuses the rest.
struct SlotOrder {
    /// The slot each object landed in, from the replay above. `None` when the
    /// call sequence was not reproducible.
    placed: Option<HashMap<ObjectId, usize>>,
    home: HashMap<ObjectId, usize>,
    /// Cluster id per slot; `usize::MAX` for an empty slot. A cluster is a
    /// maximal run of occupied slots, and its extent does not depend on
    /// insertion order.
    cluster: Vec<usize>,
    /// Clusters holding a repeated home slot, and so an insertion-order-dependent
    /// internal order.
    ambiguous: HashSet<usize>,
    /// A cluster that wraps past the end of the table breaks the "home slot
    /// order is table order" argument outright.
    wrapped: bool,
}

impl SlotOrder {
    /// `ops` is git's `lookup_<type>()` call sequence when this port can
    /// reproduce it, and `None` when it cannot.
    fn new(known: &HashSet<ObjectId>, ops: Option<&[ObjectId]>) -> Self {
        let size = obj_hash_size(known.len());
        // A log that does not account for every object would place the rest
        // wrongly rather than not at all, so take the replay only when the table
        // it produces is exactly `known`.
        let placed = ops
            .map(replay_obj_hash)
            .filter(|table| table.len() == known.len() && known.iter().all(|id| table.contains_key(id)));
        let mut ids: Vec<&ObjectId> = known.iter().collect();
        ids.sort();

        let mut home = HashMap::with_capacity(ids.len());
        let mut homes_at = vec![0usize; size];
        for id in &ids {
            let h = slot(id, size);
            home.insert((*id).to_owned(), h);
            homes_at[h] += 1;
        }

        // Under linear probing the set of occupied slots is independent of
        // insertion order, so replaying the inserts in any fixed order finds it.
        let mut occupied = vec![false; size];
        let mut wrapped = false;
        for id in &ids {
            let mut i = home[*id];
            while occupied[i] {
                i += 1;
                if i == size {
                    wrapped = true;
                    i = 0;
                }
            }
            occupied[i] = true;
        }
        if size > 0 && occupied[0] && occupied[size - 1] {
            wrapped = true;
        }

        let mut cluster = vec![usize::MAX; size];
        let mut ambiguous = HashSet::new();
        let mut next = 0usize;
        let mut s = 0usize;
        while s < size {
            if !occupied[s] {
                s += 1;
                continue;
            }
            let id = next;
            next += 1;
            let mut repeated = false;
            while s < size && occupied[s] {
                cluster[s] = id;
                repeated |= homes_at[s] > 1;
                s += 1;
            }
            if repeated {
                ambiguous.insert(id);
            }
        }

        Self {
            placed,
            home,
            cluster,
            ambiguous,
            wrapped,
        }
    }

    /// Where `id` sits in `obj_hash`, which is the order `check_connectivity()`
    /// walks the table in and so the order the report is printed in.
    fn slot_of(&self, id: &ObjectId) -> usize {
        match &self.placed {
            Some(placed) => placed[id],
            None => self.home[id],
        }
    }

    /// Whether the relative order of `reported` could differ from home-slot
    /// order. Two objects can only swap if they share a cluster, and only if
    /// that cluster has a repeated home slot for insertion order to exploit.
    fn is_ambiguous_for(&self, reported: &[ObjectId]) -> bool {
        // The replay knows every slot outright, so nothing is left to guess.
        if self.placed.is_some() {
            return false;
        }
        if reported.len() < 2 {
            return false;
        }
        if self.wrapped {
            return true;
        }
        let mut seen: HashSet<usize> = HashSet::new();
        for id in reported {
            let c = self.cluster[self.home[id]];
            if !self.ambiguous.contains(&c) {
                continue;
            }
            if !seen.insert(c) {
                return true;
            }
        }
        false
    }
}

/// `object.c`'s `obj_hash` over `ops`, yielding the slot each object ends up in.
///
/// Every `lookup_<type>()` goes through `lookup_object()` first and only calls
/// `create_object()` when that misses, so one pass over the call log reproduces
/// both halves:
///
/// * `lookup_object()` probes from the home slot to the first empty one and, on
///   a hit away from home, **swaps the hit back to the home slot**. That is not
///   a cache detail — it is a visible reordering of the table
///   `check_connectivity()` later walks, and it is why the creation sequence on
///   its own is not enough.
/// * `create_object()` grows first when `obj_hash_size - 1 <= nr_objs * 2` —
///   `grow_object_hash()` re-inserts the old table in *slot* order, not creation
///   order — then places the object with `insert_obj_hash()`'s linear probe.
fn replay_obj_hash(ops: &[ObjectId]) -> HashMap<ObjectId, usize> {
    let mut table: Vec<Option<ObjectId>> = Vec::new();
    let mut nr: i64 = 0;
    for &id in ops {
        if let Some(found) = probe_find(&table, &id) {
            let home = slot(&id, table.len());
            if found != home {
                table.swap(found, home);
            }
            continue;
        }
        if table.len() as i64 - 1 <= nr * 2 {
            let grown = if table.len() < 32 { 32 } else { table.len() * 2 };
            let old = std::mem::replace(&mut table, vec![None; grown]);
            for existing in old.into_iter().flatten() {
                probe_insert(&mut table, existing);
            }
        }
        probe_insert(&mut table, id);
        nr += 1;
    }
    table
        .into_iter()
        .enumerate()
        .filter_map(|(i, cell)| cell.map(|id| (id, i)))
        .collect()
}

/// `object.c::lookup_object`'s probe, without the move-to-front the caller
/// applies: the home slot, then on to the first empty one, wrapping at the end.
/// `None` when the table is empty or the probe reaches a free slot.
fn probe_find(table: &[Option<ObjectId>], id: &ObjectId) -> Option<usize> {
    let size = table.len();
    if size == 0 {
        return None;
    }
    let mut i = slot(id, size);
    while let Some(here) = table[i] {
        if here == *id {
            return Some(i);
        }
        i += 1;
        if i == size {
            i = 0;
        }
    }
    None
}

/// `object.c::insert_obj_hash` — the home slot, then the next free one, wrapping
/// at the end of the table.
fn probe_insert(table: &mut [Option<ObjectId>], id: ObjectId) {
    let size = table.len();
    let mut j = slot(&id, size);
    while table[j].is_some() {
        j += 1;
        if j >= size {
            j = 0;
        }
    }
    table[j] = Some(id);
}

/// One `fsck_obj()` call of the object scan: the id, and whether
/// `fsck_loose()` (a loose file) or `verify_pack()`'s `fsck_obj_buffer()` (a
/// packed copy) made it — which decides the error bit a failed check sets.
#[derive(Clone, Copy)]
struct ScanVisit {
    id: ObjectId,
    loose: bool,
    /// A copy in a pack `is_pack_valid()` refused, which `verify_packfile()` never walks
    /// (pack-check.c:69-70): it is listed only so the pack keeps its place in the order.
    refused: bool,
}

/// The visit that pushed `msg_lines[line]`, given where each visit's lines
/// start: the last visit to start at or before it.
fn visit_of(visit_start: &[usize], line: usize) -> usize {
    visit_start.partition_point(|&start| start <= line).saturating_sub(1)
}

/// The object scan `odb_fsck()` runs (odb.c:1161-1167), in git's order.
///
/// `odb_fsck()` asks every source in turn; `odb_source_files_fsck()` skips a
/// non-local source unless `--full`, then runs the source's loose half and its
/// packed half (odb/source-files.c:912-925). The loose half is
/// `odb_source_loose_fsck()` (odb/source-loose.c:1108-1130): the verbose
/// `Checking object directory` header, then `for_each_loose_file_in_source()`
/// — the 256 `.git/objects/??` subdirectories in numeric order, the entries
/// within one of them in raw `readdir()` order, which `std::fs::read_dir` is
/// the same system call for — handing every object to `fsck_loose()` and every
/// other entry to `fsck_cruft()`. The packed half runs `verify_packs()` only
/// under `--full` (odb/source-packed.c:990): `packfile_store_get_packs()` in
/// [`PackLists`] order, and `verify_packfile()` (pack-check.c) sorts each pack's
/// index entries by **pack offset** before calling `fsck_obj_buffer()`. An id
/// held twice — loose and packed, in two packs, in two sources — is visited
/// once per copy.
struct ObjectScan {
    /// Every visit in order; `None` when a pack list the scan walks could not be
    /// replayed (see [`PackLists::load`]).
    visits: Option<Vec<ScanVisit>>,
    /// The lines the loose walks print themselves, in walk order, each keyed by
    /// the number of visits made before it, which places it ahead of that
    /// visit's own lines: each scanned source's verbose header (the `true`
    /// ones), `fsck_cruft()`'s `bad sha1 file: <path>` for every `readdir()`
    /// entry that is not `hexsz - 2` hex digits and not a `tmp_obj_` temporary
    /// (builtin/fsck.c:776-782, object-file.c:1490-1514) — plain
    /// `fprintf_ln()`, so no error bit — and the `unable to open` `error()` of a
    /// subdirectory that ends a walk, whose return `odb_source_loose_fsck()`
    /// discards.
    /// Each also carries the `objects/??` subdirectory it was met in, `None`
    /// for a header.
    walk_lines: Vec<(usize, String, bool, Option<u16>)>,
    /// The number of sources `odb_fsck()` scans.
    sources: usize,
    /// Each pack `verify_packs()` walks, by its `.pack` path, with the number of visits made
    /// before its first object.
    pack_starts: Vec<(PathBuf, usize)>,
}

impl ObjectScan {
    /// `refused` names the packs `verify_pack()` saw `is_pack_valid()` refuse:
    /// `verify_packfile()` returns before its walk (pack-check.c:69-70), so their
    /// copies are listed as [`ScanVisit::refused`] and none reaches `fsck_obj_buffer()`.
    fn new(
        repo: &gix::Repository,
        check_full: bool,
        verbose: bool,
        pack_lists: Option<&PackLists>,
        refused: &[PathBuf],
    ) -> Self {
        let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let refused: Vec<PathBuf> = refused.iter().map(|path| canonical(path)).collect();
        let hexsz = repo.object_hash().len_in_hex();
        let mut visits: Vec<ScanVisit> = Vec::new();
        let mut walk_lines: Vec<(usize, String, bool, Option<u16>)> = Vec::new();
        let mut ordered = true;
        let mut sources = 0usize;
        let mut pack_starts: Vec<(PathBuf, usize)> = Vec::new();
        for (nth, objdir) in odb_sources(repo).into_iter().enumerate() {
            // `if (!(opts->flags & ODB_FSCK_FULL) && !source->local) return 0;`
            // (odb/source-files.c:918-919). Only the first source is local.
            if !check_full && nth > 0 {
                continue;
            }
            sources += 1;
            if verbose {
                walk_lines.push((visits.len(), "Checking object directory".to_owned(), true, None));
            }
            for_each_loose_file_in_source(&objdir, &mut |step| match step {
                LooseWalk::Entry { sub, name, path } => {
                    // `hex_to_bytes()` reads through `hexval_table`, which maps
                    // `A`-`F` as well as `a`-`f` (hex-ll.c), so an upper-case
                    // name is an object to git and never reaches the cruft callback.
                    if name.len() == hexsz - 2 && name.iter().all(|b| b.is_ascii_hexdigit()) {
                        visits.extend(loose_id(sub, name, hexsz).map(|id| ScanVisit { id, loose: true, refused: false }));
                    } else if !name.starts_with(b"tmp_obj_") {
                        walk_lines.push((
                            visits.len(),
                            format!("bad sha1 file: {}", loose_label_of(repo, &path)),
                            false,
                            Some(sub),
                        ));
                    }
                }
                LooseWalk::Unopenable { sub, dir, err } => {
                    walk_lines.push((visits.len(), unopenable_line(repo, &dir, &err), false, Some(sub)))
                }
                LooseWalk::Unvisited { .. } => {}
            });
            if !check_full {
                continue;
            }
            match pack_lists.and_then(|lists| lists.sources.iter().find(|(dir, _)| *dir == objdir)) {
                Some((_, packs)) => {
                    for pack in packs {
                        let pack_path = pack.index.path().with_extension("pack");
                        let refused = refused.contains(&canonical(&pack_path));
                        pack_starts.push((pack_path, visits.len()));
                        visits.extend(pack.ids_by_offset().into_iter().map(|id| ScanVisit {
                            id,
                            loose: false,
                            refused,
                        }));
                    }
                }
                None => ordered &= pack_sizes(repo, &objdir).is_empty(),
            }
        }
        Self {
            visits: ordered.then_some(visits),
            walk_lines,
            sources,
            pack_starts,
        }
    }
}


/// One `struct packed_git` in a source's `packfile_store` list.
struct ListedPack {
    /// `st_mtime` of the **.pack** file (packfile.c:840-851), whole seconds.
    mtime: i64,
    index: pack::index::File,
    /// `p->pack_promisor`: a `.promisor` file sits beside the pack.
    promisor: bool,
    /// `p->multi_pack_index`: `prepare_midx_pack()` loaded the pack (midx.c:477), so
    /// `find_pack_entry()` never answers from it, and never moves it, through the list
    /// (odb/source-packed.c:38-45).
    midx: bool,
    /// Whether `is_pack_valid()` passes the pack. `packfile_fill_entry()` steps over one it
    /// refuses, so a read neither answers from it nor moves it (packfile.c:1840-1866).
    valid: bool,
}

impl ListedPack {
    /// The pack's ids in pack-offset order, which is both `verify_packfile()`'s
    /// order and `for_each_object_in_pack()`'s under
    /// `ODB_FOR_EACH_OBJECT_PACK_ORDER` (packfile.c:2310-2350).
    fn ids_by_offset(&self) -> Vec<ObjectId> {
        let mut by_offset: Vec<(u64, ObjectId)> =
            self.index.iter().map(|entry| (entry.pack_offset, entry.oid)).collect();
        by_offset.sort();
        by_offset.into_iter().map(|(_, id)| id).collect()
    }

    /// The pack's ids in index position order, which is object-name order:
    /// `for_each_object_in_pack()` without `ODB_FOR_EACH_OBJECT_PACK_ORDER`
    /// (packfile.c:1957-1999).
    fn ids_by_name(&self) -> Vec<ObjectId> {
        (0..self.index.num_objects()).map(|i| self.index.oid_at_index(i).to_owned()).collect()
    }
}

/// Every odb source's pack list as it stands after `cmd_fsck`'s
/// `odb_reprepare()` (builtin/fsck.c:1066).
///
/// `packfile_store_prepare()` builds a source's list by enumerating
/// `<objdir>/pack` with a bare `readdir()` and appending each `.idx` to the tail
/// (`prepare_pack()`, `packfile_list_append()`, packfile.c:106-123, :991-1005),
/// then sorts it (packfile.c:1071-1085). `sort_pack()` compares `pack_local`,
/// which every pack of one source shares, and then `mtime`, younger first,
/// returning 0 on a tie (packfile.c:1044-1069); `sort_packs` is
/// `DEFINE_LIST_SORT`, a stable mergesort (mergesort.h), so a tie keeps list
/// order.
///
/// Every read a pack answers moves that pack to the head of its list
/// (`find_pack_entry()`, packfile.c:2149-2168). A source is asked packed-first,
/// then loose (odb/source-files.c:51-63), and sources are asked in order. So
/// the reads `snapshot_refs()` made move packs about before `odb_reprepare()`
/// re-sorts — which re-appends nothing, since `packfile_store_load_pack()`
/// returns the `packs_by_path` entry it already has (packfile.c:872-894) — and
/// a tie is left in that moved order.
///
/// A source with a `multi-pack-index` builds its list in three steps instead.
/// `odb_source_packed_prepare()` loads the midx before it reads the directory
/// (odb/source-packed.c:832-853), and `prepare_pack()` then skips every `.idx`
/// the midx names (:759-761). A covered pack joins the list only when
/// `prepare_midx_pack()` loads it (midx.c:456-485), through
/// `packfile_store_load_pack()`'s append to the tail (packfile.c:778-811): a
/// read the midx answers loads the pack that owns the object (`midx_fill_entry()`,
/// midx.c:592-631), and `packfile_store_get_packs()` loads every pack still
/// missing, in pack-int-id order (packfile.c:856-866). Once loaded, such a pack
/// is never moved: `find_pack_entry()` asks the midx first and skips
/// `multi_pack_index` packs in its list scan (odb/source-packed.c:31-45).
/// `odb_reprepare()` keeps the midx it has (midx.c:749-750), so its re-sort
/// places only the covered packs the snapshot's reads loaded, and `cmd_fsck`'s
/// first listing or `odb_fsck()` appends the rest unsorted.
struct PackLists {
    /// Each source's object directory and its packs, in list order.
    sources: Vec<(PathBuf, Vec<ListedPack>)>,
    /// Each source's `multi-pack-index`, as `prepare_multi_pack_index_one()` loaded it.
    midx: Vec<Option<SourceMidx>>,
}

/// The `error()` lines `load_multi_pack_index()` gives up on a source's midx with
/// (midx.c:108-217). A midx that failed to load is never stored, so every
/// `odb_source_packed_prepare()` that runs again tries the file again and prints them
/// again (midx.c:741-755, odb/source-packed.c:832-853). Empty when the midx loaded or
/// there is none, and then every call is a no-op.
///
/// The prepares `cmd_fsck()` makes in-process are the first odb read's, which prepares
/// the source (odb/source-packed.c:31), `odb_reprepare()` after the snapshot
/// (builtin/fsck.c:927-928), and one per read that finds nothing, whose second read
/// re-prepares with `ODB_PREPARE_FLUSH_CACHES` (odb.c:575-586, odb/source-packed.c:94-95).
/// [`midx_retry_unmodelled`] refuses the runs whose reads this does not place.
#[derive(Default)]
struct MidxRetry {
    lines: Vec<String>,
    prepared: bool,
}

impl MidxRetry {
    fn prepare(&self) {
        for line in &self.lines {
            eprintln!("{line}");
        }
    }

    /// An odb read: the first one prepares the source.
    fn read(&mut self) {
        if !self.prepared {
            self.prepared = true;
            self.prepare();
        }
    }

    /// A read the first pass over the sources did not answer.
    fn miss(&mut self) {
        self.read();
        self.prepare();
    }

    /// `parse_object()` of an id no source holds (object.c:345-378): its
    /// `odb_read_object_info()` and then its `odb_read_object()` each miss.
    fn parse_object_miss(&mut self) {
        self.miss();
        self.miss();
    }

    fn reprepare(&mut self) {
        self.prepared = true;
        self.prepare();
    }
}

/// Why [`MidxRetry`] cannot place this run's prepares, if it cannot: a second source,
/// whose first read prepares it alone (odb.c:561-568); a linked worktree, whose HEAD
/// and index this port takes outside the snapshot; promised objects, whose
/// `is_promisor_object()` pass reads on its own; a commit-graph, whose verify child
/// prepares in its own process; an argument whose `repo_get_oid()` reads [`GetOid`] does not
/// trace in full (an abbreviated id a type hint disambiguates, object-name.c:52-102, among others); and a loose object
/// that will not open or inflate, whose failed reads interleave their own lines.
fn midx_retry_unmodelled(
    repo: &gix::Repository,
    opt: &Options,
    sources: usize,
    arg_traces: &mut Option<Vec<ArgTrace>>,
) -> Option<&'static str> {
    if sources > 1 {
        return Some("this port does not order the prepares of several sources");
    }
    if repo.worktrees().map(|w| !w.is_empty()).unwrap_or(false) {
        return Some("this port does not place a linked worktree's reads");
    }
    if !super::rev_list::promisor_objects(repo).is_empty() {
        return Some("this port does not place the promisor pass's reads");
    }
    let info = odb_sources(repo)[0].join("info");
    if repo.config_snapshot().boolean("core.commitGraph") != Some(false)
        && (info.join("commit-graph").exists() || info.join("commit-graphs").exists())
    {
        return Some("the commit-graph verify child's own prepares are not modelled");
    }
    let hexsz = repo.object_hash().len_in_hex();
    let unreplayed = "this port does not replay the reads `repo_get_oid()` makes for this argument";
    // The first read an argument's resolution makes prepares the source, and the replay
    // places it for a trace [`GetOid`] models in full, which makes no read that misses.
    // Tracing parses commits, and the first parse reads `info/grafts`, whose advice would
    // then print ahead of this prepare's line; with a graft file only the names that
    // read nothing are taken.
    if repo.graft_file().exists() {
        for arg in &opt.objects {
            let full_hex = arg.len() == hexsz && ObjectId::from_hex(arg.as_bytes()).is_ok();
            let hex_like = arg.len() >= 4 && arg.bytes().all(|b| b.is_ascii_hexdigit());
            let resolves = repo.rev_parse_single(arg.as_str()).is_ok();
            let plain_ref = arg == "HEAD" || repo.find_reference(arg.as_str()).is_ok();
            if !(full_hex || plain_ref || (!resolves && !hex_like)) {
                return Some(unreplayed);
            }
        }
    } else if arg_traces.get_or_insert_with(|| GetOid::trace_args(repo, &opt.objects)).iter().any(|t| !t.complete) {
        return Some(unreplayed);
    }
    let mut unreadable = false;
    for_each_loose_file_in_source(&odb_sources(repo)[0], &mut |step| match step {
        LooseWalk::Entry { sub, name, path } => {
            if let Some(id) = loose_id(sub, name, hexsz) {
                unreadable |= read_loose_object(&path, "", id).is_err();
            }
        }
        LooseWalk::Unopenable { .. } | LooseWalk::Unvisited { .. } => unreadable = true,
    });
    unreadable.then_some("this port does not interleave the failed reads of an unreadable loose object")
}

/// A source's `struct multi_pack_index`, with which of its packs `prepare_midx_pack()`
/// has loaded (`m->packs[]`).
struct SourceMidx {
    /// The midx, or each layer of an incremental chain, base first. A layer's packs
    /// follow those of every layer below it in pack-int-id order (`num_packs_in_base`,
    /// midx.c:280-306).
    layers: Vec<pack::multi_index::File>,
    loaded: Vec<bool>,
}

impl SourceMidx {
    /// `prepare_multi_pack_index_one()` for `<objdir>/pack` (midx.c:741-755), which is
    /// `load_multi_pack_index()`: the single file, else the chain
    /// `load_multi_pack_index_chain()` reads from `multi-pack-index.d` (midx.c:308-397).
    /// `Some(None)` where there is neither. `None` for one this does not replay: a file
    /// or a layer that will not load, or a chain file git warns about, whose fallbacks
    /// and warning lines are not ported.
    fn open(dir: &Path, hash: gix::hash::Kind) -> Option<Option<Self>> {
        // A file and chain the loader gives up on leave `source->midx` NULL, so the source
        // lists every pack itself, as one without a midx does (odb/source-packed.c:759-761).
        let mut log = super::multi_pack_index::MidxLog::default();
        if super::multi_pack_index::load_multi_pack_index(dir, "", hash, &mut log).ok()? == 0 && log.died.is_none() {
            return Some(None);
        }
        let path = dir.join("multi-pack-index");
        let layers = if path.exists() {
            vec![pack::multi_index::File::at(&path, None).ok()?]
        } else {
            let chain_dir = dir.join("multi-pack-index.d");
            let Ok(chain) = std::fs::read(chain_dir.join("multi-pack-index-chain")) else {
                return Some(None);
            };
            // `open_multi_pack_index_chain()` takes an empty file for a missing one and
            // warns about one shorter than a hash (midx.c:255-278).
            if chain.is_empty() {
                return Some(None);
            }
            let hexsz = hash.len_in_hex();
            if chain.len() < hexsz {
                return None;
            }
            // `count = st_size / (hexsz + 1)` lines, each a layer's hash
            // (midx.c:316-341).
            let mut layers = Vec::new();
            for line in chain.split(|&b| b == b'\n').take(chain.len() / (hexsz + 1)) {
                let layer = ObjectId::from_hex(line).ok()?;
                let file = chain_dir.join(format!("multi-pack-index-{layer}.midx"));
                layers.push(pack::multi_index::File::at(file, None).ok()?);
            }
            if layers.is_empty() {
                return Some(None);
            }
            layers
        };
        let loaded = vec![false; layers.iter().map(|m| m.num_indices() as usize).sum()];
        Some(Some(SourceMidx { layers, loaded }))
    }

    /// `midx_contains_pack()` for a `readdir()` name, over every layer (midx.c:713-719).
    fn contains(&self, idx_name: &str) -> bool {
        self.layers
            .iter()
            .any(|m| m.index_names().iter().any(|name| name.as_os_str() == idx_name))
    }

    /// The `.idx` name of pack `pack_int_id`, `m->pack_names[]` of the layer
    /// `midx_for_pack()` finds it in (midx.c:436-454).
    fn pack_name(&self, mut pack_int_id: usize) -> String {
        for m in &self.layers {
            let names = m.index_names();
            if pack_int_id < names.len() {
                return names[pack_int_id].to_string_lossy().into_owned();
            }
            pack_int_id -= names.len();
        }
        unreachable!("pack-int-id beyond the midx's packs")
    }

    /// The pack-int-id `midx_fill_entry()` answers `id` from (midx.c:592-605):
    /// `bsearch_midx()` asks the tip layer first and then each base (midx.c:533-540).
    fn owner(&self, id: ObjectId) -> Option<usize> {
        let mut in_base: usize = self.layers.iter().map(|m| m.num_indices() as usize).sum();
        for m in self.layers.iter().rev() {
            in_base -= m.num_indices() as usize;
            if let Some(entry) = m.lookup(id) {
                return Some(in_base + m.pack_id_and_pack_offset_at_index(entry).0 as usize);
            }
        }
        None
    }
}

/// `add_packed_git()` for `<dir>/<idx_name>` (packfile.c:710-776): `Some(None)` when the
/// `.pack` is not a regular file, which drops the pack, and `None` for an index this
/// cannot open. Its `valid` is `is_pack_valid()` asked once, quietly: a pack that fails
/// keeps failing, and each read that reaches it prints its own lines.
fn listed_pack(repo: &gix::Repository, dir: &Path, idx_name: &str, midx: bool) -> Option<Option<ListedPack>> {
    use std::os::unix::fs::MetadataExt;

    let base = idx_name.strip_suffix(".idx")?;
    let Ok(meta) = std::fs::metadata(dir.join(format!("{base}.pack"))) else {
        return Some(None);
    };
    if !meta.is_file() {
        return Some(None);
    }
    let index = pack::index::File::at(dir.join(idx_name), repo.object_hash()).ok()?;
    let pack_path = dir.join(format!("{base}.pack"));
    let (valid, _) =
        gix::odb::store::capture_errors(|| repo.objects.store_ref().is_pack_valid(&pack_path, Some(&index)));
    Some(Some(ListedPack {
        mtime: meta.mtime(),
        index,
        promisor: dir.join(format!("{base}.promisor")).exists(),
        midx,
        valid,
    }))
}

impl PackLists {
    /// `reads` is the snapshot's read sequence when it is known. Without it a
    /// tie cannot be placed, nor which covered packs the reads loaded, and
    /// `None` is returned. A covered pack `prepare_midx_pack()` cannot load
    /// (`MIDX_PACK_ERROR`, whose reads fall back to the list scan) is refused too.
    fn load(repo: &gix::Repository, reads: Option<&[ObjectId]>) -> Option<Self> {
        let hash = repo.object_hash();
        // `prepare_multi_pack_index_one()` loads nothing under `core.multiPackIndex=false`
        // (midx.c:745-747).
        let midx_on = repo.config_snapshot().boolean("core.multiPackIndex") != Some(false);
        let mut lists = Self { sources: Vec::new(), midx: Vec::new() };
        let mut tie = false;
        for objdir in odb_sources(repo) {
            let dir = objdir.join("pack");
            let midx = match midx_on {
                true => SourceMidx::open(&dir, hash)?,
                false => None,
            };
            let mut packs: Vec<ListedPack> = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.ends_with(".idx") || midx.as_ref().is_some_and(|m| m.contains(&name)) {
                        continue;
                    }
                    packs.extend(listed_pack(repo, &dir, &name, false)?);
                }
            }
            sort_packs(&mut packs);
            tie |= packs.windows(2).any(|pair| pair[0].mtime == pair[1].mtime);
            lists.sources.push((objdir, packs));
            lists.midx.push(midx);
        }
        // With pairwise distinct mtimes and no midx the re-sort alone decides the
        // order. Otherwise the reads place a tie, and decide which covered packs are
        // in the list for the re-sort to place.
        let midx_order_open = lists
            .midx
            .iter()
            .zip(&lists.sources)
            .any(|(m, (_, packs))| m.as_ref().is_some_and(|m| m.loaded.len() + packs.len() > 1));
        if tie || midx_order_open {
            for &id in reads? {
                lists.snapshot_read(repo, id)?;
            }
            for (_, packs) in &mut lists.sources {
                sort_packs(packs);
            }
        }
        // `packfile_store_get_packs()`, which `cmd_fsck`'s listing or `odb_fsck()`
        // reaches for every source before anything else reads.
        for ((objdir, packs), midx) in lists.sources.iter_mut().zip(&mut lists.midx) {
            let Some(m) = midx else { continue };
            for pack_int_id in 0..m.loaded.len() {
                if !m.loaded[pack_int_id] {
                    let name = m.pack_name(pack_int_id);
                    packs.push(listed_pack(repo, &objdir.join("pack"), &name, true)??);
                    m.loaded[pack_int_id] = true;
                }
            }
        }
        Some(lists)
    }

    /// One read `snapshot_refs()` made, before `packfile_store_get_packs()` loaded
    /// the covered packs, as `do_oid_object_info_extended()` makes it (odb.c:557-607).
    /// The first pass asks each source's `find_pack_entry()` (odb/source-packed.c:22-46):
    /// a midx that holds `id` loads its owner pack onto the tail of the list
    /// (`prepare_midx_pack()`, midx.c:456-485) and answers when `is_pack_valid()` passes
    /// it (midx.c:592-631); a pack the midx does not cover answers from the list and
    /// moves to its head; then the loose half. A read nothing answered gets the second
    /// pass, whose `odb_source_prepare(…, ODB_PREPARE_FLUSH_CACHES)` re-sorts each list,
    /// covered packs loaded so far included (odb/source-packed.c:94-95, :832-853), and
    /// whose midx recovery for an owner it could not use loads every covered pack in
    /// pack-int-id order up to the first that holds `id` and passes `is_pack_valid()`
    /// (odb/source-packed.c:48-73). `None` where a pack will not load.
    fn snapshot_read(&mut self, repo: &gix::Repository, id: ObjectId) -> Option<()> {
        for second_read in [false, true] {
            for ((objdir, packs), midx) in self.sources.iter_mut().zip(&mut self.midx) {
                if second_read {
                    sort_packs(packs);
                }
                let mut owner_unavailable = false;
                if let Some(m) = midx {
                    if let Some(pack_int_id) = m.owner(id) {
                        if load_covered(repo, objdir, packs, m, pack_int_id, id)?.0 {
                            return Some(());
                        }
                        owner_unavailable = true;
                    }
                }
                if let Some(at) = packs.iter().position(|p| !p.midx && p.valid && p.index.lookup(id).is_some()) {
                    let pack = packs.remove(at);
                    packs.insert(0, pack);
                    return Some(());
                }
                if let (true, true, Some(m)) = (second_read, owner_unavailable, midx.as_mut()) {
                    for pack_int_id in 0..m.loaded.len() {
                        if let (true, true) = load_covered(repo, objdir, packs, m, pack_int_id, id)? {
                            return Some(());
                        }
                    }
                }
                let hex = id.to_hex().to_string();
                if objdir.join(&hex[..2]).join(&hex[2..]).is_file() {
                    return Some(());
                }
            }
        }
        Some(())
    }

    fn packs(&self) -> impl Iterator<Item = &ListedPack> {
        self.sources.iter().flat_map(|(_, packs)| packs.iter())
    }

    fn pack_count(&self) -> usize {
        self.packs().count()
    }

    /// The ids `add_promisor_object()` is called with, in call order, each with
    /// the index of the source whose listing hands it over:
    /// `odb_for_each_object(… PROMISOR_ONLY | PACK_ORDER)` skips loose objects
    /// (odb/source-files.c:85) and non-promisor packs (packfile.c:2580-2582) and
    /// walks the rest in list order, each in pack order. `read` is one packed
    /// read made since `odb_reprepare()`, which moves its pack first.
    ///
    /// The pass's own reads cannot reorder a list before it is walked: a source
    /// being listed sets `skip_mru_updates` (odb/source-packed.c:456-485), and an
    /// id it lists is found there or in an earlier source, whose listing is over,
    /// so a later source is never asked.
    fn promisor_pass(&self, read: Option<ObjectId>) -> Vec<(ObjectId, usize)> {
        let mut sources: Vec<(PathBuf, Vec<&ListedPack>)> = self
            .sources
            .iter()
            .map(|(objdir, packs)| (objdir.clone(), packs.iter().collect()))
            .collect();
        if let Some(id) = read {
            move_to_front(&mut sources, &self.midx, id);
        }
        sources
            .iter()
            .enumerate()
            .flat_map(|(index, (_, packs))| {
                packs
                    .iter()
                    .filter(|pack| pack.promisor)
                    .flat_map(move |pack| pack.ids_by_offset().into_iter().map(move |id| (id, index)))
            })
            .collect()
    }
}

/// `sort_packs(…, sort_pack)` within one source: younger first, stable on a tie.
fn sort_packs<P: std::borrow::Borrow<ListedPack>>(packs: &mut [P]) {
    packs.sort_by(|a, b| b.borrow().mtime.cmp(&a.borrow().mtime));
}

/// `prepare_midx_pack()` for pack `pack_int_id` of the midx `m` of the source at
/// `objdir` (midx.c:456-485): a pack not loaded yet goes to the tail of `packs`
/// through `packfile_store_load_pack()` (packfile.c:778-811). Returns whether
/// `is_pack_valid()` passes the pack and whether its index holds `id`; `None` where
/// the pack will not load.
fn load_covered(
    repo: &gix::Repository,
    objdir: &Path,
    packs: &mut Vec<ListedPack>,
    m: &mut SourceMidx,
    pack_int_id: usize,
    id: ObjectId,
) -> Option<(bool, bool)> {
    let name = m.pack_name(pack_int_id);
    if !m.loaded[pack_int_id] {
        packs.push(listed_pack(repo, &objdir.join("pack"), &name, true)??);
        m.loaded[pack_int_id] = true;
    }
    let pack = packs
        .iter()
        .find(|p| p.midx && p.index.path().file_name().is_some_and(|f| f.to_string_lossy() == name))?;
    Some((pack.valid, pack.index.lookup(id).is_some()))
}

/// One read of `id` through the odb: the first source whose pack list holds it
/// moves that pack to the front (`find_pack_entry()`); a source whose midx holds
/// it, or that holds it loose, answers without touching any list.
fn move_to_front<P: std::borrow::Borrow<ListedPack>>(
    sources: &mut [(PathBuf, Vec<P>)],
    midx: &[Option<SourceMidx>],
    id: ObjectId,
) {
    move_to_front_unless(sources, midx, id, None);
}

/// [`move_to_front`] while the store of source `frozen` is being listed, which sets its
/// `skip_mru_updates` (odb/source-packed.c:456-485): a pack of that source answers
/// without moving.
fn move_to_front_unless<P: std::borrow::Borrow<ListedPack>>(
    sources: &mut [(PathBuf, Vec<P>)],
    midx: &[Option<SourceMidx>],
    id: ObjectId,
    frozen: Option<usize>,
) {
    let hex = id.to_hex().to_string();
    for (index, (objdir, packs)) in sources.iter_mut().enumerate() {
        // `midx_fill_entry()` answers first, from a pack that never moves
        // (odb/source-packed.c:31-36).
        if midx[index].as_ref().is_some_and(|m| m.owner(id).is_some()) {
            return;
        }
        if let Some(at) = packs.iter().position(|p| {
            let p = p.borrow();
            !p.midx && p.valid && p.index.lookup(id).is_some()
        }) {
            if frozen != Some(index) {
                let pack = packs.remove(at);
                packs.insert(0, pack);
            }
            return;
        }
        if objdir.join(&hex[..2]).join(&hex[2..]).is_file() {
            return;
        }
    }
}

/// One step of `for_each_loose_file_in_source()` over every odb source.
enum LooseWalk<'a> {
    /// A `readdir()` entry of a subdirectory the walk reached: an object when
    /// its name is `hexsz - 2` hex digits, cruft otherwise.
    Entry { sub: u16, name: &'a [u8], path: PathBuf },
    /// `opendir()` failed with anything but `ENOENT`. `for_each_file_in_obj_subdir()`
    /// returns `error_errno(_("unable to open %s"), path)`, and the non-zero
    /// return ends the source's walk (object-file.c:1061-1066, :1121-1126).
    Unopenable { sub: u16, dir: PathBuf, err: std::io::Error },
    /// An object in a subdirectory after the one that ended the walk: on disk,
    /// but never handed to `fsck_loose()`, so it never gets `HAS_OBJ`.
    Unvisited { sub: u16, name: &'a [u8] },
}

/// Walk every odb source's 256 `.git/objects/??` subdirectories in numeric
/// order, entries in raw `readdir()` order, stopping a source's walk where git
/// does.
fn for_each_loose_file(repo: &gix::Repository, mut visit: impl FnMut(LooseWalk<'_>)) {
    for objdir in odb_sources(repo) {
        for_each_loose_file_in_source(&objdir, &mut visit);
    }
}

/// [`for_each_loose_file`] over one odb source, `for_each_loose_file_in_source()`
/// itself (object-file.c:1111-1130).
fn for_each_loose_file_in_source(objdir: &Path, visit: &mut impl FnMut(LooseWalk<'_>)) {
    let mut stopped = false;
    for sub in 0u16..=0xff {
        let dir = objdir.join(format!("{sub:02x}"));
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) if stopped => continue,
            Err(err) => {
                visit(LooseWalk::Unopenable { sub, dir, err });
                stopped = true;
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.as_bytes();
            if stopped {
                visit(LooseWalk::Unvisited { sub, name });
            } else {
                visit(LooseWalk::Entry { sub, name, path: entry.path() });
            }
        }
    }
}

/// Every id `odb_for_each_object(repo->objects, NULL, cb, repo, 0)` hands its
/// callback, in call order and with repeats — the sequence
/// `mark_object_for_connectivity()` and `mark_unreachable_referents()` each run
/// `lookup_object()` over under `--connectivity-only` (builtin/fsck.c:375-376,
/// :931-932).
///
/// `odb_for_each_object_ext()` visits the sources in order (odb.c:834-852), and
/// `odb_source_files_for_each_object()` lists a source's loose objects before
/// its packed ones (odb/source-files.c:121-140): the loose half is
/// `for_each_loose_file_in_source()`, the packed half
/// `odb_source_packed_for_each_object()`, which walks `packfile_store_get_packs()`
/// in list order and each pack through `for_each_object_in_pack()` without
/// `ODB_FOR_EACH_OBJECT_PACK_ORDER` — index position, so object-name order
/// (odb/source-packed.c:416-490, packfile.c:1957-1999). An id both loose and
/// packed, or in two packs, is listed once per copy.
///
/// `None` when a loose subdirectory cannot be opened: the loose walk's error
/// return ends the whole listing there (odb/source-files.c:131-133), packs and
/// later sources included, which [`fsck`]'s `HAS_OBJ` set does not replay.
fn connectivity_listing(lists: &PackLists, hexsz: usize) -> Option<Vec<ObjectId>> {
    let mut out: Vec<ObjectId> = Vec::new();
    for (objdir, packs) in &lists.sources {
        out.extend(loose_listing(objdir, hexsz)?);
        for pack in packs {
            out.extend(pack.ids_by_name());
        }
    }
    Some(out)
}

/// The loose half of [`connectivity_listing`] for one source, `None` where a
/// subdirectory cannot be opened.
fn loose_listing(objdir: &Path, hexsz: usize) -> Option<Vec<ObjectId>> {
    let mut out: Vec<ObjectId> = Vec::new();
    let mut unopenable = false;
    for_each_loose_file_in_source(objdir, &mut |step| match step {
        LooseWalk::Entry { sub, name, .. } => out.extend(loose_id(sub, name, hexsz)),
        LooseWalk::Unopenable { .. } => unopenable = true,
        LooseWalk::Unvisited { .. } => {}
    });
    (!unopenable).then_some(out)
}

/// The pack lists `mark_unreachable_referents()`'s listing walks (builtin/fsck.c:375-376).
///
/// It starts from the lists `odb_reprepare()` sorted, and every read since — the
/// cache-tree's, the reachability walk's (`State::pack_reads`), then this pass's own —
/// moves the pack that answered to the front, or re-sorts every list on a miss. The
/// packed half of each source's listing takes its list as it stands when it starts and
/// sets `skip_mru_updates` until it ends (odb/source-packed.c:456-485), so reads made
/// while it runs move only packs of other sources.
struct ReferentsPacks<'a> {
    sources: Vec<(PathBuf, Vec<&'a ListedPack>)>,
    midx: &'a [Option<SourceMidx>],
}

impl<'a> ReferentsPacks<'a> {
    fn new(lists: &'a PackLists) -> Self {
        let sources = lists
            .sources
            .iter()
            .map(|(objdir, packs)| (objdir.clone(), packs.iter().collect()))
            .collect();
        Self { sources, midx: &lists.midx }
    }

    /// One read, made while the packed half of source `frozen` is being listed.
    fn read(&mut self, read: Option<ObjectId>, frozen: Option<usize>) {
        match read {
            Some(id) => move_to_front_unless(&mut self.sources, self.midx, id, frozen),
            None => {
                for (_, packs) in &mut self.sources {
                    sort_packs(packs);
                }
            }
        }
    }

    /// The packed half of source `index`'s listing, in its list's current order.
    fn packed_listing(&self, index: usize) -> Vec<ObjectId> {
        self.sources[index].1.iter().flat_map(|pack| pack.ids_by_name()).collect()
    }
}

/// What [`promisor_parse`] knows to be parsed, and where the pass is listing.
struct PromisorParse<'a> {
    /// Commits and tags parsed so far, `pre_parsed`.
    parsed: &'a mut HashSet<ObjectId>,
    /// Commits an argument's graph parse filled in, with the tree not looked up yet.
    graph_trees: &'a mut HashMap<ObjectId, ObjectId>,
    /// Blobs parsed so far: a blob head, or one this pass read.
    parsed_blobs: &'a mut HashSet<ObjectId>,
    /// The source whose packed half lists the id, whose packs do not move.
    source: usize,
}

/// `add_promisor_object()`'s parse of one promised id under `--connectivity-only`
/// (packfile.c:2006-2059). `lookup_object()` finds the object the listing created; one
/// already parsed — a commit, tag or blob a head or this pass parsed, a tree whose
/// buffer is held — is used as it is and nothing is read. Otherwise
/// `parse_object_with_flags(…, PARSE_OBJECT_SKIP_HASH_CHECK)` asks the commit-graph
/// first (object.c:339-343): `lookup_commit_in_graph()` fills a commit it holds in
/// without reading, its parents through `insert_parent_or_die()`'s `lookup_commit()`
/// (commit-graph.c:925-979, 1020-1048), and `get_commit_tree_oid()` then looks up the
/// tree (commit-graph.c:1091-1120). Anything else is read (object.c:345-394), and
/// `parse_object_buffer()` looks up what a commit or tag names — the tree and then each
/// parent (commit.c:545-586), or the tagged object (tag.c:166-176). A tree's entries are
/// only read, and its buffer is freed again (packfile.c:2040-2041); a blob names
/// nothing. A commit or tag stays parsed, so neither the reachability walk nor
/// `mark_unreachable_referents()` looks its links up again.
fn promisor_parse(
    repo: &gix::Repository,
    state: &mut State,
    graph: &mut ProcessGraph<'_>,
    parse: PromisorParse<'_>,
    id: ObjectId,
) -> Result<()> {
    state.typed.insert(id);
    if parse.parsed.contains(&id) || parse.parsed_blobs.contains(&id) || state.parsed_trees.contains(&id) {
        // `get_commit_tree_oid()` of a commit the graph filled in looks its tree up.
        if let Some(tree) = parse.graph_trees.remove(&id) {
            state.note(tree);
            state.typed.insert(tree);
        }
        return Ok(());
    }
    let kind = repo.find_header(id).map(|h| h.kind()).ok();
    if kind == Some(Kind::Commit) {
        let mut out = Vec::new();
        let filled = graph.lookup_commit_in_graph(id, &mut out);
        for line in out {
            eprintln!("{line}");
        }
        if let Some((tree, parents)) = filled.map_err(crate::fatal::die)? {
            // `GIT_COMMIT_GRAPH_PARANOIA` first checks the commit with
            // `odb_has_object()` (commit-graph.c:1033-1034), a read.
            if crate::setup::git_env_bool("GIT_COMMIT_GRAPH_PARANOIA", false) {
                state.pack_reads.push((Some(id), Some(parse.source)));
            }
            for child in parents.into_iter().chain(std::iter::once(tree)) {
                state.note(child);
                state.typed.insert(child);
            }
            parse.parsed.insert(id);
            return Ok(());
        }
    }
    state.pack_reads.push((Some(id), Some(parse.source)));
    match kind {
        Some(Kind::Blob) => {
            parse.parsed_blobs.insert(id);
        }
        Some(Kind::Commit | Kind::Tag) => {
            if let Ok(Ok(decoded)) = decode(repo, id) {
                for (child, _) in &decoded.children {
                    state.note(*child);
                    state.typed.insert(*child);
                }
                parse.parsed.insert(id);
            }
        }
        _ => {}
    }
    Ok(())
}

/// The loose id `<sub>/<name>` spells, when the name is one.
fn loose_id(sub: u16, name: &[u8], hexsz: usize) -> Option<ObjectId> {
    if name.len() != hexsz - 2 {
        return None;
    }
    let mut hex = format!("{sub:02x}").into_bytes();
    hex.extend_from_slice(name);
    ObjectId::from_hex(&hex).ok()
}

/// The loose objects `--no-full`'s scan hands to `fsck_loose()`: those of the
/// local source alone, as `odb_source_files_fsck()` skips every other one
/// without `ODB_FSCK_FULL` (odb/source-files.c:918-919).
fn local_loose_objects(repo: &gix::Repository) -> HashSet<ObjectId> {
    let hexsz = repo.object_hash().len_in_hex();
    let mut out: HashSet<ObjectId> = HashSet::new();
    for_each_loose_file_in_source(&odb_sources(repo)[0], &mut |step| {
        if let LooseWalk::Entry { sub, name, .. } = step {
            out.extend(loose_id(sub, name, hexsz));
        }
    });
    out
}

/// The loose objects an unopenable subdirectory kept the walk from reaching.
/// They are in the odb, so gitoxide lists them, but git never scans them: a
/// reachable one is `missing`, a reflog entry naming one is invalid.
///
/// Without `scan_all` — the `--no-full` scan, which never reaches a non-local
/// source (odb/source-files.c:918-919) — every loose object of an alternate is
/// one of them too. A copy some scanned walk did reach makes the id scanned.
fn loose_unvisited(repo: &gix::Repository, scan_all: bool) -> HashSet<ObjectId> {
    let hexsz = repo.object_hash().len_in_hex();
    let mut out = HashSet::new();
    let mut visited = HashSet::new();
    for (nth, objdir) in odb_sources(repo).into_iter().enumerate() {
        let skipped = !scan_all && nth > 0;
        for_each_loose_file_in_source(&objdir, &mut |step| match step {
            LooseWalk::Unvisited { sub, name } => out.extend(loose_id(sub, name, hexsz)),
            LooseWalk::Entry { sub, name, .. } if skipped => out.extend(loose_id(sub, name, hexsz)),
            LooseWalk::Entry { sub, name, .. } => visited.extend(loose_id(sub, name, hexsz)),
            LooseWalk::Unopenable { .. } => {}
        });
    }
    out.retain(|id| !visited.contains(id));
    out
}

/// What `odb_for_each_object()` prints on its way over the loose objects, which
/// `--connectivity-only` runs in place of the scan: the walk is the same, and so
/// is where it stops, but it has no cruft callback.
fn loose_unopenable(repo: &gix::Repository) -> Vec<String> {
    let mut out = Vec::new();
    for_each_loose_file(repo, |step| {
        if let LooseWalk::Unopenable { dir, err, .. } = step {
            out.push(unopenable_line(repo, &dir, &err));
        }
    });
    out
}

/// `error_errno(_("unable to open %s"), path)` (object-file.c:1065).
fn unopenable_line(repo: &gix::Repository, dir: &Path, err: &std::io::Error) -> String {
    format!("error: unable to open {}: {}", loose_label_of(repo, dir), crate::external::strerror(err))
}

/// The size `obj_hash` ends at after `n` objects have been created, replaying
/// git's growth rule from `object.c::create_object`: before each insertion, grow
/// when `obj_hash_size - 1 <= nr_objs * 2`, to 32 initially and by doubling after.
fn obj_hash_size(n: usize) -> usize {
    let mut size: i64 = 0;
    for nr in 0..n as i64 {
        if size - 1 <= nr * 2 {
            size = if size < 32 { 32 } else { size * 2 };
        }
    }
    size.max(32) as usize
}

/// An object's home slot: the first four bytes of the id read as a native
/// little-endian `u32`, modulo the table size (`object.c::hashtable_index`).
fn slot(id: &ObjectId, size: usize) -> usize {
    let b = id.as_bytes();
    let head = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    head as usize % size
}

// ===========================================================================
// The fsck message layer — `fsck.c`
// ===========================================================================
//
// On top of the connectivity walk git lints object *contents*: every commit,
// tree and tag it reads goes through `fsck_object()`, which reports one
// `<msg-id>` per defect as
//
// ```text
// error in commit <oid>: missingEmail: invalid author/committer line - missing email
// ```
//
// on stderr. Each id carries a default severity that `fsck.<msg-id>` (for
// `git fsck`) or `receive.fsck.<msg-id>` (for `git receive-pack`) overrides
// with `error`, `warn` or `ignore`, `--strict` promotes every *defaulted*
// warning to an error, and `fsck.skipList` / `receive.fsck.skipList` name a
// file of object ids whose messages are dropped wholesale.
//
// The table below carries a row for every id in `FOREACH_FSCK_MSG_ID`, because
// git's three config callbacks accept every id in every family and diagnose a bad
// value for any of them — an id missing from the table would silently accept a
// severity git rejects, and would reject a severity git accepts. What separates
// the rows is which macro built them: `msg!`, `msg_mktag!` and `msg_refs!` mark a
// check this port performs (and say where it can fire), while `msg_config_only!`
// marks one it does not, with the reason spelled out in the row's own doc.

/// `fsck.h`'s `enum fsck_msg_type`. `Ignore`, `Warn` and `Error` are the three
/// values a `fsck.<msg-id>` variable can name; `Info` is a default only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    /// The message is not reported at all.
    Ignore,
    /// `fsck_vreport()` prints an `FSCK_INFO` message as a warning, but
    /// `fsck_msg_severity()` only promotes `FSCK_WARN` under `--strict`, so an
    /// info-severity default stays a warning there.
    Info,
    /// Reported as `warning in <type> <oid>: …`; does not affect the exit code.
    Warn,
    /// Reported as `error in <type> <oid>: …`; sets `ERROR_OBJECT`.
    Error,
    /// `FSCK_FATAL`: reported exactly like `Error`, but
    /// `fsck_set_msg_type_from_ids()` refuses to demote it — configuring
    /// anything but `error` dies with `Cannot demote <id> to <value>`.
    Fatal,
}

/// One row of `fsck.h`'s `FOREACH_FSCK_MSG_ID` table.
///
/// Every row carries all three variable spellings because git reads all three,
/// unconditionally and for every id in the table. `git_fsck_config()`
/// (`fsck.c:1461`) matches `fsck.<anything>` and hands it to
/// `fsck_set_msg_type()`; `receive-pack`'s `receive_pack_config()`
/// (`builtin/receive-pack.c:186`) and `fetch_pack_fsck_config()`
/// (`fetch-pack.c:1971`) match `receive.fsck.<anything>` / `fetch.fsck.<anything>`
/// and hand it to `is_valid_msg_type()`. None of the three consults the check's
/// reachability, so all three diagnose a bad value — which is why every row here
/// spells out its own three keys instead of leaving a family unread.
///
/// The three families are independent: `git help config` is explicit that "the
/// `receive.fsck.<msg-id>` and `fetch.fsck.<msg-id>` variables will not fall back
/// on the `fsck.<msg-id>` configuration if they aren't set", so [`MsgConfig`]
/// reads exactly one of the three per [`MsgSource`] and never merges them.
pub struct Msg {
    /// The `<msg-id>` git prints in front of the message text.
    pub id: &'static str,
    /// The variable `git fsck` reads for this check's severity — `fsck.c:1461`.
    pub fsck_key: &'static str,
    /// The variable `git receive-pack` reads for it —
    /// `builtin/receive-pack.c:186`, which forwards it to the
    /// `index-pack`/`unpack-objects` child as `--strict=<id>=<severity>`.
    pub receive_key: &'static str,
    /// The variable `git fetch`/`git fetch-pack` reads for it —
    /// `fetch-pack.c:1971`, which forwards it to `index-pack` the same way.
    pub fetch_key: &'static str,
    /// `fsck.h`'s severity for the id when nothing configures it.
    pub default: Severity,
}

/// Build one table row for a check this port performs on the object paths — the
/// `git fsck` object walk, `index-pack`/`unpack-objects`, the `receive-pack`
/// transfer check and the `fetch` transfer check alike. All three config keys are
/// spelled out rather than `concat!`ed so each one is a greppable literal.
macro_rules! msg {
    ($konst:ident, $id:literal, $fsck:literal, $receive:literal, $fetch:literal, $sev:ident) => {
        #[doc = concat!("`", $id, "`, whose severity comes from `", $fsck, "` under ")]
        #[doc = concat!("`git fsck`, `", $receive, "` under `git receive-pack` and `")]
        #[doc = concat!($fetch, "` under `git fetch`. The check is performed.")]
        pub const $konst: Msg = Msg {
            id: $id,
            fsck_key: $fsck,
            receive_key: $receive,
            fetch_key: $fetch,
            default: Severity::$sev,
        };
    };
}

/// Build one row for a check this port performs, but that only `git mktag`
/// reaches.
///
/// `index-pack`, `unpack-objects` and the `git fsck` object walk all run
/// `parse_object_buffer()` before `fsck_object()` and give up when it fails
/// (`builtin/index-pack.c:953`'s `die("invalid %s")`), so a tag broken enough to
/// trip one of these ids never survives to be reported by them. `git mktag` is
/// the one entry point that fscks a raw tag buffer first. The
/// `receive.fsck.<id>` / `fetch.fsck.<id>` spellings are still read, because git
/// reads and validates them there whether or not the check can fire; they simply
/// never select a severity that anything on those paths consults.
macro_rules! msg_mktag {
    ($konst:ident, $id:literal, $fsck:literal, $receive:literal, $fetch:literal, $sev:ident) => {
        #[doc = concat!("`", $id, "`, whose severity comes from `", $fsck, "`. Only ")]
        #[doc = "`git mktag` and `git hash-object -t tag` report it: they are the two entry"]
        #[doc = "points that fsck a raw tag buffer without `parse_tag_buffer()` rejecting it"]
        #[doc = concat!("first. `", $receive)]
        #[doc = concat!("` and `", $fetch, "` are read and validated, as git does, but the")]
        #[doc = "check cannot fire on a transfer."]
        pub const $konst: Msg = Msg {
            id: $id,
            fsck_key: $fsck,
            receive_key: $receive,
            fetch_key: $fetch,
            default: Severity::$sev,
        };
    };
}

/// Build one row for a check this port performs, but that only the
/// reference-database walk reaches — `git refs verify`, which `git fsck` runs for
/// `--references`.
///
/// A transfer never reaches these: `receive-pack` and `fetch-pack` fsck the
/// objects that came over the wire, not the local repository's ref files. The
/// `receive.fsck.<id>` / `fetch.fsck.<id>` spellings are still read, because git
/// reads and validates them there regardless.
macro_rules! msg_refs {
    ($konst:ident, $id:literal, $fsck:literal, $receive:literal, $fetch:literal, $sev:ident) => {
        #[doc = concat!("`", $id, "`, whose severity comes from `", $fsck, "`. Only ")]
        #[doc = "the reference-database check reports it — `git refs verify`, which"]
        #[doc = concat!("`git fsck` runs for `--references`. `", $receive, "` and `", $fetch)]
        #[doc = "` are read and validated, as git does, but the check cannot fire on a"]
        #[doc = "transfer."]
        pub const $konst: Msg = Msg {
            id: $id,
            fsck_key: $fsck,
            receive_key: $receive,
            fetch_key: $fetch,
            default: Severity::$sev,
        };
    };
}

/// Build one row whose check this port does **not** perform.
///
/// The row exists so that all three variables parse, validate and round-trip
/// exactly as git's do — a severity git rejects is the same `fatal:` here, a
/// misspelled id next to it is the same `Unhandled message id`, and a severity
/// git accepts is accepted and stored. What the row does *not* do is report
/// anything: no code path constructs a [`Finding`] naming it. `$why` records the
/// reason, which is the only honest claim available for these ids.
///
/// Leaving the id out of the table entirely would be worse in both directions:
/// `fsck.<id> = bogus` would be silently accepted where git dies, and
/// `fsck.<id> = warn` would be diagnosed as an unknown id where git accepts it.
macro_rules! msg_config_only {
    ($konst:ident, $id:literal, $fsck:literal, $receive:literal, $fetch:literal, $sev:ident,
     $why:literal) => {
        #[doc = concat!("`", $id, "`. **The check is not performed by this port.** ", $why)]
        #[doc = ""]
        #[doc = concat!("`", $fsck, "`, `", $receive, "` and `", $fetch, "` are still read,")]
        #[doc = "validated and stored, so a bad severity or a neighbouring misspelled id"]
        #[doc = "fails exactly as git fails — but no finding ever names this row."]
        pub const $konst: Msg = Msg {
            id: $id,
            fsck_key: $fsck,
            receive_key: $receive,
            fetch_key: $fetch,
            default: Severity::$sev,
        };
    };
}

// --- commit header checks (`verify_headers`, `fsck_commit`, `fsck_ident`) ---
msg!(BAD_PARENT_SHA1, "badParentSha1", "fsck.badParentSha1", "receive.fsck.badParentSha1", "fetch.fsck.badParentSha1", Error);
msg!(MISSING_AUTHOR, "missingAuthor", "fsck.missingAuthor", "receive.fsck.missingAuthor", "fetch.fsck.missingAuthor", Error);
msg!(MULTIPLE_AUTHORS, "multipleAuthors", "fsck.multipleAuthors", "receive.fsck.multipleAuthors", "fetch.fsck.multipleAuthors", Error);
msg!(MISSING_COMMITTER, "missingCommitter", "fsck.missingCommitter", "receive.fsck.missingCommitter", "fetch.fsck.missingCommitter", Error);
msg!(MISSING_NAME_BEFORE_EMAIL, "missingNameBeforeEmail", "fsck.missingNameBeforeEmail", "receive.fsck.missingNameBeforeEmail", "fetch.fsck.missingNameBeforeEmail", Error);
msg!(BAD_NAME, "badName", "fsck.badName", "receive.fsck.badName", "fetch.fsck.badName", Error);
msg!(BAD_EMAIL, "badEmail", "fsck.badEmail", "receive.fsck.badEmail", "fetch.fsck.badEmail", Error);
msg!(MISSING_EMAIL, "missingEmail", "fsck.missingEmail", "receive.fsck.missingEmail", "fetch.fsck.missingEmail", Error);
msg!(MISSING_SPACE_BEFORE_EMAIL, "missingSpaceBeforeEmail", "fsck.missingSpaceBeforeEmail", "receive.fsck.missingSpaceBeforeEmail", "fetch.fsck.missingSpaceBeforeEmail", Error);
msg!(MISSING_SPACE_BEFORE_DATE, "missingSpaceBeforeDate", "fsck.missingSpaceBeforeDate", "receive.fsck.missingSpaceBeforeDate", "fetch.fsck.missingSpaceBeforeDate", Error);
msg!(ZERO_PADDED_DATE, "zeroPaddedDate", "fsck.zeroPaddedDate", "receive.fsck.zeroPaddedDate", "fetch.fsck.zeroPaddedDate", Error);
msg!(BAD_DATE_OVERFLOW, "badDateOverflow", "fsck.badDateOverflow", "receive.fsck.badDateOverflow", "fetch.fsck.badDateOverflow", Error);
msg!(BAD_DATE, "badDate", "fsck.badDate", "receive.fsck.badDate", "fetch.fsck.badDate", Error);
msg!(BAD_TIMEZONE, "badTimezone", "fsck.badTimezone", "receive.fsck.badTimezone", "fetch.fsck.badTimezone", Error);
msg!(NUL_IN_COMMIT, "nulInCommit", "fsck.nulInCommit", "receive.fsck.nulInCommit", "fetch.fsck.nulInCommit", Warn);
msg!(UNTERMINATED_HEADER, "unterminatedHeader", "fsck.unterminatedHeader", "receive.fsck.unterminatedHeader", "fetch.fsck.unterminatedHeader", Fatal);
msg!(NUL_IN_HEADER, "nulInHeader", "fsck.nulInHeader", "receive.fsck.nulInHeader", "fetch.fsck.nulInHeader", Fatal);
// `fsck_commit()`'s two `tree` header ids (`fsck.c:970` and `fsck.c:972`).
//
// Every *walking* entry point parses the commit before it fscks it and gives up
// first — `builtin/fsck.c:754` calls `parse_object_buffer()` and prints `object
// could not be parsed`, `builtin/index-pack.c:950` does the same and dies
// `invalid commit` — so neither id can be reached from `git fsck`, `git
// index-pack --strict` or `git unpack-objects --strict`, which all answer `error:
// bogus commit object <oid>` instead.
//
// `index_mem()` (`object-file.c:1013`) is the exception: `git hash-object -t
// commit` hands `fsck_buffer()` a raw, unparsed buffer, exactly the way `git
// mktag` does for tags, and both ids report there.
msg!(MISSING_TREE, "missingTree", "fsck.missingTree", "receive.fsck.missingTree", "fetch.fsck.missingTree", Error);
msg!(BAD_TREE_SHA1, "badTreeSha1", "fsck.badTreeSha1", "receive.fsck.badTreeSha1", "fetch.fsck.badTreeSha1", Error);

// --- tree checks (`fsck_tree`) ---------------------------------------------
msg!(NULL_SHA1, "nullSha1", "fsck.nullSha1", "receive.fsck.nullSha1", "fetch.fsck.nullSha1", Warn);
msg!(FULL_PATHNAME, "fullPathname", "fsck.fullPathname", "receive.fsck.fullPathname", "fetch.fsck.fullPathname", Warn);
msg!(HAS_DOT, "hasDot", "fsck.hasDot", "receive.fsck.hasDot", "fetch.fsck.hasDot", Warn);
msg!(HAS_DOTDOT, "hasDotdot", "fsck.hasDotdot", "receive.fsck.hasDotdot", "fetch.fsck.hasDotdot", Warn);
msg!(HAS_DOTGIT, "hasDotgit", "fsck.hasDotgit", "receive.fsck.hasDotgit", "fetch.fsck.hasDotgit", Warn);
msg!(ZERO_PADDED_FILEMODE, "zeroPaddedFilemode", "fsck.zeroPaddedFilemode", "receive.fsck.zeroPaddedFilemode", "fetch.fsck.zeroPaddedFilemode", Warn);
msg!(BAD_FILEMODE, "badFilemode", "fsck.badFilemode", "receive.fsck.badFilemode", "fetch.fsck.badFilemode", Info);
msg!(DUPLICATE_ENTRIES, "duplicateEntries", "fsck.duplicateEntries", "receive.fsck.duplicateEntries", "fetch.fsck.duplicateEntries", Error);
msg!(TREE_NOT_SORTED, "treeNotSorted", "fsck.treeNotSorted", "receive.fsck.treeNotSorted", "fetch.fsck.treeNotSorted", Error);
msg!(LARGE_PATHNAME, "largePathname", "fsck.largePathname", "receive.fsck.largePathname", "fetch.fsck.largePathname", Warn);
msg_config_only!(EMPTY_NAME, "emptyName", "fsck.emptyName", "receive.fsck.emptyName", "fetch.fsck.emptyName", Warn,
    "`fsck_tree()` accumulates `has_empty_name |= !*name` at `fsck.c:657` and \
     reports it at `fsck.c:773`, but the flag is computed from an entry \
     `init_tree_desc_gently()`/`decode_tree_entry()` has already accepted, and \
     that rejects an empty filename outright. A tree holding a zero-length entry \
     name therefore fails to parse and is reported as `badTree` instead. \
     Confirmed against git 2.55.0: a hand-built tree whose single entry is \
     `100644 \\0<oid>` yields `error: empty filename in tree entry` followed by \
     `error in tree <oid>: badTree: cannot be parsed as a tree`, with no \
     `emptyName` line. The id is dead in git itself, not merely unported.");

// --- tag checks (`fsck_tag`) -----------------------------------------------
//
// The first seven are the header walk `parse_tag_buffer()` shadows everywhere
// but in `git mktag`; see [`Msg::receive_key`] and [`super::mktag`].
msg_mktag!(MISSING_OBJECT, "missingObject", "fsck.missingObject", "receive.fsck.missingObject", "fetch.fsck.missingObject", Error);
msg_mktag!(BAD_OBJECT_SHA1, "badObjectSha1", "fsck.badObjectSha1", "receive.fsck.badObjectSha1", "fetch.fsck.badObjectSha1", Error);
msg_mktag!(MISSING_TYPE_ENTRY, "missingTypeEntry", "fsck.missingTypeEntry", "receive.fsck.missingTypeEntry", "fetch.fsck.missingTypeEntry", Error);
msg_mktag!(MISSING_TYPE, "missingType", "fsck.missingType", "receive.fsck.missingType", "fetch.fsck.missingType", Error);
msg_mktag!(BAD_TYPE, "badType", "fsck.badType", "receive.fsck.badType", "fetch.fsck.badType", Error);
msg_mktag!(MISSING_TAG_ENTRY, "missingTagEntry", "fsck.missingTagEntry", "receive.fsck.missingTagEntry", "fetch.fsck.missingTagEntry", Error);
msg_mktag!(MISSING_TAG, "missingTag", "fsck.missingTag", "receive.fsck.missingTag", "fetch.fsck.missingTag", Error);
msg!(MISSING_TAGGER_ENTRY, "missingTaggerEntry", "fsck.missingTaggerEntry", "receive.fsck.missingTaggerEntry", "fetch.fsck.missingTaggerEntry", Info);
msg!(BAD_TAG_NAME, "badTagName", "fsck.badTagName", "receive.fsck.badTagName", "fetch.fsck.badTagName", Info);
msg!(EXTRA_HEADER_ENTRY, "extraHeaderEntry", "fsck.extraHeaderEntry", "receive.fsck.extraHeaderEntry", "fetch.fsck.extraHeaderEntry", Ignore);
msg!(BAD_TREE, "badTree", "fsck.badTree", "receive.fsck.badTree", "fetch.fsck.badTree", Error);
// `fsck_tag()`'s `gpgsig`/`gpgsig-sha256` continuation walk (`fsck.c:1097`).
msg_config_only!(BAD_GPGSIG, "badGpgsig", "fsck.badGpgsig", "receive.fsck.badGpgsig", "fetch.fsck.badGpgsig", Error,
    "`fsck_tag()` reports it at `fsck.c:1100` when a `gpgsig ` header runs to the \
     end of the buffer with no newline. Reaching that line needs \
     `verify_headers()` (`fsck.c:829`) to have returned 0 first, and it only does \
     so when the buffer contains a `\\n\\n` or ends in `\\n` — either of which \
     gives the `gpgsig` line the newline whose absence is the whole finding. A \
     buffer with neither is reported as `unterminatedHeader`, which is \
     `FSCK_FATAL` and so cannot be demoted out of the way \
     (`fsck.c:176`: `Cannot demote unterminatedHeader to <x>`). Confirmed against \
     git 2.55.0 by construction, including via `git mktag`, which is the only \
     caller that fscks a raw tag buffer.");
msg_config_only!(BAD_HEADER_CONTINUATION, "badHeaderContinuation", "fsck.badHeaderContinuation", "receive.fsck.badHeaderContinuation", "fetch.fsck.badHeaderContinuation", Error,
    "`fsck_tag()` reports it at `fsck.c:1108` for a ` `-indented `gpgsig` \
     continuation line that runs to the end of the buffer with no newline. \
     Unreachable for exactly the reason `badGpgsig` is: `verify_headers()` has \
     already turned a buffer with no terminating newline into a `FSCK_FATAL` \
     `unterminatedHeader`.");
// `fsck_buffer()`'s fallthrough for an object that is none of the four types
// (`fsck.c:1276`).
msg_config_only!(UNKNOWN_TYPE, "unknownType", "fsck.unknownType", "receive.fsck.unknownType", "fetch.fsck.unknownType", Error,
    "`fsck_buffer()` reports it at `fsck.c:1276` — `unknown type '%d' (internal \
     fsck error)` — for a type that is not blob, tree, commit or tag. No object \
     database can hand one over: `type_from_string_gently()` refuses to write a \
     fifth type in the first place. Confirmed against git 2.55.0: \
     `git hash-object -t frobnicate --literally` fails with \
     `fatal: invalid object type \"frobnicate\"` before an object exists at all. \
     The message text calls itself an internal error, which is what it is.");

// --- the four special paths, reported against the *tree* that names them
// (`fsck_tree`'s per-entry block) ------------------------------------------
msg!(GITMODULES_SYMLINK, "gitmodulesSymlink", "fsck.gitmodulesSymlink", "receive.fsck.gitmodulesSymlink", "fetch.fsck.gitmodulesSymlink", Error);
msg!(GITATTRIBUTES_SYMLINK, "gitattributesSymlink", "fsck.gitattributesSymlink", "receive.fsck.gitattributesSymlink", "fetch.fsck.gitattributesSymlink", Info);
msg!(GITIGNORE_SYMLINK, "gitignoreSymlink", "fsck.gitignoreSymlink", "receive.fsck.gitignoreSymlink", "fetch.fsck.gitignoreSymlink", Info);
msg!(MAILMAP_SYMLINK, "mailmapSymlink", "fsck.mailmapSymlink", "receive.fsck.mailmapSymlink", "fetch.fsck.mailmapSymlink", Info);

// --- blob-content checks, reported against the *blob* (`fsck_blob`) --------
msg!(GITMODULES_PARSE, "gitmodulesParse", "fsck.gitmodulesParse", "receive.fsck.gitmodulesParse", "fetch.fsck.gitmodulesParse", Info);
msg!(GITMODULES_NAME, "gitmodulesName", "fsck.gitmodulesName", "receive.fsck.gitmodulesName", "fetch.fsck.gitmodulesName", Error);
msg!(GITMODULES_URL, "gitmodulesUrl", "fsck.gitmodulesUrl", "receive.fsck.gitmodulesUrl", "fetch.fsck.gitmodulesUrl", Error);
msg!(GITMODULES_PATH, "gitmodulesPath", "fsck.gitmodulesPath", "receive.fsck.gitmodulesPath", "fetch.fsck.gitmodulesPath", Error);
msg!(GITMODULES_UPDATE, "gitmodulesUpdate", "fsck.gitmodulesUpdate", "receive.fsck.gitmodulesUpdate", "fetch.fsck.gitmodulesUpdate", Error);
msg!(GITATTRIBUTES_LARGE, "gitattributesLarge", "fsck.gitattributesLarge", "receive.fsck.gitattributesLarge", "fetch.fsck.gitattributesLarge", Error);
// `fsck_blob()`'s `!buf` half (`fsck.c:1198`): the caller found the blob too big
// to hold in memory and passed a null buffer, so there is nothing to parse. Which
// blobs those are is `core.bigFileThreshold`'s decision — see [`streamed_blob`].
msg!(GITMODULES_LARGE, "gitmodulesLarge", "fsck.gitmodulesLarge", "receive.fsck.gitmodulesLarge", "fetch.fsck.gitmodulesLarge", Error);
msg!(GITATTRIBUTES_LINE_LENGTH, "gitattributesLineLength", "fsck.gitattributesLineLength", "receive.fsck.gitattributesLineLength", "fetch.fsck.gitattributesLineLength", Error);

// --- `fsck_finish()`'s two sweeps over the collected paths (`fsck_blobs`) --
msg!(GITMODULES_MISSING, "gitmodulesMissing", "fsck.gitmodulesMissing", "receive.fsck.gitmodulesMissing", "fetch.fsck.gitmodulesMissing", Error);
msg!(GITMODULES_BLOB, "gitmodulesBlob", "fsck.gitmodulesBlob", "receive.fsck.gitmodulesBlob", "fetch.fsck.gitmodulesBlob", Error);
msg!(GITATTRIBUTES_MISSING, "gitattributesMissing", "fsck.gitattributesMissing", "receive.fsck.gitattributesMissing", "fetch.fsck.gitattributesMissing", Error);
msg!(GITATTRIBUTES_BLOB, "gitattributesBlob", "fsck.gitattributesBlob", "receive.fsck.gitattributesBlob", "fetch.fsck.gitattributesBlob", Error);

// --- the reference database (`refs_fsck`, `files_fsck`, `packed_fsck`) ------
//
// Reported against a *path* rather than an object id: a refname
// (`refs/heads/x`, `worktrees/wt/HEAD`), or one of `packed-refs`,
// `packed-refs.header`, `packed-refs line <n>`. See [`fsck_refs`].
msg_refs!(BAD_REF_NAME, "badRefName", "fsck.badRefName", "receive.fsck.badRefName", "fetch.fsck.badRefName", Error);
msg_refs!(BAD_REF_FILETYPE, "badRefFiletype", "fsck.badRefFiletype", "receive.fsck.badRefFiletype", "fetch.fsck.badRefFiletype", Error);
msg_refs!(BAD_REF_CONTENT, "badRefContent", "fsck.badRefContent", "receive.fsck.badRefContent", "fetch.fsck.badRefContent", Error);
msg_refs!(BAD_REF_OID, "badRefOid", "fsck.badRefOid", "receive.fsck.badRefOid", "fetch.fsck.badRefOid", Error);
msg_refs!(BAD_HEAD_TARGET, "badHeadTarget", "fsck.badHeadTarget", "receive.fsck.badHeadTarget", "fetch.fsck.badHeadTarget", Error);
msg_refs!(BAD_REFERENT_NAME, "badReferentName", "fsck.badReferentName", "receive.fsck.badReferentName", "fetch.fsck.badReferentName", Error);
msg_refs!(REF_MISSING_NEWLINE, "refMissingNewline", "fsck.refMissingNewline", "receive.fsck.refMissingNewline", "fetch.fsck.refMissingNewline", Info);
msg_refs!(TRAILING_REF_CONTENT, "trailingRefContent", "fsck.trailingRefContent", "receive.fsck.trailingRefContent", "fetch.fsck.trailingRefContent", Info);
msg_refs!(SYMLINK_REF, "symlinkRef", "fsck.symlinkRef", "receive.fsck.symlinkRef", "fetch.fsck.symlinkRef", Info);
msg_refs!(SYMREF_TARGET_IS_NOT_A_REF, "symrefTargetIsNotARef", "fsck.symrefTargetIsNotARef", "receive.fsck.symrefTargetIsNotARef", "fetch.fsck.symrefTargetIsNotARef", Info);
msg_refs!(BAD_PACKED_REF_HEADER, "badPackedRefHeader", "fsck.badPackedRefHeader", "receive.fsck.badPackedRefHeader", "fetch.fsck.badPackedRefHeader", Error);
msg_refs!(BAD_PACKED_REF_ENTRY, "badPackedRefEntry", "fsck.badPackedRefEntry", "receive.fsck.badPackedRefEntry", "fetch.fsck.badPackedRefEntry", Error);
msg_refs!(PACKED_REF_ENTRY_NOT_TERMINATED, "packedRefEntryNotTerminated", "fsck.packedRefEntryNotTerminated", "receive.fsck.packedRefEntryNotTerminated", "fetch.fsck.packedRefEntryNotTerminated", Error);
msg_refs!(PACKED_REF_UNSORTED, "packedRefUnsorted", "fsck.packedRefUnsorted", "receive.fsck.packedRefUnsorted", "fetch.fsck.packedRefUnsorted", Error);
msg_refs!(EMPTY_PACKED_REFS_FILE, "emptyPackedRefsFile", "fsck.emptyPackedRefsFile", "receive.fsck.emptyPackedRefsFile", "fetch.fsck.emptyPackedRefsFile", Info);
msg_refs!(BAD_REFTABLE_TABLE_NAME, "badReftableTableName", "fsck.badReftableTableName", "receive.fsck.badReftableTableName", "fetch.fsck.badReftableTableName", Warn);

/// Every row this port implements, for severity resolution and for telling a
/// misspelled `fsck.<x>` key from a real one.
pub const MSGS: &[Msg] = &[
    BAD_PARENT_SHA1,
    MISSING_AUTHOR,
    MULTIPLE_AUTHORS,
    MISSING_COMMITTER,
    MISSING_NAME_BEFORE_EMAIL,
    BAD_NAME,
    BAD_EMAIL,
    MISSING_EMAIL,
    MISSING_SPACE_BEFORE_EMAIL,
    MISSING_SPACE_BEFORE_DATE,
    ZERO_PADDED_DATE,
    BAD_DATE_OVERFLOW,
    BAD_DATE,
    BAD_TIMEZONE,
    NUL_IN_COMMIT,
    UNTERMINATED_HEADER,
    NUL_IN_HEADER,
    MISSING_TREE,
    BAD_TREE_SHA1,
    NULL_SHA1,
    FULL_PATHNAME,
    HAS_DOT,
    HAS_DOTDOT,
    HAS_DOTGIT,
    ZERO_PADDED_FILEMODE,
    BAD_FILEMODE,
    DUPLICATE_ENTRIES,
    TREE_NOT_SORTED,
    LARGE_PATHNAME,
    EMPTY_NAME,
    MISSING_OBJECT,
    BAD_OBJECT_SHA1,
    MISSING_TYPE_ENTRY,
    MISSING_TYPE,
    BAD_TYPE,
    MISSING_TAG_ENTRY,
    MISSING_TAG,
    MISSING_TAGGER_ENTRY,
    BAD_TAG_NAME,
    EXTRA_HEADER_ENTRY,
    BAD_TREE,
    BAD_GPGSIG,
    BAD_HEADER_CONTINUATION,
    UNKNOWN_TYPE,
    GITMODULES_SYMLINK,
    GITATTRIBUTES_SYMLINK,
    GITIGNORE_SYMLINK,
    MAILMAP_SYMLINK,
    GITMODULES_PARSE,
    GITMODULES_NAME,
    GITMODULES_URL,
    GITMODULES_PATH,
    GITMODULES_UPDATE,
    GITATTRIBUTES_LARGE,
    GITATTRIBUTES_LINE_LENGTH,
    GITMODULES_LARGE,
    GITMODULES_MISSING,
    GITMODULES_BLOB,
    GITATTRIBUTES_MISSING,
    GITATTRIBUTES_BLOB,
    BAD_REF_NAME,
    BAD_REF_FILETYPE,
    BAD_REF_CONTENT,
    BAD_REF_OID,
    BAD_HEAD_TARGET,
    BAD_REFERENT_NAME,
    REF_MISSING_NEWLINE,
    TRAILING_REF_CONTENT,
    SYMLINK_REF,
    SYMREF_TARGET_IS_NOT_A_REF,
    BAD_PACKED_REF_HEADER,
    BAD_PACKED_REF_ENTRY,
    PACKED_REF_ENTRY_NOT_TERMINATED,
    PACKED_REF_UNSORTED,
    EMPTY_PACKED_REFS_FILE,
    BAD_REFTABLE_TABLE_NAME,
];


/// One reported defect: the table row that names it plus the rendered text.
pub struct Finding {
    /// The row, which decides the severity and prints the `<msg-id>:` prefix.
    pub msg: &'static Msg,
    /// The message body, already formatted (`nulInHeader` and `badTagName`
    /// interpolate).
    pub text: String,
}

/// Which of the three variable families the caller reads, which also picks the
/// `--strict` behaviour and where each configuration failure surfaces.
///
/// The three never fall back on one another. `git help config`, under
/// `fsck.<msg-id>`: "the `receive.fsck.<msg-id>` and `fetch.fsck.<msg-id>`
/// variables will not fall back on the `fsck.<msg-id>` configuration if they
/// aren't set. To uniformly configure the same fsck settings in different
/// circumstances, all three of them must be set to the same values."
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MsgSource {
    /// `fsck.<msg-id>` / `fsck.skipList`, read by `git_fsck_config()`
    /// (`fsck.c:1440`) with `--strict` honoured.
    Fsck { strict: bool },
    /// `receive.fsck.<msg-id>` / `receive.fsck.skipList`, read by
    /// `receive_pack_config()` (`builtin/receive-pack.c:174`). The transfer
    /// check always runs `index-pack`/`unpack-objects` with `--strict`, so a
    /// defaulted warning is an error here even though the same object only
    /// warns under a plain `git fsck`.
    Receive,
    /// `fetch.fsck.<msg-id>` / `fetch.fsck.skipList`, read by
    /// `fetch_pack_fsck_config()` (`fetch-pack.c:1954`). Identical to
    /// [`MsgSource::Receive`] in every respect but the variable names and the
    /// capital `S` in its unknown-id warning — `fetch-pack.c:1978` spells it
    /// `Skipping unknown msg id '%s'`, `builtin/receive-pack.c:193` spells it
    /// `skipping unknown msg id '%s'`. `index-pack` gets the list as
    /// `--strict<list>` (`fetch-pack.c:1061`) and its options carry
    /// `.strict = 1` (`fsck.c:1403`, the `FSCK_OPTIONS_MISSING_GITMODULES` row),
    /// hence the same warning promotion.
    Fetch,
}

/// The resolved severity of every message id plus the skipped-object set —
/// `fsck.c`'s `struct fsck_options` fields `msg_type` and `skiplist`.
pub struct MsgConfig {
    /// Severity per `Msg::id`.
    levels: HashMap<&'static str, Severity>,
    /// Object ids the skip list names; every message about them is dropped.
    skip: HashSet<ObjectId>,
    /// A `die()` that `git fsck` reaches while reading its own configuration,
    /// but `receive-pack` and `fetch-pack` only reach inside the
    /// `index-pack`/`unpack-objects` child they hand `--strict=<types>` to — so
    /// the failure arrives with that child's abnormal exit rather than the
    /// session dying before the advertisement (`receive-pack`) or before the
    /// negotiation (`fetch`).
    ///
    /// Which failures those are follows from *where* git runs each check.
    /// `is_valid_msg_type()` — all `receive.fsck.`/`fetch.fsck.` variables go
    /// through it — calls `parse_msg_id()` then `parse_msg_type()`, so a bad
    /// *value* dies in the parent. The demote rule (`fsck.c:176`) and
    /// `oidset_parse_file()` (`fsck.c:207`) live in `fsck_set_msg_type()` /
    /// `fsck_set_msg_types()`, which the parent never calls: it only appends the
    /// token to the `--strict` list. Both therefore die in the child. Confirmed
    /// against git 2.55.0: with `fetch.fsckObjects` unset,
    /// `fetch.fsck.nulInHeader=warn` and `fetch.fsck.skipList=/nope` fetch
    /// cleanly, and with it set they die `Cannot demote nulinheader to warn` /
    /// `could not open object name list: /nope`, each followed by
    /// `fatal: index-pack failed`.
    pub deferred_fatal: Option<String>,
}

impl MsgConfig {
    /// Resolve every severity from the repository's configuration.
    ///
    /// Returns the message git dies with — without its `fatal: ` prefix — for
    /// a bad value (`Unknown fsck message type`) or, under `git fsck` only, a
    /// misspelled id (`Unhandled message id`). The two failures the transfer
    /// sides only reach inside their child land in [`Self::deferred_fatal`].
    pub fn new(repo: &gix::Repository, source: MsgSource) -> Result<Self, String> {
        let config = repo.config_snapshot();
        // `fsck_options_init()` gives both transfer paths a `strict` option set
        // (`fsck.c:1403`, the `FSCK_OPTIONS_MISSING_GITMODULES` row every
        // `index-pack`/`unpack-objects` uses), so every *defaulted* warning is an
        // error there.
        let strict = matches!(
            source,
            MsgSource::Fsck { strict: true } | MsgSource::Receive | MsgSource::Fetch
        );
        let mut deferred_fatal: Option<String> = None;
        let mut levels = HashMap::with_capacity(MSGS.len());
        for m in MSGS {
            // Every row has all three spellings: git's three config callbacks
            // each match their whole family without consulting the id.
            let key = match source {
                MsgSource::Fsck { .. } => m.fsck_key,
                MsgSource::Receive => m.receive_key,
                MsgSource::Fetch => m.fetch_key,
            };
            let level = match config.string(key) {
                Some(v) => {
                    let value = v.to_string();
                    // `is_valid_msg_type()` runs in the transfer paths' own
                    // config callbacks, so an unknown *value* is fatal on all
                    // three.
                    let level = parse_severity(&value)?;
                    if m.default == Severity::Fatal && level != Severity::Error {
                        let text = format!("Cannot demote {} to {value}", m.id.to_lowercase());
                        match source {
                            MsgSource::Fsck { .. } => return Err(text),
                            MsgSource::Receive | MsgSource::Fetch => {
                                deferred_fatal.get_or_insert(text);
                            }
                        }
                    }
                    level
                }
                // `fsck_msg_severity()`: an unconfigured warning becomes an
                // error under `--strict`; a configured one, and an
                // info-severity default, are left alone.
                None if strict && m.default == Severity::Warn => Severity::Error,
                None => m.default,
            };
            levels.insert(m.id, level);
        }

        // git validates *every* variable in the family, including the ids whose
        // check this port does not perform, and diagnoses one it does not know
        // at all.
        let (section, subsection) = match source {
            MsgSource::Fsck { .. } => ("fsck", None),
            MsgSource::Receive => ("receive", Some("fsck")),
            MsgSource::Fetch => ("fetch", Some("fsck")),
        };
        for name in value_names(&config, section, subsection) {
            let lower = name.to_lowercase();
            if lower == "skiplist" {
                continue;
            }
            let known = MSGS.iter().any(|m| m.id.eq_ignore_ascii_case(&name));
            if known {
                continue;
            }
            // `git help config`: an unknown `fsck.<msg-id>` kills fsck, while
            // the same under `receive.fsck.`/`fetch.fsck.` is only a warning.
            // The two warnings differ in one byte — see [`MsgSource::Fetch`].
            match source {
                MsgSource::Fsck { .. } => return Err(format!("Unhandled message id: {lower}")),
                MsgSource::Receive => eprintln!("warning: skipping unknown msg id '{lower}'"),
                MsgSource::Fetch => eprintln!("warning: Skipping unknown msg id '{lower}'"),
            }
        }

        let skip_key = match source {
            MsgSource::Fsck { .. } => "fsck.skipList",
            MsgSource::Receive => "receive.fsck.skipList",
            MsgSource::Fetch => "fetch.fsck.skipList",
        };
        let skip = match config.string(skip_key) {
            Some(path) => match read_skip_list(&path.to_string()) {
                Ok(skip) => skip,
                // `oidset_parse_file()` runs where the checking runs, so the
                // transfer sides hit this inside their child.
                Err(text) => match source {
                    MsgSource::Fsck { .. } => return Err(text),
                    MsgSource::Receive | MsgSource::Fetch => {
                        deferred_fatal.get_or_insert(text);
                        HashSet::new()
                    }
                },
            },
            None => HashSet::new(),
        };
        Ok(Self {
            levels,
            skip,
            deferred_fatal,
        })
    }

    /// `fsck.c::report()` minus the printing: the severity a finding about
    /// `oid` is reported at, or `Ignore` when it is suppressed.
    pub fn severity(&self, finding: &Finding, oid: &ObjectId) -> Severity {
        let level = self.severity_of(finding.msg);
        if level != Severity::Ignore && self.skip.contains(oid) {
            return Severity::Ignore;
        }
        level
    }

    /// `fsck.c::fsck_msg_type()` on its own, for the reference-database checks.
    /// They report through `fsck_report_ref()`, which — unlike `report()` —
    /// never consults the skip list: that list holds object ids, and a ref
    /// finding names a path.
    pub fn severity_of(&self, msg: &Msg) -> Severity {
        self.levels.get(msg.id).copied().unwrap_or(msg.default)
    }
}

/// Every value name configured in `[<section> "<subsection>"]`, across all
/// files of the snapshot, so a misspelled id can be diagnosed.
fn value_names(
    config: &gix::config::Snapshot<'_>,
    section: &str,
    subsection: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(sections) = config.plumbing().sections_by_name(section) else {
        return out;
    };
    for s in sections {
        let sub = s.header().subsection_name().map(|n| n.to_string());
        if sub.as_deref() != subsection {
            continue;
        }
        out.extend(s.body().value_names().map(|raw| raw.to_string()));
    }
    out
}

/// `fsck.c::parse_msg_type` — the three names, compared case-sensitively.
pub(super) fn parse_severity(value: &str) -> Result<Severity, String> {
    match value {
        "error" => Ok(Severity::Error),
        "warn" => Ok(Severity::Warn),
        "ignore" => Ok(Severity::Ignore),
        other => Err(format!("Unknown fsck message type: '{other}'")),
    }
}

/// `oidset.c::oidset_parse_file_carefully` (`oidset.c:73`), which
/// `fsck_set_msg_types()` reaches for `skiplist=<path>`: one object id per line.
///
/// Its own comment: "Allow trailing comments, leading whitespace (including
/// before commits), and empty or whitespace only lines." The order matters and is
/// reproduced here — the line is first truncated at its *first* `#`, wherever it
/// sits, and only then trimmed. A `<oid>   # note` line therefore names the oid,
/// which trimming first and testing `starts_with('#')` would have rejected.
///
/// Both failures are `die()`s, and the caller decides whether they surface here
/// or inside a transfer's child; see [`MsgConfig::deferred_fatal`].
pub(super) fn read_skip_list(path: &str) -> Result<HashSet<ObjectId>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| format!("could not open object name list: {path}"))?;
    let mut out = HashSet::new();
    for line in text.lines() {
        let line = match line.find('#') {
            Some(hash) => &line[..hash],
            None => line,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // `parse_oid_hex_algop(...) || *p != '\0'`: the whole remainder of the
        // line has to be one full-length id.
        let id = ObjectId::from_hex(line.as_bytes())
            .map_err(|_| format!("invalid object name: {line}"))?;
        out.insert(id);
    }
    Ok(out)
}

// ===========================================================================
// The reference-database check — `git refs verify`
// ===========================================================================
//
// `builtin/fsck.c::fsck_refs()` checks nothing itself: it runs `git refs verify`
// as a child, forwarding `--verbose` and `--strict`, and ORs `ERROR_REFS` into
// the exit code when that child fails. `cmd_refs_verify()` in turn calls
// `refs_fsck()` once per worktree, which dispatches to the storage backend's
// `fsck` — for the files backend `files_fsck()` in `refs/files-backend.c`, which walks
// `$GIT_DIR/refs`, then the root refs directly under `$GIT_DIR`, then hands
// `packed-refs` to `packed_fsck()` in `refs/packed-backend.c`.
//
// All three are ported here, and both entry points reach them: [`fsck`] for
// `--references`, and `git refs verify` itself. Unlike the object checks the
// findings are reported against a *path* rather than an object id, through
// `fsck_report_ref()`:
//
// ```text
// error: refs/heads/x: badRefName: invalid refname format
// warning: packed-refs: emptyPackedRefsFile: file is empty
// ```
//
// `fsck_report_ref()` deliberately does not consult `fsck.skipList` — that list
// holds object ids and these findings name a path — but it does go through the
// same `fsck_msg_type()`, so `fsck.<msg-id>` behaves exactly as it does for the
// object checks. `--strict` promotes a *defaulted* `Warn` to an error, which
// among the reference ids is only `badReftableTableName`: the reftable
// backend's table-name check (`reftable_fsck_error_handler()`,
// refs/reftable-backend.c:2747-2767).
//
// In a reftable repository `refs_fsck()` dispatches to `reftable_be_fsck()`
// (refs/reftable-backend.c:2769-2860), which the ref store performs
// ([`gix::Repository::reftable_fsck`]); its findings go through the same
// `fsck_report_ref()` here.
//
// ### Known divergences
//
//  1. **Report order within one directory follows `readdir()`.** git's
//     `dir_iterator_begin(path, 0)` is unsorted, so it reports the refs of a
//     directory in whatever order the filesystem returns them;
//     `std::fs::read_dir` is the same `readdir()` over the same directory, so
//     the two agree in practice, but neither order is guaranteed. Directories
//     are descended into as they are met, which is git's pre-order traversal.
//  2. **An I/O failure part way through a directory is skipped rather than
//     reported.** git prints `failed to iterate over '<dir>'` and fails; here
//     only the failure to open the top of `refs/` is reported, as
//     `cannot open directory <dir>`.

/// One worktree as `cmd_refs_verify()` sees it.
/// `get_worktrees_without_reading_head()` yields the main worktree first and
/// then each linked one.
struct RefWorktree {
    /// `wt->id`, `None` for the main worktree. Linked worktrees prefix every
    /// refname they report with `worktrees/<id>/`.
    id: Option<Vec<u8>>,
    /// `refs->base.gitdir`: `$GIT_DIR` for the main worktree,
    /// `$GIT_COMMON_DIR/worktrees/<id>` for a linked one. Both `refs/` and the
    /// root refs are looked for here.
    gitdir: PathBuf,
}

impl RefWorktree {
    /// `is_main_worktree()`.
    fn is_main(&self) -> bool {
        self.id.is_none()
    }

    /// The `worktrees/<id>/` prefix `files_fsck_refs_dir()` and
    /// `files_fsck_root_ref()` put in front of every refname of a linked
    /// worktree.
    fn refname_prefix(&self) -> Vec<u8> {
        match &self.id {
            None => Vec::new(),
            Some(id) => {
                let mut prefix = b"worktrees/".to_vec();
                prefix.extend_from_slice(id);
                prefix.push(b'/');
                prefix
            }
        }
    }
}

/// `refs.c::refs_fsck()` over every worktree — the whole of `git refs verify`.
///
/// Returns `true` when a finding was reported at error severity, which is what
/// `fsck_refs()` turns into `ERROR_REFS` and what makes `git refs verify` fail.
pub fn fsck_refs(repo: &gix::Repository, cfg: &MsgConfig, verbose: bool) -> bool {
    let mut check = RefCheck {
        cfg,
        verbose,
        common_dir: repo.common_dir().to_path_buf(),
        workdir: repo.workdir().map(Path::to_path_buf),
        hexsz: repo.object_hash().len_in_hex(),
        failed: false,
    };

    for wt in ref_worktrees(repo) {
        // `refs_fsck()` announces itself once per worktree, before dispatching
        // to the backend.
        if verbose {
            eprintln!("Checking references consistency");
        }
        if crate::refstore::is_reftable(repo) {
            check.reftable_fsck(repo, &wt);
        } else {
            check.files_fsck(&wt);
        }
    }
    check.failed
}

/// `get_worktrees_without_reading_head()`: the main worktree, then each linked
/// one. A linked worktree whose working tree is gone still has its refs
/// checked, which is why the proxy is never resolved into a repository here.
fn ref_worktrees(repo: &gix::Repository) -> Vec<RefWorktree> {
    let mut out = vec![RefWorktree {
        id: None,
        gitdir: repo.common_dir().to_path_buf(),
    }];
    if let Ok(worktrees) = repo.worktrees() {
        for proxy in worktrees {
            out.push(RefWorktree {
                id: Some(proxy.id().to_vec()),
                gitdir: proxy.git_dir().to_path_buf(),
            });
        }
    }
    out
}

/// `struct fsck_options` as the reference checks use it, plus the paths and the
/// hash width they read back off the ref store.
struct RefCheck<'a> {
    /// Severities from `fsck.<msg-id>`, resolved once by [`MsgConfig`].
    cfg: &'a MsgConfig,
    /// `o->verbose`: the `Checking <ref>` trace on stderr.
    verbose: bool,
    /// `refs->gitcommondir`, which is where a root ref's *file* lives even when
    /// the refname is prefixed with `worktrees/<id>/`, and where `packed-refs`
    /// always lives.
    common_dir: PathBuf,
    /// The working directory, used only to render the `packed-refs` path in the
    /// `--verbose` trace the way git does — relative to where the command runs.
    workdir: Option<PathBuf>,
    /// `the_hash_algo->hexsz`.
    hexsz: usize,
    /// Set once any finding is reported at error severity.
    failed: bool,
}

impl RefCheck<'_> {
    /// `fsck.c::fsck_report_ref()` plus `fsck_refs_error_function()`: resolve
    /// the severity, drop the finding when it is `ignore`, and print
    /// `error: <path>: <msg-id>: <text>` or the `warning:` form.
    ///
    /// Returns git's non-zero result, i.e. whether this was reported as an
    /// error — several callers stop checking a ref once one fires. Everything
    /// is written as bytes because a refname need not be valid UTF-8 and git
    /// passes it through untouched.
    fn report(&mut self, path: &[u8], msg: &'static Msg, text: &[u8]) -> bool {
        // `fsck_vreport()`: FATAL is reported as ERROR and INFO as WARN.
        let level = match self.cfg.severity_of(msg) {
            Severity::Ignore => return false,
            Severity::Info => Severity::Warn,
            Severity::Fatal => Severity::Error,
            other => other,
        };
        let warn = level == Severity::Warn;

        let mut line = Vec::with_capacity(path.len() + text.len() + 32);
        line.extend_from_slice(if warn {
            b"warning: ".as_slice()
        } else {
            b"error: ".as_slice()
        });
        line.extend_from_slice(path);
        line.extend_from_slice(b": ");
        line.extend_from_slice(msg.id.as_bytes());
        line.extend_from_slice(b": ");
        line.extend_from_slice(text);
        line.push(b'\n');
        let _ = std::io::Write::write_all(&mut std::io::stderr(), &line);

        if warn {
            return false;
        }
        self.failed = true;
        true
    }

    /// `reftable_be_fsck()` (refs/reftable-backend.c:2769-2860), performed by
    /// the ref store: each table-name and reference problem is reported through
    /// [`Self::report`], each progress message printed under `--verbose`
    /// (`reftable_fsck_verbose_handler()`), and a stack that cannot be read is
    /// git's `error()` and a failure.
    fn reftable_fsck(&mut self, repo: &gix::Repository, wt: &RefWorktree) {
        let verbose = self.verbose;
        let worktree = wt.id.as_deref().map(gix::bstr::BStr::new);
        let result = repo.reftable_fsck(
            worktree,
            &mut |finding| {
                let msg = MSGS.iter().find(|m| m.id == finding.msg_id).expect("git's reference message ids are all rows");
                i32::from(self.report(finding.path, msg, finding.message.as_bytes()))
            },
            &mut |progress| {
                if verbose {
                    eprintln!("{progress}");
                }
            },
        );
        match result {
            Ok(errors) => self.failed |= errors,
            Err(err) => {
                eprintln!("error: {err}");
                self.failed = true;
            }
        }
    }

    /// `refs/files-backend.c::files_fsck()`.
    fn files_fsck(&mut self, wt: &RefWorktree) {
        self.files_fsck_refs_dir(wt);
        self.for_each_root_ref(wt);
        // `packed-refs` is shared, so only the main worktree checks it.
        if wt.is_main() {
            self.packed_fsck();
        }
    }

    /// `files_fsck_refs_dir()`: every file below `$GIT_DIR/refs`, named
    /// `refs/<relative path>` and prefixed with `worktrees/<id>/` for a linked
    /// worktree. A missing directory is an error for the main worktree and
    /// silently fine for a linked one, which need not have any per-worktree ref.
    fn files_fsck_refs_dir(&mut self, wt: &RefWorktree) {
        let root = wt.gitdir.join("refs");
        let read = match std::fs::read_dir(&root) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !wt.is_main() => return,
            Err(e) => {
                eprintln!("error: cannot open directory {}: {e}", root.display());
                self.failed = true;
                return;
            }
        };
        let mut prefix = wt.refname_prefix();
        prefix.extend_from_slice(b"refs");
        self.walk_refs_dir(read, &prefix);
    }

    /// One level of git's `dir_iterator`, which is unsorted and pre-order: an
    /// entry is yielded as `readdir()` returns it, and a directory is descended
    /// into immediately rather than after its siblings. `dir_iterator` `lstat`s,
    /// so a symlink stays a symlink.
    fn walk_refs_dir(&mut self, read: std::fs::ReadDir, refname: &[u8]) {
        for entry in read {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.as_bytes();

            let mut child = refname.to_vec();
            child.push(b'/');
            child.extend_from_slice(name);

            if meta.is_dir() {
                // `if (S_ISDIR(iter->st.st_mode)) continue;` — the directory is
                // not itself a ref, but its contents are visited next.
                if let Ok(read) = std::fs::read_dir(&path) {
                    self.walk_refs_dir(read, &child);
                }
                continue;
            }

            // Lock files are skipped, but a name that *starts* with a dot is not
            // a lock file — it is an invalid refname that must still be reported.
            if name.first() != Some(&b'.') && name.ends_with(b".lock") {
                continue;
            }

            self.files_fsck_ref(&child, &path, &meta);
        }
    }

    /// `for_each_root_ref()` feeding `files_fsck_root_ref()`: the files directly
    /// under `$GIT_DIR` whose names `is_root_ref()` accepts. Their *file* is
    /// looked up under `gitcommondir` by the already-prefixed refname, which is
    /// how a linked worktree's `HEAD` resolves to
    /// `$GIT_COMMON_DIR/worktrees/<id>/HEAD`. Both the `get_dtype()` filter and
    /// the `stat()` that follows it resolve symlinks, so a symlinked root ref is
    /// read through rather than reported as a `symlinkRef`.
    fn for_each_root_ref(&mut self, wt: &RefWorktree) {
        let Ok(read) = std::fs::read_dir(&wt.gitdir) else {
            return;
        };
        let prefix = wt.refname_prefix();
        for entry in read {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let name = name.as_bytes();
            if name.first() == Some(&b'.') || name.ends_with(b".lock") {
                continue;
            }
            if !entry.path().is_file() || !super::for_each_ref::is_root_ref(name) {
                continue;
            }

            let mut refname = prefix.clone();
            refname.extend_from_slice(name);
            let path = self.common_dir.join(OsStr::from_bytes(&refname));
            let meta = match path.metadata() {
                Ok(meta) => meta,
                // Raced away between the readdir and the stat.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    eprintln!("error: failed to read ref: '{}': {e}", path.display());
                    self.failed = true;
                    continue;
                }
            };
            self.files_fsck_ref(&refname, &path, &meta);
        }
    }

    /// `files_fsck_ref()`: the two per-ref checks, gated on the file being a
    /// regular file or a symlink.
    fn files_fsck_ref(&mut self, refname: &[u8], path: &Path, meta: &std::fs::Metadata) {
        if self.verbose {
            let mut line = b"Checking ".to_vec();
            line.extend_from_slice(refname);
            line.push(b'\n');
            let _ = std::io::Write::write_all(&mut std::io::stderr(), &line);
        }

        let ty = meta.file_type();
        if !ty.is_file() && !ty.is_symlink() {
            self.report(refname, &BAD_REF_FILETYPE, b"unexpected file type");
            return;
        }

        // git runs both functions and ORs their results; neither short-circuits
        // the other, so a badly named ref still has its contents checked.
        self.files_fsck_refs_name(refname);
        self.files_fsck_refs_content(refname, path, ty.is_symlink());
    }

    /// `files_fsck_refs_name()`. Root refs are one-component names that
    /// `check_refname_format()` would reject, so they are waived outright.
    fn files_fsck_refs_name(&mut self, refname: &[u8]) {
        if super::for_each_ref::is_root_ref(refname) {
            return;
        }
        if !super::check_ref_format::check_refname_format(refname, 0) {
            self.report(refname, &BAD_REF_NAME, b"invalid refname format");
        }
    }

    /// `files_fsck_refs_content()`: parse the ref file the way
    /// `parse_loose_ref_contents()` does and report what it rejects.
    fn files_fsck_refs_content(&mut self, refname: &[u8], path: &Path, is_symlink: bool) {
        if is_symlink {
            self.report(
                refname,
                &SYMLINK_REF,
                b"use deprecated symbolic link for symref",
            );
            // git resolves the link and, when it lands inside `$GIT_DIR`,
            // reports the referent as the path relative to it — so a symlink to
            // `.git/refs/heads/main` reads as the refname `refs/heads/main`.
            // Anything outside is reported as the absolute path it resolved to,
            // which `check_refname_format()` then rejects.
            // The two sides are resolved differently on purpose, exactly as git
            // does it: the link target through `strbuf_add_real_path()`, which
            // follows symlinks, and the git directory through
            // `strbuf_add_absolute_path()` + `strbuf_normalize_path()`, which do
            // not. So a git directory reached through a symlinked path does not
            // strip, and the referent is reported absolute.
            let real = real_path(path, MAX_SYMLINKS);
            let base = absolute_path(&self.common_dir);
            let referent = real.strip_prefix(&base).unwrap_or(real.as_path());
            let referent = referent.as_os_str().as_bytes().to_vec();
            self.files_fsck_symref_target(refname, &referent, true);
            return;
        }

        let content = match std::fs::read(path) {
            Ok(content) => content,
            // Removed by a concurrent process between the walk and the read.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                eprintln!("error: cannot read ref file '{}': {e}", path.display());
                self.failed = true;
                return;
            }
        };

        match parse_loose_ref_contents(&content, self.hexsz) {
            LooseRef::Symref { referent } => {
                self.files_fsck_symref_target(refname, referent, false);
            }
            LooseRef::Oid { id, trailing } => {
                // C reads a NUL-terminated buffer, so "nothing left" and "an
                // empty rest" are the same thing.
                if trailing.is_empty() {
                    self.report(refname, &REF_MISSING_NEWLINE, b"misses LF at the end");
                    return;
                }
                if trailing != b"\n".as_slice() {
                    let mut text = b"has trailing garbage: '".to_vec();
                    text.extend_from_slice(trailing);
                    text.push(b'\'');
                    self.report(refname, &TRAILING_REF_CONTENT, &text);
                    return;
                }
                // `refs.c::refs_fsck_ref()`.
                if id.is_null() {
                    let text = format!("points to invalid object ID '{id}'");
                    self.report(refname, &BAD_REF_OID, text.as_bytes());
                }
            }
            // git prints the file's contents, right-trimmed, as the whole
            // message.
            LooseRef::Broken => {
                let text = rtrim(&content).to_vec();
                self.report(refname, &BAD_REF_CONTENT, &text);
            }
        }
    }

    /// `files_fsck_symref_target()` plus `refs.c::refs_fsck_symref()`.
    ///
    /// `referent` is the raw remainder of a `ref: ...` line, newline included;
    /// a symlink's referent has no line terminator to check, which is what
    /// `symbolic_link` selects.
    fn files_fsck_symref_target(&mut self, refname: &[u8], referent: &[u8], symbolic_link: bool) {
        let orig_len = referent.len();
        let orig_last_byte = referent.last().copied().unwrap_or(0);
        let target = if symbolic_link {
            referent
        } else {
            rtrim(referent)
        };

        if !symbolic_link {
            // Exactly one trailing LF is the well-formed case: anything else is
            // either a missing terminator or trailing junk, and both can fire.
            if target.len() == orig_len || (target.len() < orig_len && orig_last_byte != b'\n') {
                self.report(refname, &REF_MISSING_NEWLINE, b"misses LF at the end");
            }
            if target.len() != orig_len && target.len() + 1 != orig_len {
                self.report(
                    refname,
                    &TRAILING_REF_CONTENT,
                    b"has trailing whitespaces or newlines",
                );
            }
        }

        // `parse_worktree_ref()`: a linked worktree's `worktrees/<id>/HEAD` is
        // still HEAD as far as the target check is concerned.
        if strip_worktree_prefix(refname) == b"HEAD".as_slice() && !target.starts_with(b"refs/heads/") {
            let mut text = b"HEAD points to non-branch '".to_vec();
            text.extend_from_slice(target);
            text.push(b'\'');
            if self.report(refname, &BAD_HEAD_TARGET, &text) {
                return;
            }
        }

        if super::for_each_ref::is_root_ref(target) {
            return;
        }

        if !super::check_ref_format::check_refname_format(target, 0) {
            let mut text = b"points to invalid refname '".to_vec();
            text.extend_from_slice(target);
            text.push(b'\'');
            if self.report(refname, &BAD_REFERENT_NAME, &text) {
                return;
            }
        }

        if !target.starts_with(b"refs/") && !target.starts_with(b"worktrees/") {
            let mut text = b"points to non-ref target '".to_vec();
            text.extend_from_slice(target);
            text.push(b'\'');
            self.report(refname, &SYMREF_TARGET_IS_NOT_A_REF, &text);
        }
    }

    /// `refs/packed-backend.c::packed_fsck()`.
    fn packed_fsck(&mut self) {
        let path = self.common_dir.join("packed-refs");
        if self.verbose {
            let label = self
                .workdir
                .as_deref()
                .and_then(|work| path.strip_prefix(work).ok())
                .unwrap_or(path.as_path());
            eprintln!("Checking packed-refs file {}", label.display());
        }

        // `open_nofollow()`: a symlinked `packed-refs` is a finding, not
        // something to follow.
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                eprintln!("error: unable to open '{}': {e}", path.display());
                self.failed = true;
                return;
            }
        };
        if meta.file_type().is_symlink() {
            self.report(
                b"packed-refs",
                &BAD_REF_FILETYPE,
                b"not a regular file but a symlink",
            );
            return;
        }
        if !meta.is_file() {
            self.report(b"packed-refs", &BAD_REF_FILETYPE, b"not a regular file");
            return;
        }

        let buf = match std::fs::read(&path) {
            Ok(buf) => buf,
            Err(e) => {
                eprintln!("error: unable to open '{}': {e}", path.display());
                self.failed = true;
                return;
            }
        };
        // `allocate_snapshot_buffer()` fails on a zero-length file.
        if buf.is_empty() {
            self.report(b"packed-refs", &EMPTY_PACKED_REFS_FILE, b"file is empty");
            return;
        }

        let mut sorted = false;
        // The sortedness pass indexes past each line's hash, so git only runs it
        // once the content pass has confirmed every line parses.
        if !self.packed_fsck_ref_content(&buf, &mut sorted) && sorted {
            self.packed_fsck_ref_sorted(&buf);
        }
    }

    /// `packed_fsck_ref_content()`: the header line, then alternating main and
    /// optional `^peeled` lines.
    fn packed_fsck_ref_content(&mut self, buf: &[u8], sorted: &mut bool) -> bool {
        let mut failed = false;
        let mut at = 0usize;
        let mut line_number = 1u64;

        let mut eol = self.packed_fsck_ref_next_line(buf, at, line_number, &mut failed);
        // Only a leading '#' is a header; anything else is read as an entry,
        // which is why a headerless `packed-refs` reports `badPackedRefEntry`
        // rather than `badPackedRefHeader`.
        if buf[at] == b'#' {
            failed |= self.packed_fsck_ref_header(&buf[at..eol], sorted);
            at = eol + 1;
            line_number += 1;
        }

        while at < buf.len() {
            eol = self.packed_fsck_ref_next_line(buf, at, line_number, &mut failed);
            failed |= self.packed_fsck_ref_main_line(&buf[at..eol], line_number);
            at = eol + 1;
            line_number += 1;
            if at < buf.len() && buf[at] == b'^' {
                eol = self.packed_fsck_ref_next_line(buf, at, line_number, &mut failed);
                failed |= self.packed_fsck_ref_peeled_line(&buf[at..eol], line_number);
                at = eol + 1;
                line_number += 1;
            }
        }
        failed
    }

    /// `packed_fsck_ref_next_line()`: the offset of the line's `\n`, or the end
    /// of the buffer once the missing terminator has been reported.
    fn packed_fsck_ref_next_line(
        &mut self,
        buf: &[u8],
        at: usize,
        line_number: u64,
        failed: &mut bool,
    ) -> usize {
        match buf[at..].iter().position(|&b| b == b'\n') {
            Some(off) => at + off,
            None => {
                let mut text = b"'".to_vec();
                text.extend_from_slice(&buf[at..]);
                text.extend_from_slice(b"' is not terminated with a newline");
                *failed |= self.report(
                    packed_entry(line_number).as_bytes(),
                    &PACKED_REF_ENTRY_NOT_TERMINATED,
                    &text,
                );
                buf.len()
            }
        }
    }

    /// `packed_fsck_ref_header()`, which also decides whether the sortedness
    /// pass runs at all.
    fn packed_fsck_ref_header(&mut self, line: &[u8], sorted: &mut bool) -> bool {
        const PREFIX: &[u8] = b"# pack-refs with: ";
        let Some(traits) = line.strip_prefix(PREFIX) else {
            let mut text = b"'".to_vec();
            text.extend_from_slice(line);
            text.extend_from_slice(b"' does not start with '# pack-refs with: '");
            return self.report(b"packed-refs.header", &BAD_PACKED_REF_HEADER, &text);
        };
        *sorted = traits.split(|&b| b == b' ').any(|t| t == b"sorted".as_slice());
        false
    }

    /// `packed_fsck_ref_main_line()`: `<oid> SP <refname>`.
    fn packed_fsck_ref_main_line(&mut self, line: &[u8], line_number: u64) -> bool {
        let entry = packed_entry(line_number);
        let path = entry.as_bytes();

        let Some(id) = parse_oid_prefix(line, self.hexsz) else {
            let mut text = b"'".to_vec();
            text.extend_from_slice(line);
            text.extend_from_slice(b"' has invalid oid");
            return self.report(path, &BAD_PACKED_REF_ENTRY, &text);
        };

        let rest = &line[self.hexsz..];
        if !rest.first().is_some_and(|b| is_space(*b)) {
            let mut text = format!("has no space after oid '{id}' but with '").into_bytes();
            text.extend_from_slice(rest);
            text.push(b'\'');
            return self.report(path, &BAD_PACKED_REF_ENTRY, &text);
        }

        // Both of the remaining checks run; git overwrites its result rather
        // than returning after the first.
        let refname = &rest[1..];
        let mut failed = false;
        if refname.contains(&0) {
            let mut text = b"refname '".to_vec();
            text.extend_from_slice(refname);
            text.extend_from_slice(b"' contains NULL binaries");
            failed |= self.report(path, &BAD_PACKED_REF_ENTRY, &text);
        }
        if !super::check_ref_format::check_refname_format(refname, 0) {
            let mut text = b"has bad refname '".to_vec();
            text.extend_from_slice(refname);
            text.push(b'\'');
            failed |= self.report(path, &BAD_REF_NAME, &text);
        }
        failed
    }

    /// `packed_fsck_ref_peeled_line()`: `^<oid>`, with nothing after it. Every
    /// offset git reports is relative to what follows the `^`.
    fn packed_fsck_ref_peeled_line(&mut self, line: &[u8], line_number: u64) -> bool {
        let entry = packed_entry(line_number);
        let path = entry.as_bytes();
        let body = &line[1..];

        if parse_oid_prefix(body, self.hexsz).is_none() {
            let mut text = b"'".to_vec();
            text.extend_from_slice(body);
            text.extend_from_slice(b"' has invalid peeled oid");
            return self.report(path, &BAD_PACKED_REF_ENTRY, &text);
        }

        let rest = &body[self.hexsz..];
        if !rest.is_empty() {
            let mut text = b"has trailing garbage after peeled oid '".to_vec();
            text.extend_from_slice(rest);
            text.push(b'\'');
            return self.report(path, &BAD_PACKED_REF_ENTRY, &text);
        }
        false
    }

    /// `packed_fsck_ref_sorted()`: with the `sorted` trait advertised, every
    /// refname must be strictly greater than the one before it. git reports the
    /// first inversion and stops.
    ///
    /// `cmp_packed_refname()` compares raw bytes and treats the terminating
    /// newline as lower than every other byte, which is exactly how Rust orders
    /// the newline-free slices taken here.
    fn packed_fsck_ref_sorted(&mut self, buf: &[u8]) {
        let mut line_number = 1u64;
        let mut at = 0usize;
        let mut former: Option<&[u8]> = None;

        if buf[at] == b'#' {
            at = line_end(buf, at) + 1;
            line_number += 1;
        }

        while at < buf.len() {
            let eol = line_end(buf, at);
            // A refname is only well defined once the hash and its separator
            // are there; the content pass has normally proven that, but an
            // `fsck.badPackedRefEntry=ignore` can let a short line through.
            let Some(start) = at.checked_add(self.hexsz + 1).filter(|s| *s <= eol) else {
                return;
            };
            if buf[at] != b'^' {
                let current = &buf[start..eol];
                if let Some(previous) = former {
                    if previous >= current {
                        let mut text = b"refname '".to_vec();
                        text.extend_from_slice(current);
                        text.extend_from_slice(b"' is less than previous refname '");
                        text.extend_from_slice(previous);
                        text.push(b'\'');
                        self.report(
                            packed_entry(line_number).as_bytes(),
                            &PACKED_REF_UNSORTED,
                            &text,
                        );
                        return;
                    }
                }
                former = Some(current);
            }
            at = eol + 1;
            line_number += 1;
        }
    }
}

/// `MAXSYMLINKS`, the hop budget `strbuf_realpath()` gives a chain of symlinks.
const MAX_SYMLINKS: u32 = 32;

/// `strbuf_add_absolute_path()` followed by `strbuf_normalize_path()`: absolute
/// and lexically cleaned, with symlinks left alone.
///
/// The one surprising part is git's own: a relative path is joined onto `$PWD`
/// rather than `getcwd()` whenever the two name the same directory, so a
/// repository reached through a symlinked path keeps the symlinked spelling.
/// That is what decides whether a symlinked ref's referent is reported as a
/// refname or as an absolute path.
fn absolute_path(path: &Path) -> PathBuf {
    let mut out = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let base = match std::env::var_os("PWD") {
            Some(pwd) if Path::new(&pwd) != cwd && same_dir(Path::new(&pwd), &cwd) => {
                PathBuf::from(pwd)
            }
            _ => cwd,
        };
        base.join(path)
    };

    // `strbuf_normalize_path()`: purely lexical, so `..` is dropped along with
    // the component before it without consulting the filesystem.
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for c in out.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
            other => parts.push(other.as_os_str().to_os_string()),
        }
    }
    out = parts.iter().collect();
    out
}

/// Whether two paths name the same directory, by device and inode — git's
/// `stat()` comparison in `strbuf_add_absolute_path()`.
fn same_dir(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// `strbuf_realpath()`: the absolute path with every symlink resolved, keeping
/// whatever tail does not exist yet rather than failing on it.
///
/// That last part is the whole reason `std::fs::canonicalize` is not enough: a
/// ref symlinked to a branch that has not been created resolves to the refname
/// it *would* have, and git reports no finding for it. Returning an empty
/// referent there would instead be an invalid refname.
fn real_path(path: &Path, hops: u32) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    // A link whose target is missing: follow it by hand and resolve the target.
    if hops > 0 {
        if let Ok(target) = std::fs::read_link(path) {
            let joined = match path.parent() {
                Some(parent) if target.is_relative() => parent.join(target),
                _ => target,
            };
            return real_path(&joined, hops - 1);
        }
    }
    // Not a link either, so the tail simply does not exist; resolve the parent
    // and keep the name.
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            real_path(parent, hops).join(name)
        }
        _ => path.to_path_buf(),
    }
}

/// The `packed-refs line <n>` path a `packed-refs` finding is reported against.
fn packed_entry(line_number: u64) -> String {
    format!("packed-refs line {line_number}")
}

/// The offset of the `\n` ending the line at `at`, or the end of the buffer.
fn line_end(buf: &[u8], at: usize) -> usize {
    buf[at..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(buf.len(), |off| at + off)
}

/// C's `isspace()` over the C locale, which counts one byte `u8::is_ascii_whitespace`
/// leaves out: the vertical tab.
fn is_space(b: u8) -> bool {
    b == b' ' || (0x09..=0x0d).contains(&b)
}

/// `strbuf_rtrim()`.
fn rtrim(buf: &[u8]) -> &[u8] {
    let end = buf.iter().rposition(|b| !is_space(*b)).map_or(0, |i| i + 1);
    &buf[..end]
}

/// A full object id at the start of `buf`, as `parse_oid_hex_algop()` reads one:
/// exactly `hexsz` hex digits, with whatever follows left to the caller.
fn parse_oid_prefix(buf: &[u8], hexsz: usize) -> Option<ObjectId> {
    ObjectId::from_hex(buf.get(..hexsz)?).ok()
}

/// What `parse_loose_ref_contents()` made of a loose ref file.
enum LooseRef<'a> {
    /// A `ref: <target>` line; `referent` is everything after the whitespace
    /// that follows the prefix, newline included.
    Symref { referent: &'a [u8] },
    /// A hex object id; `trailing` is the rest of the buffer.
    Oid { id: ObjectId, trailing: &'a [u8] },
    /// Neither — git's `REF_ISBROKEN`.
    Broken,
}

/// `refs/files-backend.c::parse_loose_ref_contents()`.
fn parse_loose_ref_contents(buf: &[u8], hexsz: usize) -> LooseRef<'_> {
    if let Some(rest) = buf.strip_prefix(b"ref:".as_slice()) {
        let start = rest.iter().position(|b| !is_space(*b)).unwrap_or(rest.len());
        return LooseRef::Symref {
            referent: &rest[start..],
        };
    }
    let Some(id) = parse_oid_prefix(buf, hexsz) else {
        return LooseRef::Broken;
    };
    // `FETCH_HEAD` carries more data after the hash, so whitespace — or the end
    // of the buffer — is the only acceptable separator.
    let trailing = &buf[hexsz..];
    match trailing.first() {
        Some(b) if !is_space(*b) => LooseRef::Broken,
        _ => LooseRef::Oid { id, trailing },
    }
}

/// `refs.c::parse_worktree_ref()` reduced to what the symref check needs: the
/// bare refname, with a `worktrees/<id>/` or `main-worktree/` prefix removed.
fn strip_worktree_prefix(refname: &[u8]) -> &[u8] {
    if let Some(rest) = refname.strip_prefix(b"main-worktree/".as_slice()) {
        return rest;
    }
    let Some(rest) = refname.strip_prefix(b"worktrees/".as_slice()) else {
        return refname;
    };
    match rest.iter().position(|&b| b == b'/') {
        Some(slash) => &rest[slash + 1..],
        None => refname,
    }
}

/// What one `fsck_object()` call produced: the findings about the object
/// itself, plus the two `fsck_options` oidsets a tree contributes to.
#[derive(Default)]
pub struct Checked {
    /// Findings in git's reporting order; the caller decides which of them are
    /// severe enough to print.
    pub findings: Vec<Finding>,
    /// Plain `error:` lines the tree-entry decoder printed itself. They carry
    /// no msg-id, so no `fsck.<msg-id>` severity and no skip list applies —
    /// `init_tree_desc_gently()` and `update_tree_entry_gently()` call
    /// `error()` directly.
    pub raw: Vec<String>,
    /// Ids a tree entry named `.gitmodules` — `options->gitmodules_found`.
    /// Their contents are linted once the whole odb has been walked.
    pub gitmodules: Vec<ObjectId>,
    /// The same for `.gitattributes` — `options->gitattributes_found`.
    pub gitattributes: Vec<ObjectId>,
    /// Whether `fsck_object()` returned non-zero (see [`check_object_with`]).
    pub failed: bool,
}

/// `fsck.c::fsck_object` for the three types whose contents this port lints.
/// A blob is linted separately by [`check_blob`], because whether it is linted
/// at all depends on the trees walked before it.
///
/// `hexsz` is git's `the_hash_algo->hexsz` for the repository the object came
/// from — 40 in a sha1 repository, 64 in a sha256 one. Tree entries carry raw
/// ids of `hexsz / 2` bytes and a commit's `parent` lines carry `hexsz` hex
/// characters, so the checks below cannot be written against one width.
pub fn check_object(kind: Kind, data: &[u8], strict: bool, hexsz: usize) -> Checked {
    check_object_with(kind, data, strict, hexsz, &|_| true)
}

/// [`check_object`] with `report()`'s return value supplied by the caller.
///
/// `fsck_commit()` and `fsck_tag_standalone()` stop at a finding only when
/// `report()` returns non-zero (fsck.c:971-1009, :1037-1126), and `report()`
/// returns 0 for a message whose severity is `ignore` or whose object the skip
/// list names (fsck.c:241-242, :272-273) and for a warning, which
/// `fsck_objects_error_func()` prints and answers 0 for (builtin/fsck.c:93-98).
/// So `stops` answers whether `report()` of that message would return non-zero,
/// and a commit with an ignored `badDateOverflow` author goes on to have its
/// committer line checked. [`check_object`] stops at every finding.
pub fn check_object_with(
    kind: Kind,
    data: &[u8],
    strict: bool,
    hexsz: usize,
    stops: &dyn Fn(&'static Msg) -> bool,
) -> Checked {
    let mut out = Checked::default();
    match kind {
        Kind::Commit => {
            let mut rep = Reporter { out: &mut out.findings, stops, ret: false };
            check_commit(data, &mut rep, hexsz);
            out.failed = rep.ret;
        }
        Kind::Tree => {
            check_tree(data, &mut out, strict, hexsz);
            // `retval += report(...)` for every finding (fsck.c:639-809).
            out.failed = out.findings.iter().any(|finding| stops(finding.msg));
        }
        // `fsck_tag` walks its headers line by line and never measures an id, so
        // it needs no hash width.
        Kind::Tag => {
            let mut rep = Reporter { out: &mut out.findings, stops, ret: false };
            check_tag(data, &mut rep);
            out.failed = rep.ret;
        }
        Kind::Blob => {}
    }
    out
}

/// Push one finding.
fn report(out: &mut Vec<Finding>, msg: &'static Msg, text: impl Into<String>) {
    out.push(Finding { msg, text: text.into() });
}

/// `report()` for the commit and tag checks, which act on what it returns.
struct Reporter<'a> {
    out: &'a mut Vec<Finding>,
    stops: &'a dyn Fn(&'static Msg) -> bool,
    /// The `ret`/`err` the C function returns: `fsck_obj()` skips its `root` and
    /// `tagged` lines and sets `ERROR_OBJECT` when it is non-zero
    /// (builtin/fsck.c:422-424).
    ret: bool,
}

impl Reporter<'_> {
    /// Push the finding; `ret = report(...)`, so whether the caller stops.
    fn report(&mut self, msg: &'static Msg, text: impl Into<String>) -> bool {
        self.out.push(Finding { msg, text: text.into() });
        self.ret = (self.stops)(msg);
        self.ret
    }
}

/// `fsck.c::verify_headers`: the header block must be terminated, and must not
/// contain a NUL. Returns what `report()` returned, which stops the caller —
/// everything after this point indexes into the buffer.
fn verify_headers(data: &[u8], rep: &mut Reporter<'_>) -> bool {
    for (i, &b) in data.iter().enumerate() {
        match b {
            0 => return rep.report(&NUL_IN_HEADER, format!("unterminated header: NUL at offset {i}")),
            b'\n' if data.get(i + 1) == Some(&b'\n') => return false,
            _ => {}
        }
    }
    // No blank line: a body is optional, but the last header line still has to
    // end in a newline.
    if data.last() == Some(&b'\n') {
        return false;
    }
    rep.report(&UNTERMINATED_HEADER, "unterminated header")
}

/// `fsck.c::fsck_commit`.
///
/// Every walking caller parses the commit before fscking it, so from `git fsck`,
/// `git index-pack --strict` and `git unpack-objects --strict` the `tree` line is
/// known well formed by the time this runs. `index_mem()` (`object-file.c:1013`)
/// is the exception — `git hash-object -t commit` fscks a raw buffer — so the two
/// `tree` ids are reported here rather than skipped.
///
/// A malformed `parent` line *can* survive that parse, because
/// `parse_commit_buffer()` only enters its own parent loop while
/// `bufptr + hexsz + 7 < tail` — a `parent` line in the last `hexsz + 8` bytes
/// of the buffer is never looked at there and reaches `fsck_commit` intact. So
/// `badParentSha1` is reported here.
fn check_commit(data: &[u8], rep: &mut Reporter<'_>, hexsz: usize) {
    // `if (verify_headers(...)) return -1;` (fsck.c:966-967).
    if verify_headers(data, rep) {
        rep.ret = true;
        return;
    }
    // `if (buffer >= buffer_end || !skip_prefix(buffer, "tree ", &buffer))`
    // (fsck.c:969-970) returns whatever `report()` did.
    let Some(after_tree) = strip(data, b"tree ") else {
        rep.report(&MISSING_TREE, "invalid format - expected 'tree' line");
        return;
    };
    // `if (parse_oid_hex_algop(buffer, &tree_oid, &p, …) || *p != '\n')`
    // (fsck.c:971-976), then `buffer = p + 1`. A `report()` that answers 0
    // carries on from `p + 1`, which is only defined when the id itself parsed;
    // `parse_commit_buffer()` has already refused any other `tree` line, so
    // that case stops here.
    let parsed = after_tree.len() >= hexsz && after_tree[..hexsz].iter().all(u8::is_ascii_hexdigit);
    if !parsed || after_tree.get(hexsz) != Some(&b'\n') {
        if rep.report(&BAD_TREE_SHA1, "invalid 'tree' line format - bad sha1") || !parsed {
            return;
        }
    }
    let mut p = after_tree.get(hexsz + 1..).unwrap_or(&[]);
    // fsck.c:977-984, with the same reading of `p + 1`.
    while let Some(after) = strip(p, b"parent ") {
        let parsed = after.len() >= hexsz && after[..hexsz].iter().all(u8::is_ascii_hexdigit);
        if !parsed || after.get(hexsz) != Some(&b'\n') {
            if rep.report(&BAD_PARENT_SHA1, "invalid 'parent' line format - bad sha1") || !parsed {
                return;
            }
        }
        p = after.get(hexsz + 1..).unwrap_or(&[]);
    }

    // `err = fsck_ident(&buffer, …); if (err) return err;` (fsck.c:985-991):
    // `fsck_ident()` moves `buffer` past the line before it checks anything.
    let mut authors = 0;
    while let Some(after) = strip(p, b"author ") {
        authors += 1;
        let (rest, stop) = check_ident(after, rep);
        if stop {
            return;
        }
        p = rest;
    }
    // fsck.c:992-997.
    let stop = match authors {
        0 => rep.report(&MISSING_AUTHOR, "invalid format - expected 'author' line"),
        1 => false,
        _ => rep.report(&MULTIPLE_AUTHORS, "invalid format - multiple 'author' lines"),
    };
    if stop {
        return;
    }
    // fsck.c:998-999 returns whatever `report()` did.
    let Some(after) = strip(p, b"committer ") else {
        rep.report(&MISSING_COMMITTER, "invalid format - expected 'committer' line");
        return;
    };
    if check_ident(after, rep).1 {
        return;
    }
    if data.contains(&0) {
        rep.report(&NUL_IN_COMMIT, "NUL byte in the commit object body");
    }
}

/// `fsck.c::fsck_ident`, checked branch by branch in git's order. `ident`
/// starts just past `author `/`committer `/`tagger `. Returns the rest of the
/// buffer past the line — `*ident = nl + 1` happens before any check
/// (fsck.c:884-887) — and whether the `report()` it returned stops the caller;
/// a report that does not leaves the caller to carry on from that next line.
fn check_ident<'a>(ident: &'a [u8], rep: &mut Reporter<'_>) -> (&'a [u8], bool) {
    let rest = skip_line(ident).unwrap_or(&[]);
    let mut report = |msg: &'static Msg, text: &str| (rest, rep.report(msg, text));
    if ident.first() == Some(&b'<') {
        return report(&MISSING_NAME_BEFORE_EMAIL, "invalid author/committer line - missing space before email");
    }
    let mut i = span_to_email(ident, 0);
    match ident.get(i) {
        // git's name loop reports a `>` before any `<` as `badName`; only the
        // second loop, past the `<`, calls the same shape `badEmail`.
        Some(b'>') => return report(&BAD_NAME, "invalid author/committer line - bad name"),
        Some(b'<') => {}
        _ => return report(&MISSING_EMAIL, "invalid author/committer line - missing email"),
    }
    if i == 0 || ident[i - 1] != b' ' {
        return report(&MISSING_SPACE_BEFORE_EMAIL, "invalid author/committer line - missing space before email");
    }
    i = span_to_email(ident, i + 1);
    if ident.get(i) != Some(&b'>') {
        return report(&BAD_EMAIL, "invalid author/committer line - bad email");
    }
    i += 1;
    if ident.get(i) != Some(&b' ') {
        return report(&MISSING_SPACE_BEFORE_DATE, "invalid author/committer line - missing space before date");
    }
    i += 1;
    // Extra linear whitespace before the timestamp is allowed, a newline is not
    // (fsck.c:918-928).
    while matches!(ident.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    if ident.get(i) == Some(&b'0') && ident.get(i + 1) != Some(&b' ') {
        return report(&ZERO_PADDED_DATE, "invalid author/committer line - zero-padded date");
    }
    let digits = ident[i.min(ident.len())..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    // `parse_timestamp` is `strtoumax`, which saturates on overflow;
    // `date_overflows` then rejects anything past `TIME_MAX` (`i64::MAX` here).
    let value = std::str::from_utf8(&ident[i..i + digits])
        .ok()
        .and_then(|s| s.parse::<u64>().ok());
    if digits > 0 && value.is_none_or(|v| v > i64::MAX as u64) {
        return report(&BAD_DATE_OVERFLOW, "invalid author/committer line - date causes integer overflow");
    }
    if digits == 0 || ident.get(i + digits) != Some(&b' ') {
        return report(&BAD_DATE, "invalid author/committer line - bad date");
    }
    i += digits + 1;
    let tz = &ident[i.min(ident.len())..];
    let tz_ok = matches!(tz.first(), Some(b'+' | b'-'))
        && tz.len() > 5
        && tz[1..5].iter().all(u8::is_ascii_digit)
        && tz[5] == b'\n';
    if !tz_ok {
        return report(&BAD_TIMEZONE, "invalid author/committer line - bad time zone");
    }
    (rest, false)
}

/// `strcspn(p, "<>\n")` from `from`: the index of the first `<`, `>` or newline,
/// or the buffer length.
fn span_to_email(p: &[u8], from: usize) -> usize {
    p.iter()
        .enumerate()
        .skip(from)
        .find(|(_, b)| matches!(b, b'<' | b'>' | b'\n'))
        .map_or(p.len(), |(i, _)| i)
}

/// `skip_prefix`: the remainder after `prefix`, or `None` when it is absent.
fn strip<'a>(data: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    data.strip_prefix(prefix)
}

/// The remainder after the next newline, or `None` when there is none.
fn skip_line(data: &[u8]) -> Option<&[u8]> {
    data.iter().position(|&b| b == b'\n').map(|i| &data[i + 1..])
}

/// The `switch (mode)` in `fsck_tree`'s loop. `S_IFREG | 0664` is a seventh
/// mode git also accepts, but only when `--strict` is off.
const GOOD_MODES: [u32; 5] = [0o100644, 0o100755, 0o120000, 0o040000, 0o160000];

/// `the_hash_algo->rawsz` for a repository whose hex digest is `hexsz`
/// characters wide: 20 for sha1, 32 for sha256. git derives one from the other
/// the same way (`hash.h`: `hexsz == 2 * rawsz`).
fn rawsz(hexsz: usize) -> usize {
    hexsz / 2
}

/// One decoded tree entry — `struct name_entry` plus the raw mode field, which
/// `zeroPaddedFilemode` needs.
pub(crate) struct TreeEntry<'a> {
    /// The mode as `parse_mode()` returns it, truncated to git's `uint16_t`.
    pub(crate) mode: u32,
    /// The mode exactly as it was spelled in the buffer.
    pub(crate) raw_mode: &'a [u8],
    /// The entry name, up to but not including its NUL.
    pub(crate) name: &'a [u8],
    /// The entry's raw object id.
    pub(crate) oid: &'a [u8],
}

/// `tree-walk.c::decode_tree_entry`, returning the message
/// `init_tree_desc_gently()`/`update_tree_entry_gently()` would print on
/// failure. The two `strlen`-based reads git makes past `size` are bounded here
/// instead, and report `too-short tree object`.
fn decode_tree_entry(buf: &[u8], hexsz: usize) -> Result<TreeEntry<'_>, &'static str> {
    let raw = rawsz(hexsz);
    if buf.len() < raw + 3 || buf[buf.len() - (raw + 1)] != 0 {
        return Err("too-short tree object");
    }
    // `parse_mode()`: octal digits up to the separating space.
    if buf[0] == b' ' {
        return Err("malformed mode in tree entry");
    }
    let mut mode: u32 = 0;
    let mut at = 0usize;
    loop {
        let Some(&c) = buf.get(at) else { return Err("malformed mode in tree entry") };
        at += 1;
        if c == b' ' {
            break;
        }
        if !(b'0'..=b'7').contains(&c) {
            return Err("malformed mode in tree entry");
        }
        // git accumulates into an `unsigned int` and stores a `uint16_t`.
        mode = ((mode << 3) + (c - b'0') as u32) & 0xffff;
    }
    let raw_mode = &buf[..at - 1];
    let path = &buf[at..];
    if path.first() == Some(&0) {
        return Err("empty filename in tree entry");
    }
    let Some(nul) = path.iter().position(|&b| b == 0) else {
        return Err("too-short tree object");
    };
    if path.len() < nul + 1 + raw {
        return Err("too-short tree object");
    }
    Ok(TreeEntry {
        mode,
        raw_mode,
        name: &path[..nul],
        oid: &path[nul + 1..nul + 1 + raw],
    })
}

/// How far past an entry the next one starts — `update_tree_entry_internal`'s
/// `end - buf`.
fn tree_entry_span(entry: &TreeEntry<'_>, hexsz: usize) -> usize {
    entry.raw_mode.len() + 1 + entry.name.len() + 1 + rawsz(hexsz)
}

/// Where a tree walk stopped.
pub(crate) enum TreeStop {
    /// The whole buffer decoded.
    End,
    /// `init_tree_desc_gently()` rejected the very first entry, which is what
    /// makes `fsck_walk_tree()` return `-1` and the caller print `broken links`.
    AtInit(&'static str),
    /// `update_tree_entry_gently()` rejected a later entry. The walk stops
    /// quietly — `tree_entry_gently()` just reports end-of-tree.
    AtUpdate(&'static str),
}

/// `init_tree_desc_gently()` followed by `update_tree_entry_gently()` until the
/// buffer runs out or an entry fails to decode.
pub(crate) fn tree_entries(data: &[u8], hexsz: usize) -> (Vec<TreeEntry<'_>>, TreeStop) {
    let mut out = Vec::new();
    if data.is_empty() {
        return (out, TreeStop::End);
    }
    let mut buf = data;
    let entry = match decode_tree_entry(buf, hexsz) {
        Ok(entry) => entry,
        Err(msg) => return (out, TreeStop::AtInit(msg)),
    };
    let mut span = tree_entry_span(&entry, hexsz);
    out.push(entry);
    loop {
        if buf.len() < span {
            // `update_tree_entry_internal()`'s `die("too-short tree file")`,
            // which `decode_tree_entry`'s own guard makes unreachable here.
            return (out, TreeStop::AtUpdate("too-short tree file"));
        }
        buf = &buf[span..];
        if buf.is_empty() {
            return (out, TreeStop::End);
        }
        let entry = match decode_tree_entry(buf, hexsz) {
            Ok(entry) => entry,
            Err(msg) => return (out, TreeStop::AtUpdate(msg)),
        };
        span = tree_entry_span(&entry, hexsz);
        out.push(entry);
    }
}

/// `fsck.c::fsck_tree`. Every defect is accumulated over the whole tree and
/// reported once, in git's fixed order.
fn check_tree(data: &[u8], checked: &mut Checked, strict: bool, hexsz: usize) {
    let mut has_null_oid = false;
    let mut has_full_path = false;
    let mut has_dot = false;
    let mut has_dotdot = false;
    let mut has_dotgit = false;
    let mut has_zero_pad = false;
    let mut has_bad_modes = false;
    let mut has_dup_entries = false;
    let mut not_properly_sorted = false;
    let mut has_large_name = false;

    let (entries, stop) = tree_entries(data, hexsz);
    if let TreeStop::AtInit(msg) = stop {
        // `init_tree_desc_gently()` printed its own diagnostic and `fsck_tree`
        // gave up before accumulating anything.
        checked.raw.push(format!("error: {msg}"));
        report(&mut checked.findings, &BAD_TREE, "cannot be parsed as a tree");
        return;
    }
    let out = &mut checked.findings;
    // `update_tree_entry_gently()` prints, `fsck_tree` reports `badTree` and
    // breaks — before the accumulated findings below, and after skipping the
    // last entry's mode and ordering checks.
    let checked_entries = match stop {
        TreeStop::AtUpdate(msg) => {
            checked.raw.push(format!("error: {msg}"));
            report(out, &BAD_TREE, "cannot be parsed as a tree");
            entries.len() - 1
        }
        _ => entries.len(),
    };

    // `fsck_tree()`'s `o_mode`/`o_name` pair and its `df_dup_candidates` stack
    // (fsck.c:632-635), which [`verify_ordered`] carries across entries.
    let mut previous: Option<(u32, Vec<u8>)> = None;
    let mut df_dup_candidates: Vec<Vec<u8>> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let TreeEntry { mode, raw_mode, name, oid } = *entry;
        has_zero_pad |= raw_mode.first() == Some(&b'0');
        has_null_oid |= oid.iter().all(|&b| b == 0);
        has_full_path |= name.contains(&b'/');
        has_dot |= name == b".";
        has_dotdot |= name == b"..";
        has_dotgit |= is_dotgit(name);
        has_large_name |= name.len() > 4096;

        // The four special paths. Unlike everything above these are reported
        // per entry, in entry order and ahead of the accumulated findings —
        // `fsck_tree()` calls `report()` inside the loop for them.
        let entry_id = ObjectId::from_bytes_or_panic(oid);
        let is_link = mode & 0o170000 == 0o120000;
        if is_special(name, Special::Gitmodules) {
            if is_link {
                report(out, &GITMODULES_SYMLINK, ".gitmodules is a symbolic link");
            } else {
                checked.gitmodules.push(entry_id);
            }
        }
        if is_special(name, Special::Gitattributes) {
            if is_link {
                report(out, &GITATTRIBUTES_SYMLINK, ".gitattributes is a symlink");
            } else {
                checked.gitattributes.push(entry_id);
            }
        }
        if is_link {
            if is_special(name, Special::Gitignore) {
                report(out, &GITIGNORE_SYMLINK, ".gitignore is a symlink");
            }
            if is_special(name, Special::Mailmap) {
                report(out, &MAILMAP_SYMLINK, ".mailmap is a symlink");
            }
        }
        // `fsck_tree()` re-tests every `\`-separated tail as an NTFS short
        // name, so `x\.gitmodules` counts as `.gitmodules` too.
        for (i, _) in name.iter().enumerate().filter(|(_, &b)| b == b'\\') {
            let tail = &name[i + 1..];
            has_dotgit |= is_dotgit(tail);
            if is_ntfs_dot(tail, b"gitmodules", b"gi7eba") {
                if is_link {
                    report(out, &GITMODULES_SYMLINK, ".gitmodules is a symbolic link");
                } else {
                    checked.gitmodules.push(entry_id);
                }
            }
        }

        // The mode and ordering checks sit *after* `update_tree_entry_gently()`
        // in git's loop, so the entry the advance failed on skips both.
        if index >= checked_entries {
            continue;
        }
        // `S_IFREG | 0664` falls through to `has_bad_modes` only under `--strict`.
        has_bad_modes |= !GOOD_MODES.contains(&mode) && (strict || mode != 0o100664);

        if let Some((prev_mode, prev_name)) = &previous {
            match verify_ordered(*prev_mode, prev_name, mode, name, &mut df_dup_candidates) {
                TreeOrder::Unordered => not_properly_sorted = true,
                TreeOrder::HasDups => has_dup_entries = true,
                TreeOrder::Ok => {}
            }
        }
        previous = Some((mode, name.to_vec()));
    }

    if has_null_oid {
        report(out, &NULL_SHA1, "contains entries pointing to null sha1");
    }
    if has_full_path {
        report(out, &FULL_PATHNAME, "contains full pathnames");
    }
    if has_dot {
        report(out, &HAS_DOT, "contains '.'");
    }
    if has_dotdot {
        report(out, &HAS_DOTDOT, "contains '..'");
    }
    if has_dotgit {
        report(out, &HAS_DOTGIT, "contains '.git'");
    }
    if has_zero_pad {
        report(out, &ZERO_PADDED_FILEMODE, "contains zero-padded file modes");
    }
    if has_bad_modes {
        report(out, &BAD_FILEMODE, "contains bad file modes");
    }
    if has_dup_entries {
        report(out, &DUPLICATE_ENTRIES, "contains duplicate file entries");
    }
    if not_properly_sorted {
        report(out, &TREE_NOT_SORTED, "not properly sorted");
    }
    if has_large_name {
        report(out, &LARGE_PATHNAME, "contains excessively large pathname");
    }
}

/// `--name-objects`' map from object id to the path it was first reached by.
///
/// ```c
/// pos = kh_put_oid_map(options->object_names, *oid, &hashret);
/// if (!hashret)
///         return;
/// ```
///
/// (`fsck_put_object_name`, fsck.c:325-327.) `hashret` is zero when the key was
/// already present, so the *first* name an object is given is the one it keeps —
/// which is why the order the head sites run in, and the order
/// `traverse_reachable()` pops `pending` in, decide what a `missing` line says.
/// The map is only created under `--name-objects` (`fsck_enable_object_names`,
/// :295-299), so `put_object_name` is a no-op without the flag and
/// [`describe_object`] then renders a bare id.
#[derive(Default)]
struct ObjectNames {
    on: bool,
    names: HashMap<ObjectId, String>,
}

impl ObjectNames {
    fn put(&mut self, id: ObjectId, name: impl FnOnce() -> String) {
        if self.on {
            self.names.entry(id).or_insert_with(name);
        }
    }

    fn get(&self, id: &ObjectId) -> Option<&str> {
        self.names.get(id).map(String::as_str)
    }

    /// `fsck.c::fsck_describe_object` (:334-352).
    fn describe(&self, id: &ObjectId) -> String {
        match self.get(id) {
            Some(name) => format!("{id} ({name})"),
            None => id.to_string(),
        }
    }
}

/// `fsck_walk_commit()`'s parent naming (fsck.c:424-459), which reads a
/// `^`/`~<n>` suffix off the commit's own name so that a chain of first parents
/// renders as `<name>~2`, `<name>~3`, … rather than `<name>^^^`.
///
/// Returns `(generation, name_prefix_len)` exactly as the C leaves them, `len`
/// included: the digit loop decrements `len` in place, and the `else` branch
/// then takes that decremented value.
fn parent_name_suffix(name: &str) -> (u32, usize) {
    let b = name.as_bytes();
    let mut len = b.len();
    if len > 0 && b[len - 1] == b'^' {
        return (1, len - 1);
    }
    let mut generation: u32 = 0;
    let mut power: u32 = 1;
    while len > 0 && b[len - 1].is_ascii_digit() {
        len -= 1;
        generation += power * u32::from(b[len] - b'0');
        power *= 10;
    }
    if power > 1 && len > 0 && b[len - 1] == b'~' {
        (generation, len - 1)
    } else {
        (0, len)
    }
}

/// `fsck.c`'s three `verify_ordered()` outcomes: `0`, `TREE_UNORDERED` (-1) and
/// `TREE_HAS_DUPS` (-2) (fsck.c:536-537).
#[derive(PartialEq, Eq, Debug)]
enum TreeOrder {
    Ok,
    Unordered,
    HasDups,
}

/// `fsck.c:539-541`.
fn is_less_than_slash(c: u8) -> bool {
    c > 0 && c < b'/'
}

/// A faithful port of `fsck.c::verify_ordered` (fsck.c:544-614).
///
/// Tree entries are ordered in *path* order, so a directory sorts as though its
/// name carried a trailing `/`. Appending that slash and comparing the two keys
/// gets the ordering right but misses one class of duplicate: the D/F conflict
/// that is not between *adjacent* entries. For
///
/// ```text
/// x
/// x.1
/// x/
/// ```
///
/// each adjacent pair is correctly ordered, yet `x` and `x/` name the same path.
/// git records every non-directory whose name is a prefix of the next entry's up
/// to a byte below `/` on `candidates`, and when it later meets a directory
/// whose name is one of those prefixes exactly, reports `TREE_HAS_DUPS`.
fn verify_ordered(
    mode1: u32,
    name1: &[u8],
    mode2: u32,
    name2: &[u8],
    candidates: &mut Vec<Vec<u8>>,
) -> TreeOrder {
    let len = name1.len().min(name2.len());
    match name1[..len].cmp(&name2[..len]) {
        std::cmp::Ordering::Less => return TreeOrder::Ok,
        std::cmp::Ordering::Greater => return TreeOrder::Unordered,
        std::cmp::Ordering::Equal => {}
    }

    // The first `len` bytes agree; order the next one, reading a name's
    // terminating NUL as `/` when it is a directory.
    let mut c1 = name1.get(len).copied().unwrap_or(0);
    let mut c2 = name2.get(len).copied().unwrap_or(0);
    if c1 == 0 && c2 == 0 {
        // `git write-tree` used to emit a tree with one blob and one tree under
        // the same name.
        return TreeOrder::HasDups;
    }
    if c1 == 0 && mode1 & 0o170000 == 0o040000 {
        c1 = b'/';
    }
    if c2 == 0 && mode2 & 0o170000 == 0o040000 {
        c2 = b'/';
    }

    if c1 == 0 && is_less_than_slash(c2) {
        candidates.push(name1.to_vec());
    } else if c2 == b'/' && is_less_than_slash(c1) {
        loop {
            let Some(f_name) = candidates.pop() else { break };
            let Some(rest) = name2.strip_prefix(f_name.as_slice()) else {
                continue;
            };
            if rest.is_empty() {
                return TreeOrder::HasDups;
            }
            if is_less_than_slash(rest[0]) {
                candidates.push(f_name);
                break;
            }
        }
    }

    if c1 < c2 {
        TreeOrder::Ok
    } else {
        TreeOrder::Unordered
    }
}

/// The spellings of `.git` git's `is_hfs_dotgit`/`is_ntfs_dotgit` reject that
/// are expressible in ASCII: any case of `.git`, and the NTFS forms `.git`
/// with trailing dots or spaces plus the `git~1` short name. The Unicode
/// confusables `is_hfs_dotgit` also folds away (zero-width joiners, the
/// Hebrew/Arabic direction marks) are not covered.
fn is_dotgit(name: &[u8]) -> bool {
    let trimmed: &[u8] = {
        let mut end = name.len();
        while end > 0 && (name[end - 1] == b'.' || name[end - 1] == b' ') {
            end -= 1;
        }
        &name[..end]
    };
    trimmed.eq_ignore_ascii_case(b".git") || trimmed.eq_ignore_ascii_case(b"git~1")
}

/// The four paths whose contents `fsck_tree()` singles out, each with the
/// needle `is_hfs_dot_generic()` takes and the 6-character NTFS short-name
/// prefix `is_ntfs_dot_generic()` takes (`path.c`).
#[derive(Clone, Copy)]
enum Special {
    /// `.gitmodules`
    Gitmodules,
    /// `.gitattributes`
    Gitattributes,
    /// `.gitignore`
    Gitignore,
    /// `.mailmap`
    Mailmap,
}

/// `is_hfs_dot<x>(name) || is_ntfs_dot<x>(name)`, the pair `fsck_tree()` tests
/// each entry name against.
fn is_special(name: &[u8], which: Special) -> bool {
    let (needle, short): (&[u8], &[u8]) = match which {
        Special::Gitmodules => (b"gitmodules", b"gi7eba"),
        Special::Gitattributes => (b"gitattributes", b"gi7d29"),
        Special::Gitignore => (b"gitignore", b"gi250a"),
        Special::Mailmap => (b"mailmap", b"maba30"),
    };
    is_hfs_dot(name, needle) || is_ntfs_dot(name, needle, short)
}

/// `utf8.c::is_hfs_dot_generic` over ASCII: a leading `.`, then the needle
/// compared case-insensitively, then end-of-name or a directory separator.
/// git additionally folds away the Unicode codepoints `next_hfs_char()` ignores
/// (zero-width joiners, the direction marks); those spellings are not covered,
/// exactly as for [`is_dotgit`].
fn is_hfs_dot(name: &[u8], needle: &[u8]) -> bool {
    let Some(rest) = name.strip_prefix(b".") else { return false };
    if rest.len() < needle.len() || !rest[..needle.len()].eq_ignore_ascii_case(needle) {
        return false;
    }
    // `is_dir_sep()`, which off Windows is `/` alone.
    matches!(rest.get(needle.len()), None | Some(b'/'))
}

/// `path.c::is_ntfs_dot_generic`, ported whole — it is pure ASCII. Three
/// spellings match: `.<needle>`, the regular short name `<needle[..6]>~1`
/// through `~4`, and the 8.3 fall-back short name built from
/// `<shortname_prefix>`. Each may be followed by any run of spaces and periods,
/// and ends at NUL or `:`.
fn is_ntfs_dot(name: &[u8], needle: &[u8], shortname_prefix: &[u8]) -> bool {
    /// The `only_spaces_and_periods:` label: everything left must be `' '` or
    /// `'.'` until the name ends or a `:` appears.
    fn only_spaces_and_periods(name: &[u8], mut i: usize) -> bool {
        loop {
            match name.get(i) {
                None | Some(b':') => return true,
                Some(b' ') | Some(b'.') => i += 1,
                Some(_) => return false,
            }
        }
    }

    if let Some(rest) = name.strip_prefix(b".") {
        if rest.len() >= needle.len() && rest[..needle.len()].eq_ignore_ascii_case(needle) {
            return only_spaces_and_periods(name, needle.len() + 1);
        }
    }
    if name.len() >= 8
        && name[..6].eq_ignore_ascii_case(&needle[..6])
        && name[6] == b'~'
        && (b'1'..=b'4').contains(&name[7])
    {
        return only_spaces_and_periods(name, 8);
    }

    let mut saw_tilde = false;
    let mut i = 0usize;
    while i < 8 {
        let Some(&c) = name.get(i) else { return false };
        if saw_tilde {
            if !c.is_ascii_digit() {
                return false;
            }
        } else if c == b'~' {
            i += 1;
            match name.get(i) {
                Some(&d) if (b'1'..=b'9').contains(&d) => {}
                _ => return false,
            }
            saw_tilde = true;
        } else if i >= 6 || c & 0x80 != 0 {
            return false;
        } else if c.to_ascii_lowercase() != shortname_prefix[i] {
            return false;
        }
        i += 1;
    }
    only_spaces_and_periods(name, i)
}

/// `attr.h::ATTR_MAX_LINE_LENGTH`.
const ATTR_MAX_LINE_LENGTH: usize = 2048;
/// `attr.h::ATTR_MAX_FILE_SIZE`.
const ATTR_MAX_FILE_SIZE: usize = 100 * 1024 * 1024;

/// `fsck.c::fsck_blob`: lint a blob some tree named `.gitmodules` and/or
/// `.gitattributes`. `as_modules`/`as_attrs` are the two `oidset_contains()`
/// tests; a blob no tree singled out has nothing checked at all.
///
/// `data` is `None` for git's `!buf` case — the caller found the blob too big to
/// hold in memory and streamed it instead, which is [`streamed_blob`]'s decision.
/// git's comment at `fsck.c:1199` ("Let's just consider that an error") is the
/// whole rationale: with no buffer there is nothing to parse, so the blob is
/// reported rather than skipped. Note the `return` at `fsck.c:1204`: a blob named
/// as *both* `.gitmodules` and `.gitattributes` reports only `gitmodulesLarge`,
/// because the `.gitmodules` half leaves the function before the
/// `.gitattributes` half runs.
pub fn check_blob(data: Option<&[u8]>, as_modules: bool, as_attrs: bool) -> Vec<Finding> {
    let mut out = Vec::new();
    if as_modules {
        let Some(data) = data else {
            report(&mut out, &GITMODULES_LARGE, ".gitmodules too large to parse");
            return out;
        };
        check_gitmodules_blob(data, &mut out);
    }
    if as_attrs {
        // `!buf || size > ATTR_MAX_FILE_SIZE` — the streamed blob and the merely
        // huge one report the same id.
        let Some(data) = data else {
            report(&mut out, &GITATTRIBUTES_LARGE, ".gitattributes too large to parse");
            return out;
        };
        if data.len() > ATTR_MAX_FILE_SIZE {
            report(&mut out, &GITATTRIBUTES_LARGE, ".gitattributes too large to parse");
            return out;
        }
        // `strchrnul()` over a NUL-terminated buffer: git stops at the first
        // NUL, so a line's length is measured within that prefix.
        let text = match data.iter().position(|&b| b == 0) {
            Some(nul) => &data[..nul],
            None => data,
        };
        for line in text.split(|&b| b == b'\n') {
            if line.len() >= ATTR_MAX_LINE_LENGTH {
                report(
                    &mut out,
                    &GITATTRIBUTES_LINE_LENGTH,
                    ".gitattributes has too long lines to parse",
                );
                break;
            }
        }
    }
    out
}

/// `core.bigFileThreshold` — git's `repo_settings_get_big_file_threshold()`
/// (`repo-settings.c:167`), whose default is `512 * 1024 * 1024`.
///
/// It is the only reason `fsck_blob()` ever sees a null buffer, and hence the
/// only way `gitmodulesLarge` can fire. A configured `0` makes every non-empty
/// blob "big": `repo_cfg_ulong()` stores the parsed value verbatim and the test
/// is a plain `size > threshold`.
///
/// One divergence: git's `git_config_ulong()` dies `bad numeric config value` on
/// a value it cannot parse, while a value this port cannot parse falls back to
/// the default. That belongs to `core.bigFileThreshold`'s own port, not to fsck.
pub fn big_file_threshold(repo: &gix::Repository) -> u64 {
    repo.config_snapshot()
        .string("core.bigFileThreshold")
        .and_then(|v| crate::config::parse_config_ulong(&v.to_string()).ok())
        .unwrap_or(512 * 1024 * 1024)
}

/// The buffer `fsck_blob()` is handed for a blob whose contents are `data`:
/// `None` once it is over `threshold`, which is what git passes after
/// `read_loose_object()` (`object-file.c:1645`) or `index-pack`'s `unpack_entry`
/// (`builtin/index-pack.c:488`) streamed it into a fixed-size scratch buffer
/// instead of allocating for it.
///
/// Both tests are `type == OBJ_BLOB && size > threshold`, strictly greater.
/// Confirmed against git 2.55.0 on a 501-byte `.gitmodules`:
/// `core.bigFileThreshold=501` reports nothing, `=500` reports
/// `gitmodulesLarge`.
pub fn blob_buffer(data: &[u8], threshold: u64) -> Option<&[u8]> {
    (data.len() as u64 <= threshold).then_some(data)
}

/// `fsck.c::fsck_gitmodules_fn` run over every `submodule.<name>.<key>` the
/// blob sets, in file order. The submodule *name* is re-checked for every key
/// in its section, which is why a two-key section reports `gitmodulesName`
/// twice.
fn check_gitmodules_blob(data: &[u8], out: &mut Vec<Finding>) {
    let file = match gix::config::File::from_bytes_no_includes(
        data,
        gix::config::file::Metadata::api(),
        gix::config::file::init::Options::default(),
    ) {
        Ok(file) => file,
        // `git_config_from_mem()` failed; `CONFIG_ERROR_SILENT` swallows the
        // parser's own diagnostic and fsck reports the id instead.
        Err(_) => {
            report(out, &GITMODULES_PARSE, "could not parse gitmodules blob");
            return;
        }
    };
    for section in file.sections() {
        if !section.header().name().eq_ignore_ascii_case(b"submodule") {
            continue;
        }
        // `parse_config_key()` requires a subsection; `[submodule]` with no
        // name is not a submodule entry.
        let Some(name) = section.header().subsection_name() else { continue };
        let name = name.to_string();
        // `value_names()` yields one entry per *occurrence*, and so does git's
        // callback, so a repeated key is counted off against `values()`.
        let mut seen: HashMap<String, usize> = HashMap::new();
        for key in section.body().value_names() {
            if !submodule_name_ok(name.as_bytes()) {
                report(out, &GITMODULES_NAME, format!("disallowed submodule name: {name}"));
            }
            let nth = seen.entry(key.to_lowercase()).or_insert(0);
            let value = section.body().values(&key).get(*nth).cloned();
            *nth += 1;
            // A valueless key reaches git's callback with `value == NULL`,
            // which every check below tests for.
            let Some(value) = value else { continue };
            let value = value.to_string();
            if key.eq_ignore_ascii_case("url") && !submodule_url_ok(&value) {
                report(out, &GITMODULES_URL, format!("disallowed submodule url: {value}"));
            }
            if key.eq_ignore_ascii_case("path") && value.starts_with('-') {
                report(out, &GITMODULES_PATH, format!("disallowed submodule path: {value}"));
            }
            // `parse_submodule_update_type()` returns `SM_UPDATE_COMMAND` for
            // anything starting with `!` that is not one of the four names.
            let is_command = !matches!(value.as_str(), "none" | "checkout" | "rebase" | "merge")
                && value.starts_with('!');
            if key.eq_ignore_ascii_case("update") && is_command {
                report(
                    out,
                    &GITMODULES_UPDATE,
                    format!("disallowed submodule update setting: {value}"),
                );
            }
        }
    }
}

/// `submodule-config.c::check_submodule_name`: no empty name, and no `..` as a
/// whole path component under either separator.
fn submodule_name_ok(name: &[u8]) -> bool {
    if name.is_empty() {
        return false;
    }
    let is_sep = |b: u8| b == b'/' || b == b'\\';
    // git enters the check "inside a component" and re-enters it after every
    // separator, so both the first component and every later one are tested.
    let mut starts = vec![0usize];
    starts.extend(name.iter().enumerate().filter(|(_, &b)| is_sep(b)).map(|(i, _)| i + 1));
    for start in starts {
        let rest = &name[start.min(name.len())..];
        if rest.starts_with(b"..") && matches!(rest.get(2), None | Some(&b'/') | Some(&b'\\')) {
            return false;
        }
    }
    true
}

/// `submodule-config.c::check_submodule_url`.
fn submodule_url_ok(url: &str) -> bool {
    // `looks_like_command_line_option()`
    if url.starts_with('-') {
        return false;
    }
    let relative = url.starts_with("./") || url.starts_with("../");
    if relative || url.starts_with("git://") {
        // Appending this to an http URL and url-decoding it must not smuggle a
        // newline in.
        if url_decode(url.as_bytes()).contains(&b'\n') {
            return false;
        }
        // CVE-2020-11008: a URL that escapes its own root with `../` can
        // overwrite the host field.
        let (dotdots, next) = count_leading_dotdots(url);
        if dotdots > 0 && (next.starts_with(':') || next.starts_with('/')) {
            return false;
        }
        return true;
    }
    match url_to_curl_url(url) {
        Some(curl_url) => match url_normalize(curl_url) {
            Some(normalized) => !url_decode(normalized.as_bytes()).contains(&b'\n'),
            None => false,
        },
        None => true,
    }
}

/// `submodule-config.c::count_leading_dotdots`: how many `../` components the
/// URL opens with, plus what follows all the leading `./` and `../`.
fn count_leading_dotdots(url: &str) -> (usize, &str) {
    let mut count = 0usize;
    let mut rest = url;
    loop {
        if let Some(tail) = rest.strip_prefix("../") {
            count += 1;
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("./") {
            rest = tail;
        } else {
            return (count, rest);
        }
    }
}

/// `submodule-config.c::url_to_curl_url`: the URL git-remote-curl would be
/// handed, when this is a transport it implements.
fn url_to_curl_url(url: &str) -> Option<&str> {
    for prefix in ["http::", "https::", "ftp::", "ftps::"] {
        if let Some(rest) = url.strip_prefix(prefix) {
            return Some(rest);
        }
    }
    for prefix in ["http://", "https://", "ftp://", "ftps://"] {
        if url.starts_with(prefix) {
            return Some(url);
        }
    }
    None
}

/// `url.c::url_decode`, which is `url_decode_mem(url, strlen(url))`: everything
/// up to the first `:` is the scheme and is copied verbatim, the rest is
/// percent-decoded. A `%` that is not followed by two hex digits, or that spells
/// `%00`, is left as a literal `%` — `url_decode_internal()` only substitutes
/// when `hex2chr()` returns a value greater than zero.
fn url_decode(url: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(url.len());
    let mut i = match url.iter().position(|&b| b == b':') {
        Some(colon) if colon > 0 => {
            out.extend_from_slice(&url[..colon]);
            colon
        }
        _ => 0,
    };
    while i < url.len() {
        let c = url[i];
        if c == 0 {
            break;
        }
        if c == b'%' && url.len() - i >= 3 {
            if let Some(val) = hex2chr(&url[i + 1..i + 3]).filter(|&v| v > 0) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// `hex-ll.c::hex2chr`: two hex digits as a byte, or `None` when either is not
/// a hex digit.
fn hex2chr(pair: &[u8]) -> Option<u8> {
    let hi = (pair[0] as char).to_digit(16)?;
    let lo = (pair[1] as char).to_digit(16)?;
    Some((hi * 16 + lo) as u8)
}

const URL_ALPHADIGIT: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// `urlmatch.c`'s `URL_SCHEME_CHARS`.
const URL_SCHEME_EXTRA: &[u8] = b"+.-";
/// `urlmatch.c`'s `URL_HOST_CHARS` extras — `[:]` is there for IPv6 literals.
const URL_HOST_EXTRA: &[u8] = b".-_[:]";
/// `urlmatch.c`'s `URL_UNSAFE_CHARS`; the `0x00-0x1F`/`0x7F-0xFF` half is a
/// range test rather than a set.
const URL_UNSAFE_CHARS: &[u8] = b" <>\"%{}|\\^`";
/// `urlmatch.c`'s `URL_RESERVED` — `URL_GEN_RESERVED URL_SUB_RESERVED`.
const URL_RESERVED: &[u8] = b":/?#[]@!$&'()*+,;=";

/// `strspn`: how many leading bytes of `s` are in `set`.
fn strspn(s: &[u8], set: &[u8]) -> usize {
    s.iter().take_while(|b| set.contains(b)).count()
}

/// `strcspn`: how many leading bytes of `s` are *not* in `set`.
fn strcspn(s: &[u8], set: &[u8]) -> usize {
    s.iter().take_while(|b| !set.contains(b)).count()
}

/// `urlmatch.c::append_normalized_escapes` with `esc_extra` empty and `esc_ok`
/// always `URL_RESERVED`, which is how `url_normalize_1()` calls it. Returns
/// `false` for a `%` not followed by two hex digits.
fn append_normalized_escapes(buf: &mut Vec<u8>, from: &[u8]) -> bool {
    let mut i = 0usize;
    while i < from.len() {
        let mut ch = from[i];
        i += 1;
        let mut was_esc = false;
        if ch == b'%' {
            if from.len() - i < 2 {
                return false;
            }
            let Some(val) = hex2chr(&from[i..i + 2]) else { return false };
            ch = val;
            i += 2;
            was_esc = true;
        }
        if ch <= 0x1F
            || ch >= 0x7F
            || URL_UNSAFE_CHARS.contains(&ch)
            || (was_esc && URL_RESERVED.contains(&ch))
        {
            buf.extend_from_slice(format!("%{ch:02X}").as_bytes());
        } else {
            buf.push(ch);
        }
    }
    true
}

/// `urlmatch.c::url_normalize` (that is, `url_normalize_1` with `allow_globs`
/// off). Returns the normalized URL, or `None` for a URL it rejects — which is
/// all `check_submodule_url()` needs, since it only asks whether the result is
/// `NULL` and whether decoding it yields a newline.
fn url_normalize(url: &str) -> Option<String> {
    let url = url.as_bytes();
    let mut url_len = url.len();
    let mut norm: Vec<u8> = Vec::with_capacity(url_len);

    // Scheme plus the `://` suffix, lowercased; no %-escapes allowed, and the
    // first character must be alphabetic.
    let spanned = strspn(url, &[URL_ALPHADIGIT, URL_SCHEME_EXTRA].concat());
    if spanned == 0
        || !url[0].is_ascii_alphabetic()
        || spanned + 3 > url_len
        || url[spanned] != b':'
        || url[spanned + 1] != b'/'
        || url[spanned + 2] != b'/'
    {
        return None;
    }
    let mut pos = 0usize;
    url_len -= spanned + 3;
    for _ in 0..spanned + 3 {
        norm.push(url[pos].to_ascii_lowercase());
        pos += 1;
    }

    // Any `user:password@`, with its %-escapes normalized.
    let slash = pos + strcspn(&url[pos..], b"/?#");
    let at = url[pos..].iter().position(|&b| b == b'@').map(|i| pos + i);
    if let Some(at) = at.filter(|&a| a < slash) {
        if at > pos && !append_normalized_escapes(&mut norm, &url[pos..at]) {
            return None;
        }
        norm.push(b'@');
        url_len -= (at + 1) - pos;
        pos = at + 1;
    }

    // The host, excluding any port; no %-escapes allowed. Only a `file:` URL
    // may leave it out.
    let mut has_host = false;
    if url_len == 0 || matches!(url.get(pos), Some(b':' | b'/' | b'?' | b'#')) {
        if !norm.starts_with(b"file:") {
            return None;
        }
    } else {
        has_host = true;
    }
    let mut colon = slash - 1;
    while colon > pos && url[colon] != b':' && url[colon] != b']' {
        colon -= 1;
    }
    if url[colon] != b':' {
        colon = slash;
    } else if !has_host && colon < slash && colon + 1 != slash {
        // `file:` URLs may not have a port number.
        return None;
    }
    if strspn(&url[pos..], &[URL_ALPHADIGIT, URL_HOST_EXTRA].concat()) < colon - pos {
        return None;
    }
    while pos < colon {
        norm.push(url[pos].to_ascii_lowercase());
        pos += 1;
    }

    // The port, with leading zeros dropped and the scheme's default removed.
    if colon < slash {
        pos += 1;
        pos += strspn(&url[pos..], b"0");
        if pos == slash && url[pos - 1] == b'0' {
            pos -= 1;
        }
        let digits = &url[pos..slash];
        if pos == slash {
            // `:` with no number, same as the default.
        } else if digits == b"80" && norm.starts_with(b"http:") {
        } else if digits == b"443" && norm.starts_with(b"https:") {
        } else {
            if strspn(digits, b"0123456789") < digits.len() {
                return None;
            }
            // A 16-bit port, and 0 means "next available" so it is not one.
            let pnum: u64 = if digits.len() <= 5 {
                std::str::from_utf8(digits).ok()?.parse().unwrap_or(0)
            } else {
                0
            };
            if pnum == 0 || pnum > 65535 {
                return None;
            }
            norm.push(b':');
            norm.extend_from_slice(digits);
        }
        pos = slash;
    }

    // The path, with `.`/`..` segments resolved and a leading `/` added if it
    // is missing, being careful not to unescape any delimiter.
    let path_off = norm.len();
    norm.push(b'/');
    if url.get(pos) == Some(&b'/') {
        pos += 1;
    }
    loop {
        let seg_start_off = norm.len();
        let next_slash = pos + strcspn(&url[pos..], b"/?#");
        let mut skip_add_slash = false;
        if !append_normalized_escapes(&mut norm, &url[pos..next_slash]) {
            return None;
        }
        match &norm[seg_start_off..] {
            b"." => {
                // Drop the `.`, but never the path's leading `/`.
                if seg_start_off == path_off + 1 {
                    norm.truncate(norm.len() - 1);
                    skip_add_slash = true;
                } else {
                    norm.truncate(norm.len() - 2);
                }
            }
            b".." => {
                // Drop the `..` and the segment before it, but never the
                // leading `/` — with nothing before it the URL is invalid.
                let mut prev = norm.len() - 3;
                if prev == path_off {
                    return None;
                }
                loop {
                    prev -= 1;
                    if norm[prev] == b'/' {
                        break;
                    }
                }
                if prev == path_off {
                    norm.truncate(prev + 1);
                    skip_add_slash = true;
                } else {
                    norm.truncate(prev);
                }
            }
            _ => {}
        }
        pos = next_slash;
        if url.get(pos) != Some(&b'/') {
            break;
        }
        pos += 1;
        if !skip_add_slash {
            norm.push(b'/');
        }
    }

    // Whatever query or fragment is left, %-escapes normalized.
    if pos < url.len() && !append_normalized_escapes(&mut norm, &url[pos..]) {
        return None;
    }
    // Everything appended above is ASCII: an escape or a byte that passed the
    // `>= 0x7F` test.
    String::from_utf8(norm).ok()
}


/// `fsck.c::fsck_tag_standalone` (fsck.c:1021-1131), the header walk in full.
///
/// Every walking caller parses the tag first and gives up on a malformed one, so
/// from `git fsck`, `git index-pack --strict` and `git unpack-objects --strict`
/// the `object`/`type`/`tag` lines are known present by the time this runs.
/// `git mktag` and `index_mem()` — `git hash-object -t tag` — are the two entry
/// points that hand over a raw buffer, so the ids git reports for a missing or
/// malformed header are reported here rather than skipped.
///
/// The `tag` name is validated whichever way the buffer arrived, because gix
/// accepts names `check_refname_format()` rejects.
fn check_tag(data: &[u8], rep: &mut Reporter<'_>) {
    // Every `goto done` below returns `ret`, the last `report()`'s answer
    // (fsck.c:1037-1131).
    if verify_headers(data, rep) {
        return;
    }
    // `if (buffer >= buffer_end || !skip_prefix(buffer, "object ", &buffer))`
    // (fsck.c:1041-1044).
    let Some(after_object) = strip(data, b"object ") else {
        rep.report(&MISSING_OBJECT, "invalid format - expected 'object' line");
        return;
    };
    // `if (parse_oid_hex_algop(buffer, tagged_oid, &p, …) || *p != '\n')`
    // (fsck.c:1045-1049). The width is the repository's, which `fsck_tag` reads
    // off `options->repo->hash_algo`; `check_tag` is only ever handed a buffer
    // whose ids are `HEXSZ_MAX` or `HEXSZ_SHA1` wide, so the first hex run that
    // ends in a newline decides it.
    // A `report()` that answers 0 carries on from `p + 1`, which is only
    // defined when the id itself parsed (fsck.c:1045-1050); `parse_tag_buffer()`
    // has already refused any other `object` line, so this stops either way.
    let Some(nl) = after_object.iter().position(|&b| b == b'\n') else {
        rep.report(&BAD_OBJECT_SHA1, "invalid 'object' line format - bad sha1");
        return;
    };
    if !matches!(nl, 40 | 64) || !after_object[..nl].iter().all(u8::is_ascii_hexdigit) {
        rep.report(&BAD_OBJECT_SHA1, "invalid 'object' line format - bad sha1");
        return;
    }
    let p = &after_object[nl + 1..];
    // `if (buffer >= buffer_end || !skip_prefix(buffer, "type ", &buffer))`
    // (fsck.c:1052-1055).
    let Some(after_type) = strip(p, b"type ") else {
        rep.report(&MISSING_TYPE_ENTRY, "invalid format - expected 'type' line");
        return;
    };
    // `eol = memchr(...); if (!eol) report(MISSING_TYPE, "invalid format -
    // unexpected end after 'type' line")` (fsck.c:1056-1060) — git's wording says
    // `'type'` for both this and `missingTag` below.
    let Some(eol) = after_type.iter().position(|&b| b == b'\n') else {
        rep.report(&MISSING_TYPE, "invalid format - unexpected end after 'type' line");
        return;
    };
    // `*tagged_type = type_from_string_gently(buffer, eol - buffer, 1);`
    // (fsck.c:1061-1066).
    if !matches!(&after_type[..eol], b"blob" | b"tree" | b"commit" | b"tag")
        && rep.report(&BAD_TYPE, "invalid 'type' value")
    {
        return;
    }
    let p = &after_type[eol + 1..];
    // `if (buffer >= buffer_end || !skip_prefix(buffer, "tag ", &buffer))`
    // (fsck.c:1068-1071).
    let Some(p) = strip(p, b"tag ") else {
        rep.report(&MISSING_TAG_ENTRY, "invalid format - expected 'tag' line");
        return;
    };
    let Some(eol) = p.iter().position(|&b| b == b'\n') else {
        rep.report(&MISSING_TAG, "invalid format - unexpected end after 'type' line");
        return;
    };
    // fsck.c:1077-1085.
    let name = &p[..eol];
    if !refname_ok(name)
        && rep.report(&BAD_TAG_NAME, format!("invalid 'tag' name: {}", String::from_utf8_lossy(name)))
    {
        return;
    }
    let p = &p[eol + 1..];
    // fsck.c:1088-1095: a missing `tagger` stops only when `report()` says so;
    // `fsck_ident()`'s answer is kept in `ret` but does not end the walk.
    let mut rest = match strip(p, b"tagger ") {
        None => {
            // Early tags have no tagger, so git only warns.
            if rep.report(&MISSING_TAGGER_ENTRY, "invalid format - expected 'tagger' line") {
                return;
            }
            p
        }
        Some(after) => check_ident(after, rep).0,
    };
    // fsck.c:1097-1113: a `gpgsig`/`gpgsig-sha256` header and its ` `-indented
    // continuation lines may follow the tagger. Their `badGpgsig` and
    // `badHeaderContinuation` reports need a header line with no newline, which
    // `verify_headers()` has already refused (see [`BAD_GPGSIG`]), so every line
    // skipped here has one.
    if let Some(sig) = strip(rest, b"gpgsig ").or_else(|| strip(rest, b"gpgsig-sha256 ")) {
        rest = skip_line(sig).unwrap_or(&[]);
        while rest.starts_with(b" ") {
            rest = skip_line(rest).unwrap_or(&[]);
        }
    }
    // fsck.c:1115-1126.
    if !rest.is_empty() && !rest.starts_with(b"\n") {
        rep.report(&EXTRA_HEADER_ENTRY, "invalid format - extra header(s) after 'tagger'");
    }
}

/// `refs.c::check_refname_format(refs/tags/<name>, 0)` reduced to the rules a
/// tag name can break: no empty component, no leading dot or trailing `.lock`
/// in a component, no `..`, no ASCII control character, none of ` ~^:?*[\`,
/// no trailing slash and no `@{`.
fn refname_ok(name: &[u8]) -> bool {
    if name.is_empty() || name.ends_with(b"/") || name.ends_with(b".") {
        return false;
    }
    for component in name.split(|&b| b == b'/') {
        if component.is_empty() || component.starts_with(b".") || component.ends_with(b".lock") {
            return false;
        }
    }
    for (i, &b) in name.iter().enumerate() {
        let bad = b < 0x20
            || b == 0x7f
            || matches!(b, b' ' | b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
            || (b == b'.' && name.get(i + 1) == Some(&b'.'))
            || (b == b'@' && name.get(i + 1) == Some(&b'{'));
        if bad {
            return false;
        }
    }
    true
}
