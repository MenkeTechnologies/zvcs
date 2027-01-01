//! `git pack-objects` — create a packed archive of objects.
//!
//! # Pack layout matches git's
//!
//! The pack written here is delta-compressed by
//! [`gix_pack::data::output::delta`], which is git's own delta machinery ported
//! from `diff-delta.c` and `builtin/pack-objects.c`: the same Rabin-fingerprint
//! encoder, the same sliding window sorted by type, name-hash and size, and the
//! same `--window`/`--depth`/`--window-memory` heuristics deciding which pairs
//! are worth deltifying. `--delta-base-offset` selects `OBJ_OFS_DELTA` over
//! `OBJ_REF_DELTA` exactly as it does in git.
//!
//! Objects are enumerated in `traverse_commit_list()`'s order (see
//! [`traverse_commit_list`]) and written in `compute_write_order()`'s (see
//! [`compute_write_order`]), so the entry sequence, the type and size of every
//! entry, and which entry deltifies against which at what depth all agree with
//! stock git — checked entry-for-entry with `verify-pack -v` on the `linear`,
//! `branched` and `merged` harness fixtures, including the tag-tip regrouping
//! `--include-tag` exercises.
//!
//! An object already stored in one of the repository's packs is copied out of it
//! byte for byte — git's `write_reuse_object()`, see [`write_reuse_entry`] — so
//! for those the deflate stream is not written at all, only re-headered. That is
//! why a repack of an already-packed repository ignores `pack.compression`,
//! `core.compression` and `--compression`: there is nothing left to compress.
//! `--no-reuse-object` switches the copy off and sends every entry through the
//! deflater below.
//!
//! **For everything else the deflate stream is the one part not written here**,
//! so it is worth saying what has actually been observed of it rather than
//! assuming. The
//! vendored `gix-zlib` compresses through `zlib-rs` where git links zlib, and
//! at the pack's default level the two have matched byte-for-byte on every
//! corpus checked so far: the `packed` fixture's 31-object pack, a 402-object
//! pack of small text blobs, and a 102 KiB pack mixing prose, C source and
//! incompressible random bytes each came out with the same length and the same
//! `<base-name>-<hash>.{pack,idx,rev}` name from both implementations. That is
//! agreement on the inputs measured, not a guarantee for every input: the two
//! are different implementations and nothing here pins them together. A
//! divergence would show up as a pack that verifies but is named differently,
//! which is the shape to look for. `git verify-pack`, `git index-pack --verify`
//! and `git unpack-objects` all accept what is written either way.
//!
//! Deltas are reused from an existing pack as `check_object()` reuses them (see
//! [`reused_delta_bases`]), and the chains they form are cut back to `--depth`
//! by [`break_delta_chains`] exactly as `get_object_details()`'s second pass
//! does. A reused delta's stored bytes are copied across with the entry; only a
//! delta the pack split made unusable is recomputed, by the same encoder that
//! produced it. Reuse also decides what the search may *not* reconsider: a pair
//! that one existing pack already holds, with the target stored whole, was
//! weighed by whoever wrote that pack and is left alone — `try_delta()`'s
//! opening shortcut — and an object carrying reused deltas may only spend what
//! is left of `--depth` above them, which is `check_delta_limit()`. Both are
//! what makes repacking an already-packed repository land on the pack it
//! already has instead of a differently-deltified one, and both are off under
//! `--no-reuse-delta`.
//!
//! Delta islands (`--delta-islands`, which `repack -i` passes) are
//! `delta-islands.c` ported whole — see [`IslandMarks`]: the internal rev list
//! walks under `--topo-order`, the marks steer both the search's sort and its
//! base choice, and `pack.islandCore` splits the write order into two layers.
//! The sort is the one place the C library shows through: `island_delta_cmp()`
//! is not a total order, so the pack is whatever the platform `qsort()` makes
//! of it, and that is the `qsort()` called.
//!
//! A **thin** pack is written where the caller supplies the revision walk's edge
//! commits — see [`write_pack`]'s `boundary`, [`PreferredBases`] and
//! [`interleave_preferred_bases`]. Their trees join the delta window as git's
//! preferred bases, so an entry may be an `OBJ_REF_DELTA` on an object the pack
//! does not carry because the receiver reached it already. `bundle create` is
//! the caller that does this, because `write_pack_data()` spawns
//! `pack-objects --thin` unconditionally, and `push`/`send-pack` do the same
//! with `pack-objects --revs --thin --stdout` (odb/source-files.c:827-832).
//! This command's own `--thin` is what makes git ask for edges at all
//! (`cmd_pack_objects()` pushes `--objects-edge` under it, or
//! `--objects-edge-aggressive` with `--shallow`, and plain `--objects`
//! otherwise, builtin/pack-objects.c:5323-5329), and it turns the *internal rev
//! list* on in the same breath — which decides whether stdin is a list of
//! revisions or a bare object list, and is also what `--stdin-packs` and
//! `--cruft` refuse to be combined with. [`walk_edges`] is
//! `mark_edges_uninteresting()`'s report of the edge commits a `^rev` leaves.
//!
//! The pack's **entry order is the caller's**: [`write_pack`] writes `counts`
//! in the order it arrives in, and git's own order is its revision walk's. Given
//! the same revisions in the same order this module reproduces git's pack byte
//! for byte, so an order a caller chooses for itself is the one thing that still
//! separates two otherwise identical packs: `upload-pack` presents its `want`s
//! in the order the client listed them rather than the order git's walk would.
//!
//! The knobs with nothing to steer are the ones tied to substrate that is still
//! missing: `--path-walk`, `--sparse`
//! and `--shallow`. `--write-bitmap-index` *does* write a `.bitmap` — see
//! [`bitmap_file`] — unless the pack is missing part of the closure a bitmap
//! must cover, in which case it warns as git does and writes none.
//!
//! # What is reproduced exactly
//!
//! * the object *set*: which objects end up in the pack, for `--all`,
//!   `--reflog`, `--indexed-objects`, `--revs`, `--stdin-packs`, `--unpacked`,
//!   `--cruft`, a bare object list on stdin, and every combination of those
//!   (see [`collect_counts`]), walked as `get_object_list()` walks it — an
//!   exclusion marks only what git marks (see [`traverse_revs`]), and a
//!   `--filter` (every form, repeated or `combine:`d) runs inside that walk
//!   through the shared [`super::list_objects_filter`] — and put to
//!   `want_object_in_pack()` for `--incremental`, `--local`,
//!   `--honor-pack-keep` and `--keep-pack` (see [`PackInventory`]), then
//!   `--keep-unreachable`, `--unpack-unreachable[=<time>]` and `--include-tag`
//!   (see [`after_traversal`]). A bare object list packs exactly the ids it
//!   names — `add_object_entry()` adds one object and no traversal follows — and
//!   an id naming nothing is carried to the write and dies there, as git's does
//! * the object *order*, both the enumeration order and the write order
//! * the *artifacts*: `<base>-<hash>.pack`, `.idx` (v1 and v2), `.rev`, and
//!   `.mtimes` for `--cruft` — the files whose presence and count callers and
//!   state probes observe
//! * the exit codes and diagnostics, including the `error:`/`fatal:` pair and
//!   exit 128 git emits when the output path cannot be written
//! * `-h` → git's 4170-byte usage block on stdout, exit 0
//! * git's parse-options behaviour for every option in the table, including
//!   unambiguous long-option abbreviation (`--stdi` → `--stdin-packs`), `--no-`
//!   negations, `=value` vs. separate-argv values, and `-q`/`-h`
//! * the parse-options diagnostics, each byte-for-byte: `unknown option`,
//!   `unknown switch`, `ambiguous option`, `takes no value`, `requires a value`,
//!   and the integer/magnitude value-type messages
//! * the value-callback `fatal:`s git raises *during* parsing, in argv order:
//!   `--index-version` (git's `strtoul` grammar, including the `,<offset>` tail
//!   and the `off32_limit` sign check), `--missing`, `--stdin-packs=<mode>`, and
//!   `--filter` (git's full `gently_parse_list_objects_filter` grammar:
//!   `blob:none`, `blob:limit=<n>`, `tree:<depth>`, `sparse:oid=`, the dropped
//!   `sparse:path=`, `object:type=<t>`, and recursive `combine:` with its
//!   percent-decode and reserved-character checks)
//! * the usage-on-no-output rule (`pack_to_stdout != !base_name`, plus a second
//!   positional) and every post-parse `fatal:` git emits before it touches the
//!   object database, in git's own order: bad compression level, `--thin`
//!   without `--stdout`, the `--keep-unreachable`/`--unpack-unreachable`
//!   conflict, the two `cannot use internal rev list with ...` diagnostics, the
//!   `--stdin-packs`/`--cruft` conflict, `--max-pack-size` with `--stdout`, and
//!   `--name-hash-version`
//! * the empty object set: no source named and nothing on stdin yields git's
//!   12-byte header plus trailing checksum, which *is* byte-identical because
//!   there is no entry to order and no delta to compute. `--non-empty`
//!   suppresses it entirely (no output, exit 0).
//!
//! (all checked against git 2.55.0.)
//!
//! # Remaining gaps
//!
//! Stated so this doc claims no more than the code does:
//!
//!   * `--max-pack-size` does not split the output across several packs; one
//!     pack is always written. Splitting only ever triggers on repositories far
//!     larger than the limit, and the split boundary is a function of the delta
//!     encoding this module does not have.
//!   * the compression *diagnostic* (`bad pack compression level <n>`) fires
//!     only for a value given on the command line; an out-of-range
//!     `pack.compression`/`core.compression` is ignored rather than fatal.
//!   * `pack.packSizeLimit` supplies `--max-pack-size`'s default, is validated
//!     the moment the config is read (ahead of parse-options, so a bad value is
//!     fatal even for `-h`), and warns below git's 1 MiB floor — but, like
//!     `--max-pack-size` itself, does not split the output.
//!   * `--exclude-promisor-objects` leaves a promisor pack's objects out of the
//!     `--stdin-packs` walk alone.
//!   * `<rev>^!` and `<rev>^@` among the revision arguments on stdin are
//!     validated and then dropped, and `--shallow <oid>` registers no boundary.
//!   * `--include-tag` only follows an enumeration from a revision walk or an
//!     object list, not `--stdin-packs` or `--cruft`.
//!
//! # Configuration honoured
//!
//!   * `pack.indexVersion`, `pack.writeReverseIndex` — the `.idx` format and
//!     whether a `.rev` accompanies the pack.
//!   * `pack.packSizeLimit` — as above.
//!   * `pack.window`, `pack.depth`, `pack.windowMemory`, `pack.deltaCacheSize`,
//!     `pack.deltaCacheLimit`, `pack.threads` — the delta search, each
//!     overridable by its command-line counterpart. A window or depth of zero
//!     turns the search off and every object is stored whole.
//!   * `pack.compression`, falling back to `core.compression` — the zlib level
//!     every entry that is *not* copied out of an existing pack is deflated at,
//!     shadowed by `--compression`.
//!   * `core.bigFileThreshold` — `get_object_details()` sets `no_try_delta` on
//!     anything over it, so an oversized object is never a delta candidate.
//!   * `core.fsync` / `core.fsyncMethod` — the pack is hardened when the `pack`
//!     component is in the set, its `.idx`/`.rev`/`.mtimes` when `pack-metadata`
//!     is. `core.fsyncObjectFiles` is read for its deprecation warning and its
//!     effect on the `loose-object` component.
//!   * `pack.usePathWalk` — the default for `--path-walk`, resolved by
//!     [`resolve_path_walk`] exactly as `builtin/pack-objects.c:5188-5197` does.
//!     The walk itself is not implemented, but the *diagnostics* the flag gates
//!     are: `--path-walk` (however it was turned on) together with
//!     `--delta-islands`, or with a `--filter` carrying a non-zero `tree:<n>`,
//!     warns `cannot use <option> with --path-walk` and switches the walk back
//!     off — see [`path_walk_filter_compatible`].
//!   * `pack.useSparse`, `pack.readReverseIndex`,
//!     `pack.useBitmapBoundaryTraversal` — read through
//!     [`crate::repo_settings::RepoSettings`], which git resolves in
//!     `prepare_repo_settings()` before `git_pack_config()` and therefore before
//!     parse-options; a value that is not a boolean is fatal here just as it is
//!     in git, `-h` included. None of the three steers anything in this port;
//!     each field on `RepoSettings` says what it would have steered.
//!   * `pack.useBitmaps`, `pack.allowPackReuse` — read in
//!     [`PackConfig::load`], git's `git_pack_config()`. Neither reading an
//!     existing `.bitmap` nor verbatim pack reuse exists here, so both are
//!     validated and reported and then unused; `pack.allowPackReuse` has its own
//!     tri-state grammar and its own `fatal:`, which is why it is not a plain
//!     boolean.

use anyhow::Result;
use gix::hash::ObjectId;
use gix::odb::pack;
use gix::odb::pack::FindExt;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::process::ExitCode;

use super::list_objects_filter::{
    filter_object, parse_list_objects_filter, Filter, FilterOptions, ShownButRevisit, Situation, LOFR_DO_SHOW,
    LOFR_MARK_SEEN, LOFR_SKIP_TREE,
};

/// Stock git's `pack-objects` usage block, byte-for-byte (4170 bytes, git
/// 2.55.0), including the trailing blank line. Printed on `-h` (stdout), after
/// the `unknown option` / `unknown switch` diagnostics (stderr), on stdout after
/// the `ambiguous option` diagnostic, and on stderr on its own when neither an
/// output file nor `--stdout` was given.
const USAGE: &str = r#"usage: git pack-objects [-q | --progress | --all-progress] [--all-progress-implied]
                        [--no-reuse-delta] [--delta-base-offset] [--non-empty]
                        [--local] [--incremental] [--window=<n>] [--depth=<n>]
                        [--revs [--unpacked | --all]] [--keep-pack=<pack-name>]
                        [--cruft] [--cruft-expiration=<time>]
                        [--stdout [--filter=<filter-spec>] | <base-name>]
                        [--shallow] [--keep-true-parents] [--[no-]sparse]
                        [--name-hash-version=<n>] [--path-walk] < <object-list>

    -q, --[no-]quiet      do not show progress meter
    --[no-]progress       show progress meter
    --[no-]all-progress   show progress meter during object writing phase
    --[no-]all-progress-implied
                          similar to --all-progress when progress meter is shown
    --index-version <version>[,<offset>]
                          write the pack index file in the specified idx format version
    --max-pack-size <n>   maximum size of each output pack file
    --[no-]local          ignore borrowed objects from alternate object store
    --[no-]incremental    ignore packed objects
    --[no-]window <n>     limit pack window by objects
    --window-memory <n>   limit pack window by memory in addition to object limit
    --[no-]depth <n>      maximum length of delta chain allowed in the resulting pack
    --[no-]reuse-delta    reuse existing deltas
    --[no-]reuse-object   reuse existing objects
    --[no-]delta-base-offset
                          use OFS_DELTA objects
    --[no-]threads <n>    use threads when searching for best delta matches
    --[no-]non-empty      do not create an empty pack output
    --[no-]revs           read revision arguments from standard input
    --unpacked            limit the objects to those that are not yet packed
    --all                 include objects reachable from any reference
    --reflog              include objects referred by reflog entries
    --indexed-objects     include objects referred to by the index
    --[no-]stdin-packs[=<mode>]
                          read packs from stdin
    --[no-]stdout         output pack to stdout
    --[no-]include-tag    include tag objects that refer to objects to be packed
    --[no-]keep-unreachable
                          keep unreachable objects
    --[no-]pack-loose-unreachable
                          pack loose unreachable objects
    --[no-]unpack-unreachable[=<time>]
                          unpack unreachable objects newer than <time>
    --[no-]cruft          create a cruft pack
    --[no-]cruft-expiration[=<time>]
                          expire cruft objects older than <time>
    --[no-]sparse         use the sparse reachability algorithm
    --[no-]thin           create thin packs
    --[no-]path-walk      use the path-walk API to walk objects when possible
    --[no-]shallow        create packs suitable for shallow fetches
    --[no-]honor-pack-keep
                          ignore packs that have companion .keep file
    --[no-]keep-pack <name>
                          ignore this pack
    --[no-]compression <n>
                          pack compression level
    --[no-]keep-true-parents
                          do not hide commits by grafts
    --[no-]use-bitmap-index
                          use a bitmap index if available to speed up counting objects
    --[no-]write-bitmap-index
                          write a bitmap index together with the pack index
    --[no-]filter <args>  object filtering
    --missing <action>    handling for missing objects
    --[no-]exclude-promisor-objects
                          do not pack objects in promisor packfiles
    --[no-]exclude-promisor-objects-best-effort
                          implies --missing=allow-any
    --[no-]delta-islands  respect islands during delta compression
    --[no-]uri-protocol <protocol>
                          exclude any configured uploadpack.blobpackfileuri with this protocol
    --[no-]name-hash-version <n>
                          use the specified name-hash function to group similar objects

"#;

/// `USAGE_FULL`: the same block with the one `PARSE_OPT_HIDDEN` entry left in
/// (4265 bytes, git 2.55.0). `--write-bitmap-index-quiet` is hidden from `-h`
/// and shown by `--help-all`; the flag is otherwise a normal table entry, so it
/// resolves — and makes `--write-bit` ambiguous — either way.
const USAGE_ALL: &str = r#"usage: git pack-objects [-q | --progress | --all-progress] [--all-progress-implied]
                        [--no-reuse-delta] [--delta-base-offset] [--non-empty]
                        [--local] [--incremental] [--window=<n>] [--depth=<n>]
                        [--revs [--unpacked | --all]] [--keep-pack=<pack-name>]
                        [--cruft] [--cruft-expiration=<time>]
                        [--stdout [--filter=<filter-spec>] | <base-name>]
                        [--shallow] [--keep-true-parents] [--[no-]sparse]
                        [--name-hash-version=<n>] [--path-walk] < <object-list>

    -q, --[no-]quiet      do not show progress meter
    --[no-]progress       show progress meter
    --[no-]all-progress   show progress meter during object writing phase
    --[no-]all-progress-implied
                          similar to --all-progress when progress meter is shown
    --index-version <version>[,<offset>]
                          write the pack index file in the specified idx format version
    --max-pack-size <n>   maximum size of each output pack file
    --[no-]local          ignore borrowed objects from alternate object store
    --[no-]incremental    ignore packed objects
    --[no-]window <n>     limit pack window by objects
    --window-memory <n>   limit pack window by memory in addition to object limit
    --[no-]depth <n>      maximum length of delta chain allowed in the resulting pack
    --[no-]reuse-delta    reuse existing deltas
    --[no-]reuse-object   reuse existing objects
    --[no-]delta-base-offset
                          use OFS_DELTA objects
    --[no-]threads <n>    use threads when searching for best delta matches
    --[no-]non-empty      do not create an empty pack output
    --[no-]revs           read revision arguments from standard input
    --unpacked            limit the objects to those that are not yet packed
    --all                 include objects reachable from any reference
    --reflog              include objects referred by reflog entries
    --indexed-objects     include objects referred to by the index
    --[no-]stdin-packs[=<mode>]
                          read packs from stdin
    --[no-]stdout         output pack to stdout
    --[no-]include-tag    include tag objects that refer to objects to be packed
    --[no-]keep-unreachable
                          keep unreachable objects
    --[no-]pack-loose-unreachable
                          pack loose unreachable objects
    --[no-]unpack-unreachable[=<time>]
                          unpack unreachable objects newer than <time>
    --[no-]cruft          create a cruft pack
    --[no-]cruft-expiration[=<time>]
                          expire cruft objects older than <time>
    --[no-]sparse         use the sparse reachability algorithm
    --[no-]thin           create thin packs
    --[no-]path-walk      use the path-walk API to walk objects when possible
    --[no-]shallow        create packs suitable for shallow fetches
    --[no-]honor-pack-keep
                          ignore packs that have companion .keep file
    --[no-]keep-pack <name>
                          ignore this pack
    --[no-]compression <n>
                          pack compression level
    --[no-]keep-true-parents
                          do not hide commits by grafts
    --[no-]use-bitmap-index
                          use a bitmap index if available to speed up counting objects
    --[no-]write-bitmap-index
                          write a bitmap index together with the pack index
    --[no-]write-bitmap-index-quiet
                          write a bitmap index if possible
    --[no-]filter <args>  object filtering
    --missing <action>    handling for missing objects
    --[no-]exclude-promisor-objects
                          do not pack objects in promisor packfiles
    --[no-]exclude-promisor-objects-best-effort
                          implies --missing=allow-any
    --[no-]delta-islands  respect islands during delta compression
    --[no-]uri-protocol <protocol>
                          exclude any configured uploadpack.blobpackfileuri with this protocol
    --[no-]name-hash-version <n>
                          use the specified name-hash function to group similar objects

"#;

/// How an option consumes (and validates) its value.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// `OPT_BOOL`/`OPT_SET_INT`: no value; `--opt=x` is an error.
    Bool,
    /// `OPT_INTEGER`: signed, optional single `k`/`m`/`g` suffix.
    Int,
    /// `OPT_MAGNITUDE`: as `Int` but non-negative.
    Magnitude,
    /// `OPT_STRING`/`OPT_CALLBACK`: any value, from `=` or the next argv entry.
    Str,
    /// `PARSE_OPT_OPTARG`: value only ever comes from `=`.
    OptStr,
}

/// One entry of git's `pack-objects` option table.
struct OptDef {
    long: &'static str,
    kind: Kind,
    /// Whether `--no-<long>` is accepted (`--[no-]` in the usage block).
    negatable: bool,
}

/// The long-option table **in git's declaration order**, which is the order the
/// usage block lists them in. The order is load-bearing: parse-options resolves
/// an ambiguous abbreviation by reporting the last two matches it walked past,
/// so reordering this array changes the text of `ambiguous option` diagnostics.
const OPTS: &[OptDef] = &[
    OptDef { long: "quiet", kind: Kind::Bool, negatable: true },
    OptDef { long: "progress", kind: Kind::Bool, negatable: true },
    OptDef { long: "all-progress", kind: Kind::Bool, negatable: true },
    OptDef { long: "all-progress-implied", kind: Kind::Bool, negatable: true },
    OptDef { long: "index-version", kind: Kind::Str, negatable: false },
    OptDef { long: "max-pack-size", kind: Kind::Magnitude, negatable: false },
    OptDef { long: "local", kind: Kind::Bool, negatable: true },
    OptDef { long: "incremental", kind: Kind::Bool, negatable: true },
    OptDef { long: "window", kind: Kind::Int, negatable: true },
    OptDef { long: "window-memory", kind: Kind::Magnitude, negatable: false },
    OptDef { long: "depth", kind: Kind::Int, negatable: true },
    OptDef { long: "reuse-delta", kind: Kind::Bool, negatable: true },
    OptDef { long: "reuse-object", kind: Kind::Bool, negatable: true },
    OptDef { long: "delta-base-offset", kind: Kind::Bool, negatable: true },
    OptDef { long: "threads", kind: Kind::Int, negatable: true },
    OptDef { long: "non-empty", kind: Kind::Bool, negatable: true },
    OptDef { long: "revs", kind: Kind::Bool, negatable: true },
    OptDef { long: "unpacked", kind: Kind::Bool, negatable: false },
    OptDef { long: "all", kind: Kind::Bool, negatable: false },
    OptDef { long: "reflog", kind: Kind::Bool, negatable: false },
    OptDef { long: "indexed-objects", kind: Kind::Bool, negatable: false },
    OptDef { long: "stdin-packs", kind: Kind::OptStr, negatable: true },
    OptDef { long: "stdout", kind: Kind::Bool, negatable: true },
    OptDef { long: "include-tag", kind: Kind::Bool, negatable: true },
    OptDef { long: "keep-unreachable", kind: Kind::Bool, negatable: true },
    OptDef { long: "pack-loose-unreachable", kind: Kind::Bool, negatable: true },
    OptDef { long: "unpack-unreachable", kind: Kind::OptStr, negatable: true },
    OptDef { long: "cruft", kind: Kind::Bool, negatable: true },
    OptDef { long: "cruft-expiration", kind: Kind::OptStr, negatable: true },
    OptDef { long: "sparse", kind: Kind::Bool, negatable: true },
    OptDef { long: "thin", kind: Kind::Bool, negatable: true },
    OptDef { long: "path-walk", kind: Kind::Bool, negatable: true },
    OptDef { long: "shallow", kind: Kind::Bool, negatable: true },
    OptDef { long: "honor-pack-keep", kind: Kind::Bool, negatable: true },
    OptDef { long: "keep-pack", kind: Kind::Str, negatable: true },
    OptDef { long: "compression", kind: Kind::Int, negatable: true },
    OptDef { long: "keep-true-parents", kind: Kind::Bool, negatable: true },
    OptDef { long: "use-bitmap-index", kind: Kind::Bool, negatable: true },
    OptDef { long: "write-bitmap-index", kind: Kind::Bool, negatable: true },
    // `PARSE_OPT_HIDDEN` (pack-objects.c:5134-5137): absent from `-h`, present in
    // `--help-all`, and a first-class entry for resolution either way — which is
    // what makes `--write-bit` ambiguous with `--write-bitmap-index`.
    OptDef { long: "write-bitmap-index-quiet", kind: Kind::Bool, negatable: true },
    OptDef { long: "filter", kind: Kind::Str, negatable: true },
    OptDef { long: "missing", kind: Kind::Str, negatable: false },
    OptDef { long: "exclude-promisor-objects", kind: Kind::Bool, negatable: true },
    OptDef { long: "exclude-promisor-objects-best-effort", kind: Kind::Bool, negatable: true },
    OptDef { long: "delta-islands", kind: Kind::Bool, negatable: true },
    OptDef { long: "uri-protocol", kind: Kind::Str, negatable: true },
    OptDef { long: "name-hash-version", kind: Kind::Int, negatable: true },
];

/// [`OPTS`] projected into the shape the shared `parse_long_opt()` port reads
/// (`porcelain::resolve_long`). Derived rather than written out a second time,
/// so the two can never drift and the indices stay interchangeable: [`OPTS`]
/// says what a value does once the name is resolved, this says what the
/// resolver itself reads while resolving it.
const LONG_OPTS: &[super::LongOpt] = &{
    let mut out = [super::LongOpt { name: "", neg: false, arg: super::Arg::None }; OPTS.len()];
    let mut i = 0;
    while i < OPTS.len() {
        let def = &OPTS[i];
        out[i] = super::LongOpt {
            name: def.long,
            neg: def.negatable,
            arg: match def.kind {
                Kind::Bool => super::Arg::None,
                Kind::OptStr => super::Arg::Optional,
                _ => super::Arg::Required,
            },
        };
        i += 1;
    }
    out
};

/// The only `--missing=<action>` values git accepts.
const MISSING_ACTIONS: [&str; 3] = ["error", "allow-any", "allow-promisor"];

/// `enum missing_action` as `option_parse_missing_action()` sets it
/// (builtin/pack-objects.c:4463-4491): which `fn_show_object` the traversal
/// hands its objects to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MissingAction {
    /// `show_object()`: every object is packed, a missing one failing later.
    #[default]
    Error,
    /// `show_object__ma_allow_any()` (:4433-4445): a missing object is
    /// quietly left out.
    AllowAny,
    /// `show_object__ma_allow_promisor()` (:4447-4461): left out only when a
    /// promisor pack promises it.
    AllowPromisor,
}

/// The only `--stdin-packs=<mode>` values; a bare `--stdin-packs` is the empty mode.
const STDIN_PACKS_MODES: [&str; 2] = ["", "follow"];

/// The flag state git derives while parsing, i.e. everything the post-parse
/// checks look at. Options that no check consults are accepted and dropped,
/// since the command bails before they could matter.
#[derive(Default)]
struct State {
    stdout: bool,
    thin: bool,
    /// `--shallow`: `cmd_pack_objects()` asks for `--objects-edge-aggressive`
    /// rather than `--objects-edge` under `--thin` (builtin/pack-objects.c:5323-5327).
    shallow: bool,
    cruft: bool,
    stdin_packs: bool,
    /// `--stdin-packs=follow`: `STDIN_PACKS_MODE_FOLLOW`
    /// (builtin/pack-objects.c:290-294).
    stdin_packs_follow: bool,
    /// `--cruft-expiration=<time>`, as typed: `option_parse_cruft_expiration()`
    /// stores `approxidate(arg)`, and the negated form clears it.
    cruft_expiration: Option<String>,
    unpacked: bool,
    keep_unreachable: bool,
    unpack_unreachable: bool,
    /// `--unpack-unreachable=<time>`, as typed: `option_parse_unpack_unreachable()`
    /// (builtin/pack-objects.c:5061-5073) stores `approxidate(arg)` in
    /// `unpack_unreachable_expiration`, and a bare or negated option clears it.
    unpack_unreachable_expiration: Option<String>,
    /// `--include-tag`: pack every annotated tag whose peeled target is packed.
    include_tag: bool,
    /// `--honor-pack-keep`, git's `ignore_packed_keep_on_disk`.
    honor_pack_keep: bool,
    /// `--keep-pack=<name>`, an `OPT_STRING_LIST`: each one marks the local
    /// pack of that basename kept in core (`add_extra_kept_packs()`).
    keep_packs: Vec<String>,
    non_empty: bool,
    /// The three options that name a source of objects all by themselves.
    all: bool,
    reflog: bool,
    indexed_objects: bool,
    /// `--revs` and the other options that turn on git's internal rev list
    /// without `--unpacked`'s stdin-packs exemption.
    internal_rev_list: bool,
    /// `--exclude-promisor-objects` turns the internal rev list on *after* the
    /// `--stdin-packs` check has already run, so it feeds only the `--cruft`
    /// one; `--exclude-promisor-objects-best-effort` feeds both. Kept apart
    /// from `internal_rev_list` because both are assignments, not accumulations:
    /// their `--no-` forms switch them back off.
    exclude_promisor: bool,
    exclude_promisor_best_effort: bool,
    /// `arg_missing_action`: the last `--missing=<action>`.
    missing: MissingAction,
    /// `--compression=<n>`, as the integer git parsed.
    compression: Option<i64>,
    /// `--name-hash-version=<n>`, as the integer git parsed.
    name_hash_version: Option<i64>,
    /// `--max-pack-size=<n>`, as the magnitude git parsed. Zero counts as unset,
    /// which is why this is the number and not a flag.
    max_pack_size: Option<i64>,
    /// `--index-version=<v>[,<offset>]`, just the `<v>`; `None` falls back to
    /// `pack.indexVersion` and then to 2.
    index_version: Option<u64>,
    /// The `,<offset>` tail of the last `--index-version` that had one:
    /// `popts->off32_limit`, which a later `--index-version` without a tail
    /// leaves alone (builtin/pack-objects.c:5040-5059). `None` is
    /// `reset_pack_idx_option()`'s 0x7fffffff (pack-write.c:17-23).
    off32_limit: Option<u32>,
    /// `--revs`: stdin carries rev-list arguments rather than an object list.
    revs: bool,
    /// `--incremental`: leave out objects an existing pack already holds.
    incremental: bool,
    /// `--local`: leave out objects an alternate holds.
    local: bool,
    /// `--window=<n>`: how many objects the delta search compares each object
    /// against. Overrides `pack.window`.
    window: Option<i64>,
    /// `--depth=<n>`: the longest delta chain to produce. Overrides `pack.depth`.
    depth: Option<i64>,
    /// `--window-memory=<n>`: the delta window's memory ceiling in bytes.
    /// Overrides `pack.windowMemory`.
    window_memory: Option<u64>,
    /// `--threads=<n>`: how many threads search for deltas. Overrides
    /// `pack.threads`; zero means one per logical core.
    threads: Option<i64>,
    /// `--delta-base-offset` / `--no-delta-base-offset`: whether deltas name
    /// their base by pack offset (`OBJ_OFS_DELTA`) or by object id
    /// (`OBJ_REF_DELTA`). Unset leaves git's default, which is by object id.
    delta_base_offset: Option<bool>,
    /// `--reuse-delta` / `--no-reuse-delta`: whether a delta already on disk is
    /// kept rather than searched for again. Unset leaves git's default, on.
    reuse_delta: Option<bool>,
    /// `--reuse-object` / `--no-reuse-object`: whether an entry already stored
    /// in a pack is copied out of it verbatim. Unset leaves git's default, on.
    reuse_object: Option<bool>,
    /// `filter_options`: every `--filter=<spec>` given, folded by
    /// `parse_list_objects_filter()` into one filter (a second one makes it a
    /// `combine:`), and cleared by `--no-filter`. The traversal runs it; see
    /// [`traverse_revs`].
    filter: Option<FilterOptions>,
    /// `--write-bitmap-index`: write a `.bitmap` beside the `.idx`.
    write_bitmap_index: bool,
    /// `--delta-islands`: honour `pack.island` in the delta search.
    delta_islands: bool,
    /// `--sparse` / `--no-sparse`. `None` leaves git's `sparse` at the value
    /// `prepare_repo_settings()` seeded it with (`pack.useSparse`, default on).
    sparse: Option<bool>,
    /// `--path-walk` / `--no-path-walk`. `None` is git's `path_walk = -1`, which
    /// [`resolve_path_walk`] then resolves against `pack.usePathWalk`.
    path_walk: Option<bool>,
    /// `--use-bitmap-index` / `--no-use-bitmap-index`. `None` is git's
    /// `use_bitmap_index = -1`; `pack.useBitmaps` only fills it in much later
    /// (`builtin/pack-objects.c:5334`), which is why the `--path-walk` default
    /// at :5189 sees the flag alone.
    use_bitmap_index: Option<bool>,
    /// git's `static int progress`: 0 silent, 1 the meters and the end-of-run
    /// summary, 2 also `Writing objects` and the delta thread count for a pack
    /// going to stdout (`progress > pack_to_stdout`, builtin/pack-objects.c:1340,
    /// 3214). Seeded from `isatty(2)` (:5177); `-q`, `--progress` (1) and
    /// `--all-progress` (2) write it, last one wins (:5046-5052).
    progress: u8,
    /// `--all-progress-implied`, which raises a non-zero `progress` to 2 once
    /// parsing is done (:5352-5353).
    all_progress_implied: bool,
    /// Non-option arguments; at most one (the base name) is legal.
    positionals: Vec<String>,
}

impl State {
    /// `if (pack_to_stdout || !rev_list_all) write_bitmap_index = 0;`
    /// (builtin/pack-objects.c:5432-5433).
    fn writes_bitmap(&self) -> bool {
        self.write_bitmap_index && !self.stdout && self.all
    }

    /// `name_hash_version` once `cmd_pack_objects()` has settled it
    /// (:5435-5438): `GIT_TEST_NAME_HASH_VERSION` fills an unset or negative
    /// one, and a bitmap forces version 1 (`validate_name_hash_version()`).
    fn settled_name_hash_version(&self) -> i64 {
        self.name_hash_version.filter(|version| *version >= 0).unwrap_or_else(|| {
            std::env::var("GIT_TEST_NAME_HASH_VERSION").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
        })
    }

    fn entry_name_hash_version(&self) -> i64 {
        if self.writes_bitmap() { 1 } else { self.settled_name_hash_version() }
    }

    /// The internal-rev-list flag as the `--stdin-packs` check sees it.
    ///
    /// `--thin` is part of it: `cmd_pack_objects()` sets `use_internal_rev_list`
    /// for it at builtin/pack-objects.c:5233-5237, which is *before* the
    /// `--stdin-packs` check at :5312 and the `--cruft` one at :5316 — so
    /// `pack-objects --stdin-packs --thin` and `--cruft --thin` both die.
    fn rev_list_at_stdin_packs_check(&self) -> bool {
        self.internal_rev_list || self.exclude_promisor_best_effort || self.thin
    }

    /// `use_internal_rev_list` as it stands at builtin/pack-objects.c:5392,
    /// where it decides what stdin *is*: rev-list arguments for
    /// `get_object_list()` (:4834-4858), or a bare object list for
    /// `read_object_list_from_stdin()`.
    ///
    /// Everything that reaches `use_internal_rev_list = 1` by then is folded in:
    /// the options recorded during parsing (`--revs`, `--all`, `--reflog`,
    /// `--indexed-objects`, `--keep-unreachable`, `--unpack-unreachable`,
    /// `--pack-loose-unreachable`), `--thin` (:5233), `--unpacked` unless
    /// `--stdin-packs` took it over (:5253), and the two promisor options
    /// (:5262-5275).
    fn internal_rev_list_at_stdin(&self) -> bool {
        self.rev_list_at_stdin_packs_check()
            || (self.unpacked && !self.stdin_packs)
            || (self.exclude_promisor && !self.stdin_packs)
    }

    /// The same flag as the later `--cruft` check sees it, by which point
    /// `--exclude-promisor-objects` has set it too.
    fn rev_list_at_cruft_check(&self) -> bool {
        self.rev_list_at_stdin_packs_check() || self.exclude_promisor
    }
}

/// The outcome of parsing: either a fully-formed request, or a diagnostic that
/// has already decided the exit code.
enum Parsed {
    Ok(State),
    Exit(ExitCode),
}

/// `enum pack_reuse` (`builtin/pack-objects.c:246-251`): how much of an existing
/// pack `pack-objects` may copy verbatim into the new one.
///
/// Nothing here reuses pack bytes — every entry is re-encoded from the object it
/// names — so the value only ever records what git *would* have done. It exists
/// as its own type rather than a boolean because `pack.allowPackReuse` is a
/// tri-state whose invalid values get their own diagnostic.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum PackReuse {
    /// `NO_PACK_REUSE` — the value a false boolean selects.
    None,
    /// `SINGLE_PACK_REUSE` — git's default, and what a true boolean selects.
    Single,
    /// `MULTI_PACK_REUSE` — `multi`, or `feature.experimental` by way of
    /// `r->settings.pack_use_multi_pack_reuse`.
    Multi,
}

/// The `git_pack_config()` keys this port reads that are not already resolved
/// elsewhere — `pack.useBitmaps` and `pack.allowPackReuse`.
///
/// git reads them in `repo_config(the_repository, git_pack_config, NULL)`
/// (`builtin/pack-objects.c:5173`), which runs *before* `parse_options`, so a
/// value git cannot read is fatal ahead of every parse diagnostic including
/// `-h`. Verified against git 2.55.0 inside a repository:
///
/// ```text
/// $ git -c pack.useBitmaps=bogus pack-objects -h
/// fatal: bad boolean config value 'bogus' for 'pack.usebitmaps'
/// $ git -c pack.allowPackReuse=bogus pack-objects -h
/// fatal: invalid pack.allowPackReuse value: 'bogus'
/// ```
#[derive(Copy, Clone, Debug)]
pub(crate) struct PackConfig {
    /// `use_bitmap_index_default` (`builtin/pack-objects.c:244`, set at :3709),
    /// the fallback for `--use-bitmap-index`. On in git.
    ///
    /// It only ever decides whether an existing `.bitmap` is *read* to shortcut
    /// counting; `gix-pack` has no bitmap reader, so the object list is walked
    /// either way and the pack is the same either way.
    pub(crate) use_bitmap_index_default: bool,
    /// `allow_pack_reuse` (`builtin/pack-objects.c:251`), seeded from
    /// `r->settings.pack_use_multi_pack_reuse` at :5167 and then overridden by
    /// `pack.allowPackReuse` at :3729-3743.
    pub(crate) allow_pack_reuse: PackReuse,
}

impl PackConfig {
    /// `git_pack_config()` for the two keys above, with `settings` supplying the
    /// `MULTI_PACK_REUSE` seed `prepare_repo_settings()` already resolved.
    ///
    /// `Err` carries the exact line git's `die()` prints, minus the `fatal: `
    /// prefix.
    pub(crate) fn load(
        repo: &gix::Repository,
        settings: &crate::repo_settings::RepoSettings,
    ) -> Result<Self, String> {
        // builtin/pack-objects.c:5167-5168, which runs before git_pack_config
        // and is therefore the value the config overrides rather than the other
        // way round.
        let mut allow_pack_reuse = if settings.pack_use_multi_pack_reuse {
            PackReuse::Multi
        } else {
            PackReuse::Single
        };

        // builtin/pack-objects.c:3729-3743. The boolean half is
        // `git_parse_maybe_bool_text`, the *word*-only grammar — not
        // `git_parse_maybe_bool` — so `true`/`yes`/`on`/`false`/`no`/`off` and
        // the empty string are booleans while the digits are not: git 2.55.0
        // rejects `pack.allowPackReuse=1` and `=0` with this key's own `die()`,
        // which is neither a `bad boolean config value` nor a numeric
        // diagnostic. The two mode words are compared with `strcasecmp`.
        match crate::config::last_value_implicit(repo, "pack.allowpackreuse") {
            None => {}
            // A key written with no `=` at all: `git_parse_maybe_bool_text(NULL)`
            // answers 1 before it looks at any text, so it is `SINGLE_PACK_REUSE`.
            Some(None) => allow_pack_reuse = PackReuse::Single,
            Some(Some(raw)) => {
                allow_pack_reuse = match crate::optint::maybe_bool_text(&raw) {
                    Some(true) => PackReuse::Single,
                    Some(false) => PackReuse::None,
                    None if raw.eq_ignore_ascii_case("single") => PackReuse::Single,
                    None if raw.eq_ignore_ascii_case("multi") => PackReuse::Multi,
                    // The one diagnostic here that names the key in git's
                    // camelCase: it is a `die()` with a literal
                    // `pack.allowPackReuse` in the format string, not the
                    // lowercased `var` the config reader hands the callback.
                    None => return Err(format!("invalid pack.allowPackReuse value: '{raw}'")),
                };
            }
        }

        // builtin/pack-objects.c:3725-3728, a plain `git_config_bool`.
        let use_bitmap_index_default =
            crate::repo_settings::config_bool_strict(repo, "pack.usebitmaps")?.unwrap_or(true);

        Ok(PackConfig {
            use_bitmap_index_default,
            allow_pack_reuse,
        })
    }
}

/// `path_walk_filter_compatible()` (`path-walk.c:686-689`), which is
/// `prepare_filters(NULL, options)` — the `info == NULL` half of
/// `prepare_filters_one()`.
///
/// With no `path_walk_info` to fill in, every filter form returns 1 except a
/// `tree:<depth>` with a non-zero depth, which `error()`s first and then returns
/// 0; `combine:` recurses and fails on the first sub-filter that does
/// (path-walk.c:574-674). So the answer is "does this filter contain a non-zero
/// `tree:<n>` anywhere", and the depth that answer found is the one git names.
///
/// `Err(depth)` is git's 0 return, carrying the number for the
/// `error: tree:<n> filter not supported by the path-walk API` line the caller
/// prints. Verified against git 2.55.0: `--filter=tree:0` is compatible,
/// `--filter=tree:1` and `--filter=combine:blob:none+tree:2` are not.
fn path_walk_filter_compatible(options: &FilterOptions) -> Result<(), u64> {
    match options {
        FilterOptions::TreeDepth(depth) if *depth != 0 => Err(*depth),
        FilterOptions::Combine(subs) => subs.iter().try_for_each(path_walk_filter_compatible),
        _ => Ok(()),
    }
}

/// `builtin/pack-objects.c:5188-5197`: the `--path-walk` default, resolved
/// immediately after the no-output usage check and before any of the post-parse
/// `die()`s.
///
/// ```c
/// if (path_walk < 0) {
///         if (use_bitmap_index > 0 || !use_internal_rev_list)
///                 path_walk = 0;
///         else if (the_repository->gitdir &&
///                  the_repository->settings.pack_use_path_walk)
///                 path_walk = 1;
///         else
///                 path_walk = git_env_bool("GIT_TEST_PACK_PATH_WALK", 0);
/// }
/// ```
///
/// `use_bitmap_index` is still `-1` here unless `--use-bitmap-index` was given
/// explicitly — `pack.useBitmaps` is not folded in until line 5334 — so the
/// first arm reads the *flag*, not the config. `GIT_TEST_PACK_PATH_WALK` is
/// git's own test hook and is honoured for the same reason the other
/// `GIT_TEST_*` hooks are.
fn resolve_path_walk(st: &State, settings: Option<&crate::repo_settings::RepoSettings>) -> bool {
    if let Some(explicit) = st.path_walk {
        return explicit;
    }
    if st.use_bitmap_index == Some(true) || !st.internal_rev_list {
        return false;
    }
    match settings {
        Some(s) if s.pack_use_path_walk => true,
        // `the_repository->gitdir` is false outside a repository, which is the
        // `None` case here; both fall through to the environment hook.
        _ => std::env::var("GIT_TEST_PACK_PATH_WALK")
            .ok()
            .and_then(|v| crate::optint::maybe_bool(&v))
            .unwrap_or(false),
    }
}

/// `git pack-objects` — argument validation, pre-flight checks, and the empty
/// pack; a pack with entries in it is not ported.
///
/// Returns 0 with git's own output for `-h`; 129 for every malformed invocation,
/// and when neither `--stdout` nor exactly one base name was given; 128 for the
/// value and option conflicts git rejects before it opens the object database.
/// An invocation that survives both packs nothing when nothing named an object,
/// and otherwise bails, naming the substrate that is missing; see the module
/// documentation for the full list.
/// The configuration reads a `pack-objects` child makes before it looks at its command line —
/// `prepare_repo_settings()`, then `repo_config(git_pack_config)` ending in `git_default_config()`
/// — for a caller that packs in-process but whose git runs the child: a value any of them refuses
/// is the child's `fatal:` (with whatever `error:` lines precede it) on stderr. `true` when the
/// child would have died there, leaving its parent to report `error: pack-objects died`.
pub(crate) fn child_config_dies(repo: &gix::Repository) -> bool {
    let settings = match crate::repo_settings::RepoSettings::load(repo) {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("fatal: {message}");
            return true;
        }
    };
    if let Err(rejection) = crate::default_config::validate(repo) {
        let message = rejection.into_fatal();
        if !message.is_empty() {
            eprintln!("fatal: {message}");
        }
        return true;
    }
    let failure = crate::config::config_ulong(repo, "pack.packSizeLimit")
        .err()
        .or_else(|| PackConfig::load(repo, &settings).err())
        .or_else(|| DeltaConfig::from_repo(repo).err());
    match failure {
        Some(message) => {
            eprintln!("fatal: {message}");
            true
        }
        None => false,
    }
}

pub fn pack_objects(args: &[String]) -> Result<ExitCode> {
    // Dispatch includes the verb at index 0. `pack-objects` does take a
    // positional (the base name), so the leading verb must be dropped rather
    // than counted as one.
    let args = match args.first().map(String::as_str) {
        Some("pack-objects") => &args[1..],
        _ => args,
    };

    // `cmd_pack_objects()` reads configuration twice before `parse_options`, and
    // both reads can be fatal ahead of every parse diagnostic — `-h` included.
    // Verified against git 2.55.0 inside a repo: `pack-objects -h` reports the
    // bad value instead of the usage block for each key below. Outside a
    // repository git never gets that far ("not a git repository" wins), which is
    // why both reads are skipped when discovery fails.
    //
    //   1. `prepare_repo_settings(the_repository)` (:5164) — the `feature.*`
    //      macros, `core.packedGit*`, and the four `pack.*` booleans in
    //      [`crate::repo_settings::RepoSettings`].
    //   2. `repo_config(the_repository, git_pack_config, NULL)` (:5173) —
    //      `pack.packSizeLimit` and [`PackConfig`]'s two keys.
    //
    // The order matters: `pack.useSparse=bogus pack.packSizeLimit=bogus` reports
    // the boolean, because settings are prepared first.
    let mut settings = None;
    let pack_size_limit_cfg = match crate::setup::discover() {
        Ok(repo) => {
            let loaded = match crate::repo_settings::RepoSettings::load(&repo) {
                Ok(s) => s,
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            };
            // `git_pack_config()` ends in `git_default_config()`, so every `core.*` / `push.*` /
            // `advice.*` value the default callback refuses dies here, after the settings
            // block. Measured against git 2.56.0: `-c core.quotePath=warn pack-objects
            // --stdout` is fatal, `-h` included.
            if let Err(rejection) = crate::default_config::validate(&repo) {
                return Err(rejection.into_error());
            }
            let limit = match crate::config::config_ulong(&repo, "pack.packSizeLimit") {
                Ok(limit) => limit,
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            };
            match PackConfig::load(&repo, &loaded) {
                Ok(PackConfig { use_bitmap_index_default, allow_pack_reuse }) => {
                    // git carries these to `:5334` (whether an existing
                    // `.bitmap` shortcuts the object count) and `:4708` (how
                    // much of an existing pack is copied verbatim). Neither
                    // reader nor copier exists here, so the resolved values are
                    // dropped rather than pretended into an effect.
                    let _ = (use_bitmap_index_default, allow_pack_reuse);
                }
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
            settings = Some(loaded);
            limit
        }
        Err(_) => None,
    };

    let state = match parse(args) {
        Parsed::Exit(code) => return Ok(code),
        Parsed::Ok(state) => state,
    };

    if let Some(code) = preflight(&state, settings.as_ref()) {
        return Ok(code);
    }

    // git's post-parse `pack_size_limit` resolution, in its own order:
    //
    // ```c
    // if (!pack_to_stdout && !pack_size_limit)
    //     pack_size_limit = pack_size_limit_cfg;
    // if (pack_to_stdout && pack_size_limit)          /* handled in preflight() */
    //     die(_("--max-pack-size cannot be used to build a pack for transfer"));
    // if (pack_size_limit && pack_size_limit < 1024*1024) {
    //     warning(_("minimum pack size limit is 1 MiB"));
    //     pack_size_limit = 1024*1024;
    // }
    // ```
    //
    // The config value therefore never reaches the `--stdout` die (it is only
    // adopted when *not* writing to stdout), and an explicit `--max-pack-size`
    // shadows it entirely. This port writes one pack regardless of the limit (see
    // the module docs), so the sub-1-MiB warning is the whole of its observable
    // effect — the same position `gc` puts its `gc.maxCruftSize` warning in.
    let pack_size_limit = match st_max_pack_size(&state) {
        Some(explicit) => Some(explicit),
        None if !state.stdout => pack_size_limit_cfg,
        None => None,
    };
    if pack_size_limit.is_some_and(|n| n > 0 && n < MIN_PACK_SIZE_LIMIT) {
        eprintln!("warning: minimum pack size limit is 1 MiB");
    }

    execute(&state)
}

/// git's 1 MiB floor for `pack_size_limit`: any smaller non-zero limit warns and
/// is then raised to this.
const MIN_PACK_SIZE_LIMIT: u64 = 1024 * 1024;

/// `--max-pack-size` as an unsigned limit, or `None` when it was absent or zero
/// (git's "unset"). The option is an `OPT_MAGNITUDE`, so a negative value cannot
/// reach here.
fn st_max_pack_size(st: &State) -> Option<u64> {
    st.max_pack_size.filter(|n| *n > 0).and_then(|n| u64::try_from(n).ok())
}

/// Run the command proper: work out the object set, encode it into a pack, and
/// write the pack plus its companion files.
///
/// git reaches the object database only after the checks above, so this is also
/// where "not a git repository" is diagnosed.
fn execute(st: &State) -> Result<ExitCode> {
    let Ok(repo) = crate::setup::discover() else {
        eprintln!("fatal: not a git repository (or any of the parent directories): .git");
        return Ok(ExitCode::from(128));
    };

    // git reads stdin in every mode that has one — an object list, a rev-list
    // argument list under `--revs`, or pack names under `--stdin-packs`.
    let mut stdin = Vec::new();
    std::io::stdin().read_to_end(&mut stdin).ok();

    let mut edges: Vec<ObjectId> = Vec::new();
    let enumeration = match collect_counts(&repo, st, &stdin, &mut edges) {
        Ok(enumeration) => enumeration,
        Err(message) => {
            // `vreportf()` appends its newline unconditionally, so a message
            // that already ends in one — this one echoes the offending line
            // verbatim — leaves a blank line behind. git's output has it.
            eprint!("fatal: {message}\n");
            return Ok(ExitCode::from(128));
        }
    };
    // ```c
    // if (stdin_packs) {
    //         read_stdin_packs(stdin_packs, rev_list_unpacked);
    // } else if (cruft) {
    //         read_cruft_objects();
    // } else if (!use_internal_rev_list) {
    //         read_object_list_from_stdin();
    // } else {
    //         [...] get_object_list(&revs, &rp);
    // }
    // ```
    //
    // (builtin/pack-objects.c:5388-5404.) Only `get_object_list()` calls
    // `load_delta_islands()` (:4955-4956), after the revisions are read and
    // before the traversal reaches the attribute check below, so every other
    // enumeration packs with `island_marks` NULL — islands off.
    let islands = match st.delta_islands && !st.stdin_packs && !st.cruft && st.internal_rev_list_at_stdin() {
        true => Some(load_delta_islands(&repo, st.progress != 0)?),
        false => None,
    };
    // Every enumeration but `--cruft`'s adds entries through a path that calls
    // `no_try_delta()` (builtin/pack-objects.c:1891, 3859, 4179), so the first
    // object added reaches the attribute source; the cruft entries are added
    // without a name and never do.
    let counts: Vec<pack::data::output::Count> = enumeration
        .ids
        .iter()
        .map(|id| pack::data::output::Count {
            id: *id,
            entry_pack_location: pack::data::output::count::PackLocation::NotLookedUp,
        })
        .collect();
    if !st.cruft && !counts.is_empty() {
        if let Some(message) = bad_default_attr_source(&repo) {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    }
    // git reports the object list it just built as `Enumerating objects`, a
    // count with no total because the traversal is what decides the total.
    // `add_object_entry()` calls `display_progress(progress_state, ++nr_seen)`
    // per object (builtin/pack-objects.c:1875) and `stop_progress()` closes it
    // (:5410); with no object shown `last_value` stays `-1` and the phase ends
    // without a line (progress.c:375-376).
    //
    // With edges the preferred bases join the count too, and they are known only
    // once the pack writer has walked the boundary trees, so the meter is drawn
    // there instead.
    enumeration.draw_meters(st.cruft, st.progress != 0 && edges.is_empty());

    // git skips the pack entirely rather than writing an empty one, and says so
    // by writing nothing at all.
    if counts.is_empty() && st.non_empty {
        return Ok(ExitCode::SUCCESS);
    }

    let delta = match DeltaConfig::from_repo(&repo) {
        Ok(cfg) => cfg.apply(st),
        Err(message) => {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    };
    // `write_pack_file()` opens its output with `odb_mkstemp(&tmpname,
    // "pack/tmp_pack_XXXXXX")` *before* it writes the pack header, and hands that
    // temporary to `finish_tmp_packfile()` only at the very end — so a `die()`
    // inside the object loop (`write_no_reuse_object()`'s `unable to read
    // <oid>`) leaves the temporary sitting in `objects/pack`. Observed on git
    // 2.55.0: `pack-objects --quiet .git/objects/pack/loose` fed one unreadable
    // id exits 128 and leaves `objects/pack/tmp_pack_ieF7ve` behind.
    //
    // This port builds the whole pack in memory before it stages any file, so
    // until the temporary is created here the failure left nothing at all — the
    // one difference between the two sides on `maintenance run
    // --task=loose-objects` over a corrupt loose object.
    //
    // The three states that never reach `write_pack_file()` have no temporary,
    // and none of them reaches this line either: an option error (rejected by
    // `preflight`), `--non-empty` with nothing to pack (returned above), and
    // `--stdout`, which writes no file. The name is the one
    // [`temp_artifact_path`] gives the pack below, so the success path renames
    // this very file into place rather than making a second one, and a failure
    // simply leaves it — `die()` unlinks only what git's `tempfile` list owns,
    // and the pack's temporary is registered no earlier than the rename.
    if !st.stdout {
        let pack_dir = repo.git_dir().join("objects").join("pack");
        let _ = std::fs::create_dir_all(&pack_dir);
        let tmp = temp_artifact_path(&pack_dir, "x.pack", 0);
        let _ = std::fs::OpenOptions::new().create(true).write(true).open(tmp);
    }

    // `show_edge()`'s commits, which only `--thin` asks for: their trees become
    // preferred bases, so a delta may name a base the pack does not carry.
    let packed = write_pack(
        &repo,
        &counts,
        compression(&repo, st),
        &delta,
        st.progress != 0,
        // `progress > pack_to_stdout` (builtin/pack-objects.c:1340, 3214): with
        // `--stdout` only `--all-progress` (2) shows `Writing objects`.
        st.progress > 1,
        st.stdout,
        &edges,
        Some(enumeration.seen),
        islands,
        &enumeration.names,
        st.entry_name_hash_version(),
    )?;

    if st.stdout {
        let mut out = std::io::stdout().lock();
        out.write_all(&packed.bytes)?;
        out.flush()?;
        return Ok(ExitCode::SUCCESS);
    }

    // `preflight` has already established that exactly one positional is present
    // whenever `--stdout` is not.
    let base = st.positionals[0].as_str();
    let hex_id = packed.id.to_string();

    let index_version = st
        .index_version
        .or_else(|| {
            repo.config_snapshot()
                .integer("pack.indexVersion")
                .and_then(|v| u64::try_from(v).ok())
        })
        .unwrap_or(2);
    let write_rev = repo
        .config_snapshot()
        .boolean("pack.writeReverseIndex")
        .unwrap_or(true);

    // Sorted by object id: that is the order the `.idx` stores entries in, and
    // the order `.rev` and `.mtimes` index into.
    let mut by_oid = packed.entries.clone();
    by_oid.sort_unstable_by_key(|a| a.id);

    let kind = repo.object_hash();
    // The pack is the `pack` fsync component; everything written beside it is
    // `pack-metadata`, per `core.fsync`'s component list.
    use crate::config::FsyncComponent::{Pack, PackMetadata};
    let mut files = vec![
        (format!("{base}-{hex_id}.pack"), packed.bytes.clone(), Pack),
        (
            format!("{base}-{hex_id}.idx"),
            index_file_with(kind, index_version, st.off32_limit.unwrap_or(DEFAULT_OFF32_LIMIT), &[], &packed.id, &by_oid)?,
            PackMetadata,
        ),
    ];
    if write_rev {
        files.push((
            format!("{base}-{hex_id}.rev"),
            reverse_index_file(kind, &packed.id, &by_oid)?,
            PackMetadata,
        ));
    }
    if st.cruft {
        files.push((
            format!("{base}-{hex_id}.mtimes"),
            super::gc::mtimes_bytes(kind, &enumeration.stamps(&by_oid), packed.id.as_slice())?,
            PackMetadata,
        ));
    }
    if st.writes_bitmap() {
        let mut bitmap = BitmapOptions::from_repo(&repo);
        bitmap.write = true;
        if let Some(bytes) = bitmap_file(&repo, &packed, &bitmap) {
            files.push((format!("{base}-{hex_id}.bitmap"), bytes, PackMetadata));
        }
    }

    let fsync = match crate::config::FsyncPolicy::load(&repo) {
        Ok(policy) => policy,
        Err(message) => {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    };
    // `finish_tmp_packfile()` (pack-write.c) builds every artifact under a
    // temporary name in `objects/pack` and only then renames them into place,
    // pack first. That ordering is observable: a destination directory that does
    // not exist fails at the *pack* rename, after the `.idx`, `.rev` and
    // `.mtimes` temporaries already exist. Only the pack's temporary is
    // registered with git's `tempfile` machinery, so `die()` unlinks that one and
    // leaves `tmp_idx_*` / `tmp_rev_*` / `tmp_mtimes_*` behind in the object
    // store.
    let pack_dir = repo.git_dir().join("objects").join("pack");
    let _ = std::fs::create_dir_all(&pack_dir);
    let mut staged_files: Vec<(std::path::PathBuf, &String, crate::config::FsyncComponent)> =
        Vec::with_capacity(files.len());
    for (path, bytes, component) in &files {
        let tmp = temp_artifact_path(&pack_dir, path, staged_files.len());
        if let Some(code) = write_artifact(&tmp, path.as_str(), &bytes[..], &fsync, *component) {
            return Ok(code);
        }
        staged_files.push((tmp, path, *component));
    }
    for (i, (tmp, path, _)) in staged_files.iter().enumerate() {
        if let Err(err) = std::fs::rename(tmp, path.as_str()) {
            eprintln!("error: unable to write file {path}: {}", errno_text(&err));
            eprintln!("fatal: unable to rename temporary file to '{path}'");
            // Only the temporary being renamed right now is the one git's
            // `tempfile` list owns; the ones still queued behind it stay.
            let _ = std::fs::remove_file(tmp);
            let _ = i;
            return Ok(ExitCode::from(128));
        }
    }

    println!("{hex_id}");
    Ok(ExitCode::SUCCESS)
}

/// The zlib level pack entries are deflated at.
///
/// `--compression=<n>` wins, then `pack.compression`, then `core.compression`,
/// then zlib's own default — git's `git_default_config()` order. Out-of-range
/// command-line values never reach here (`preflight` rejects them), and `-1` is
/// zlib's "use the default"; an out-of-range *config* value is ignored the same
/// way, since git's own reader clamps rather than dies for these two keys.
fn compression(repo: &gix::Repository, st: &State) -> gix::zlib::Compression {
    let configured = || {
        let snapshot = repo.config_snapshot();
        snapshot
            .integer("pack.compression")
            .or_else(|| snapshot.integer("core.compression"))
    };
    let level = match st.compression {
        Some(level) => Some(level),
        None => configured(),
    };
    match level {
        Some(level) if (0..=9).contains(&level) => {
            gix::zlib::Compression::new(level as i32).unwrap_or(gix::zlib::Compression::DEFAULT)
        }
        _ => gix::zlib::Compression::DEFAULT,
    }
}

/// How many threads the delta search will really use, for the line git prints
/// before it starts one: `pack.threads` when set, otherwise one per logical core
/// (git's `online_cpus()`). Kept in step with `delta::search`, which resolves
/// zero the same way.
fn resolved_threads(configured: usize) -> usize {
    match configured {
        0 => std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
        n => n,
    }
}

/// git's end-of-run summary, which `--progress`/`--all-progress` put on stderr
/// and `-q` (or the absence of both, stderr not being a terminal here)
/// suppresses.
///
/// The reuse pair counts the entries [`write_reuse_entry`] copied out of an
/// existing pack; see [`PackSummary::line`].
fn report_progress(progress: bool, summary: &PackSummary) {
    if progress {
        crate::progress::write_stderr(format!("{}\n", summary.line()).as_bytes());
    }
}

/// One entry as it was written into the pack.
#[derive(Clone)]
pub(crate) struct PackedEntry {
    pub(crate) id: ObjectId,
    /// Byte offset of the entry header within the pack.
    pub(crate) offset: u64,
    /// CRC-32 over the entry's bytes in the pack (header plus compressed data),
    /// which is what a v2 `.idx` stores.
    pub(crate) crc32: u32,
    /// The object's own type, which stays the object's type even when the entry
    /// holding it is a delta. A `.bitmap`'s four type bitmaps are built from
    /// this.
    pub(crate) kind: gix::object::Kind,
    /// git's `pack_name_hash()` of the path the object was last seen at, which
    /// is what a `.bitmap`'s hash-cache extension stores.
    pub(crate) name_hash: u32,
}

/// A finished pack held in memory, alongside the per-entry data its `.idx`,
/// `.rev` and `.mtimes` companions need.
pub(crate) struct Packed {
    pub(crate) bytes: Vec<u8>,
    pub(crate) id: ObjectId,
    pub(crate) entries: Vec<PackedEntry>,
}

/// `written` and `written_delta` as `builtin/pack-objects.c:5520-5527` reports
/// them, alongside the entries copied verbatim out of an existing pack.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PackSummary {
    pub(crate) written: usize,
    pub(crate) written_delta: usize,
    /// `reused` and `reused_delta`: entries `write_reuse_object()` copied out of
    /// an existing pack, and the deltas among them (builtin/pack-objects.c:699-720).
    pub(crate) reused: usize,
    pub(crate) reused_delta: usize,
}

impl PackSummary {
    /// The line itself, without a trailing newline — `Total %u (delta %u),
    /// reused %u (delta %u), pack-reused %u (from %u)`. The last pair counts
    /// bitmap pack-reuse (`reuse_packfile_objects`), which this writer never does.
    pub(crate) fn line(&self) -> String {
        format!(
            "Total {} (delta {}), reused {} (delta {}), pack-reused 0 (from 0)",
            self.written, self.written_delta, self.reused, self.reused_delta
        )
    }
}

/// Build a complete packfile from an explicit set of object ids and return its
/// raw bytes (`PACK` header … trailing hash). Used by `send-pack` to produce the
/// pack streamed to a remote's receive-pack. Objects that cannot be read are
/// dropped, matching [`write_pack`]'s own tolerance.
///
/// The repository's `pack.*` delta settings apply, but `OBJ_REF_DELTA` is used
/// rather than `OBJ_OFS_DELTA`, which is what `pack-objects` does when nothing
/// passed `--delta-base-offset`. A receiver that predates offset deltas can
/// still read the result.
pub(crate) fn pack_bytes_for(repo: &gix::Repository, ids: &[ObjectId]) -> Result<Vec<u8>> {
    pack_bytes_with(repo, ids, false)
}

/// [`pack_bytes_for`], with the caller choosing how deltas name their base.
///
/// `git repack` and `git gc` set `allow_ofs_delta` from
/// `repack.useDeltaBaseOffset`, whose default is true; a pack written for a
/// remote leaves it false, which is `pack-objects`' own default.
pub(crate) fn pack_bytes_with(
    repo: &gix::Repository,
    ids: &[ObjectId],
    allow_ofs_delta: bool,
) -> Result<Vec<u8>> {
    let options = WriteOptions {
        allow_ofs_delta,
        ..WriteOptions::default()
    };
    Ok(packed_for(repo, ids, options)?.bytes)
}

/// The pack `upload-pack` serves: `pack-objects --revs --stdout`, with
/// `--progress` unless the client sent `no-progress` and `--delta-base-offset`
/// when it asked for `ofs-delta` (`create_pack_file()`, upload-pack.c:324-335).
///
/// `--progress` is `progress = 1`, which `--stdout` (`pack_to_stdout = 1`) does
/// not exceed, so of the meters only `Enumerating objects` (:5386-5387),
/// `Counting objects` and `Compressing objects` draw, then the `Total …` line
/// (:5429-5436); `Delta compression using up to %d threads` (:3214) and
/// `Writing objects` (:1340) stay silent. All of it goes to
/// [`crate::progress::write_stderr`], which `upload-pack` points at band 2.
pub(crate) fn pack_for_upload(listing: &Listing, allow_ofs_delta: bool, progress: bool) -> Result<Vec<u8>> {
    let Listing { repo, objects: ids, edges } = listing;
    // `start_progress(_("Enumerating objects"), 0)` around `get_object_list()`,
    // whose `add_object_entry()` counts every object shown (:1875), closed by
    // `stop_progress()` (:5410). A fetch that is already up to date shows no
    // object, so `last_value` stays `-1` and nothing is drawn (progress.c:375-376).
    // Under `--thin` the writer draws it, as in [`pack_for_push`].
    if edges.is_empty() {
        let mut enumerating = crate::progress::Meter::unknown("Enumerating objects", progress);
        for _ in 0..ids.len() {
            enumerating.tick();
        }
        enumerating.stop("done");
    }
    let options = WriteOptions {
        allow_ofs_delta,
        progress,
        to_stdout: true,
        enumerated: Some(ids.len()),
        ..WriteOptions::default()
    };
    Ok(packed_for_thin(repo, ids, options, edges)?.bytes)
}

/// The pack `send_pack()` streams to receive-pack: what `pack_objects()`
/// (send-pack.c:61-115) asks `odb_generate_pack()` for, which the files backend
/// turns into `pack-objects --revs --stdout [--thin] [--delta-base-offset]
/// [--all-progress | --quiet]` fed `<want>…`, `--not`, `<have>…` on stdin
/// (odb/source-files.c:825-874).
///
/// `--revs` with an exclusion makes the object set everything the wants reach
/// that the haves do not, and `--thin` adds the walk's edge commits as preferred
/// bases ([`walk_edges`]), so a delta may name a base only the receiver holds.
/// `--all-progress` is `progress = 2`, which `--stdout` does not silence: every
/// meter `write_pack_file()` draws and the closing `Total …` line go to stderr.
pub(crate) fn pack_for_push(listing: &Listing, allow_ofs_delta: bool, progress: bool) -> Result<Vec<u8>> {
    let Listing { repo, objects, edges } = listing;
    // `start_progress(_("Enumerating objects"), 0)` around `get_object_list()`
    // (builtin/pack-objects.c:5386-5387, :5410). Under `--thin` the writer
    // draws it, because the preferred bases it adds are counted as well.
    if edges.is_empty() {
        let mut enumerating = crate::progress::Meter::unknown("Enumerating objects", progress);
        for _ in 0..objects.len() {
            enumerating.tick();
        }
        enumerating.stop("done");
    }
    let options = WriteOptions {
        allow_ofs_delta,
        progress,
        all_progress: progress,
        to_stdout: true,
        enumerated: Some(objects.len()),
        ..WriteOptions::default()
    };
    Ok(packed_for_thin(repo, objects, options, edges)?.bytes)
}

/// What `odb_generate_pack()` asks of `pack-objects --revs --stdout`
/// (odb/source-files.c:797-889), as far as the object list goes.
#[derive(Default)]
pub(crate) struct PackRequest<'a> {
    pub(crate) wants: &'a [ObjectId],
    /// The ids after `--not`.
    pub(crate) haves: &'a [ObjectId],
    /// `--shallow-file ""` and a `--shallow <oid>` line for each, when there are any.
    pub(crate) shallows: &'a [ObjectId],
    /// `--shallow`.
    pub(crate) shallow: bool,
    /// `--filter=<spec>`.
    pub(crate) filter: Option<&'a FilterOptions>,
    /// `--thin`.
    pub(crate) thin: bool,
}

/// What [`list_for_pack`] answers.
pub(crate) struct Listing {
    /// The repository under the request's `--shallow` lines.
    pub(crate) repo: gix::Repository,
    /// `to_pack.objects`, in the order the traversal added them.
    pub(crate) objects: Vec<ObjectId>,
    /// The edge commits `show_edge()` made preferred bases under `--thin`.
    pub(crate) edges: Vec<ObjectId>,
}

/// `get_object_list()` (builtin/pack-objects.c:4905-5000) in the `pack-objects`
/// child `push`, `bundle create` and `upload-pack` run. `Err` is the text of the
/// child's `die()`; the `error:` lines ahead of it are out.
pub(crate) fn list_for_pack(repo: &gix::Repository, request: &PackRequest<'_>) -> Result<Listing, String> {
    use super::revarg::{Answer, Flags, Operands};
    let repo = match request.shallows.is_empty() {
        true => repo.clone(),
        false => repo.with_shallow_commits(request.shallows),
    };
    let sparse = pack_sparse(&repo, None);
    let mut operands = Operands::new(&repo);
    for (ids, not) in [(request.wants, false), (request.haves, true)] {
        for id in ids {
            let flags = Flags { not, cant_be_filename: true, committish: false };
            match operands.revision_arg(&id.to_string(), flags) {
                Err(died) => return Err(died.0),
                Ok(Answer::Unresolved) => return Err(format!("bad revision '{id}'")),
                Ok(Answer::Sound | Answer::Pended(_)) => {}
            }
        }
    }
    let mut objects = traverse_revs(
        &repo,
        &mut operands,
        request.wants,
        &[],
        request.haves,
        sparse,
        None,
        request.filter,
        MissingAction::Error,
        &HashSet::new(),
        None,
    )?;
    dedup(&mut objects);
    let edges = match request.thin {
        true => walk_edges(&repo, request.wants, request.haves, request.shallow),
        false => Vec::new(),
    };
    Ok(Listing { repo, objects, edges })
}

/// `sparse = git_env_bool("GIT_TEST_PACK_SPARSE", -1)`, else `pack.useSparse`
/// (builtin/pack-objects.c:5255-5259), and `--[no-]sparse` parsed after both.
fn pack_sparse(repo: &gix::Repository, option: Option<bool>) -> bool {
    option.unwrap_or_else(|| match std::env::var("GIT_TEST_PACK_SPARSE") {
        Ok(raw) => crate::setup::git_env_bool_value("GIT_TEST_PACK_SPARSE", &raw),
        Err(_) => crate::repo_settings::RepoSettings::load(repo).map_or(true, |s| s.pack_use_sparse),
    })
}

/// What a caller outside this module can steer the pack writer with. Everything
/// left unset comes from the repository's `pack.*` config, as it does for
/// `pack-objects` itself.
#[derive(Debug, Clone, Default)]
pub(crate) struct WriteOptions {
    /// `repack.useDeltaBaseOffset`: emit `OBJ_OFS_DELTA` rather than
    /// `OBJ_REF_DELTA`.
    pub(crate) allow_ofs_delta: bool,
    /// Shadows `pack.window`, as `gc --aggressive` does with
    /// `--window=<gc.aggressiveWindow>`.
    pub(crate) window: Option<usize>,
    /// Shadows `pack.depth`, as `gc --aggressive` does with
    /// `--depth=<gc.aggressiveDepth>`.
    pub(crate) depth: Option<usize>,
    /// Shadows `pack.windowMemory`, as a cruft pack does with
    /// `--window-memory=<repack.cruftWindowMemory>`.
    pub(crate) window_memory: Option<u64>,
    /// Shadows `pack.threads`, as a cruft pack does with
    /// `--threads=<repack.cruftThreads>`.
    pub(crate) threads: Option<usize>,
    /// Report the counting, compressing and writing phases on stderr the way
    /// git's progress meter does. See [`crate::progress`].
    pub(crate) progress: bool,
    /// `progress = 2`: `--all-progress`, or `--all-progress-implied` with
    /// progress on. Only this shows `Writing objects` and the delta thread
    /// count for a pack going to stdout (`progress > pack_to_stdout`,
    /// builtin/pack-objects.c:1340, 3214, 5352-5353).
    pub(crate) all_progress: bool,
    /// The pack is going to stdout, which is when `write_pack_file()` builds its
    /// hashfile with the progress attached (`builtin/pack-objects.c:1350-1363`)
    /// and `Writing objects` closes with the byte count and rate.
    pub(crate) to_stdout: bool,
    /// `--delta-islands`, which `repack` passes from `-i` or
    /// `repack.useDeltaIslands`: load `pack.island` and steer the search and
    /// the write order by it. `ids` must then be the traversal's, in the order
    /// [`traverse_commit_list_topo`] shows them.
    pub(crate) use_delta_islands: bool,
    /// `--no-reuse-delta`, which `repack -f` passes and `gc --aggressive` gets
    /// through the `-f` it pushes onto its `repack` (`builtin/gc.c:920`).
    /// Stated in the negative so `Default` keeps git's default, which is to
    /// reuse.
    pub(crate) no_reuse_delta: bool,
    /// `--no-reuse-object`, which `repack -F` passes: no entry is copied out
    /// of an existing pack byte for byte.
    pub(crate) no_reuse_object: bool,
    /// How many objects the caller's walk showed, when the writer is to draw
    /// `Enumerating objects` itself: a thin pack counts its preferred bases
    /// there too, and only the writer knows them.
    pub(crate) enumerated: Option<usize>,
    /// Where `add_object_entry()`'s `name` arguments come from.
    pub(crate) names: EntryNames,
    /// `--name-hash-version`; 0, like git's unset, is version 1.
    pub(crate) name_hash_version: i64,
}

/// The `name` each object was added to the packing list under, which
/// `create_object_entry()` turns into `entry->hash` and `entry->no_try_delta`
/// (builtin/pack-objects.c:1896-1898).
#[derive(Debug, Clone)]
pub(crate) enum EntryNames {
    /// A revision traversal added the objects: every one carries the path
    /// `show_object()` met it under ([`traversal_paths`]) except `unnamed`,
    /// which came after the walk (`add_objects_in_unpacked_packs()`,
    /// `add_unreachable_loose_objects()`, `add_ref_tag()`) with no path.
    Traversal { unnamed: HashSet<ObjectId> },
    /// The enumeration named them itself; an object missing from the map was
    /// added with a NULL name.
    Listed(std::collections::HashMap<ObjectId, Vec<u8>>),
}

impl Default for EntryNames {
    fn default() -> Self {
        EntryNames::Traversal { unnamed: HashSet::new() }
    }
}

impl EntryNames {
    /// The name of each of `objects`, indexed like it.
    fn resolve(
        &self,
        repo: &gix::Repository,
        objects: &[pack::data::output::delta::Object],
    ) -> Vec<Option<Vec<u8>>> {
        match self {
            EntryNames::Traversal { unnamed } => {
                let ids: Vec<(ObjectId, gix::object::Kind)> = objects.iter().map(|o| (o.id, o.kind)).collect();
                traversal_paths(repo, &ids, unnamed)
            }
            EntryNames::Listed(names) => objects.iter().map(|o| names.get(&o.id).cloned()).collect(),
        }
    }
}

/// `pack_name_hash_fn()` (builtin/pack-objects.c:310-330).
fn name_hash_fn(version: i64) -> fn(&[u8]) -> u32 {
    match version {
        2 => pack::data::output::delta::name_hash_v2,
        _ => pack::data::output::delta::name_hash,
    }
}

/// Build the pack for `ids` and hand back its bytes together with the per-entry
/// offsets and CRCs an `.idx`, `.rev` or `.mtimes` needs.
pub(crate) fn packed_for(
    repo: &gix::Repository,
    ids: &[ObjectId],
    options: WriteOptions,
) -> Result<Packed> {
    packed_for_thin(repo, ids, options, &[])
}

/// [`packed_for`] with the revision walk's edge commits, which is what
/// `pack-objects --thin` is: their trees become preferred bases, so an entry may
/// be a delta on an object the pack itself does not carry. See [`write_pack`].
pub(crate) fn packed_for_thin(
    repo: &gix::Repository,
    ids: &[ObjectId],
    options: WriteOptions,
    boundary: &[ObjectId],
) -> Result<Packed> {
    // `--delta-islands` on the internal rev list: `get_object_list()` loads the
    // islands before its traversal (builtin/pack-objects.c:4955-4956). Every
    // caller asking for islands hands over that traversal's ids, in its
    // order, run under `--topo-order` (:5440-5441).
    let islands = match options.use_delta_islands {
        true => Some(load_delta_islands(repo, options.progress)?),
        false => None,
    };
    prefetch_to_pack(repo, ids)?;
    let counts: Vec<pack::data::output::Count> = ids
        .iter()
        .map(|id| pack::data::output::Count {
            id: *id,
            entry_pack_location: pack::data::output::count::PackLocation::NotLookedUp,
        })
        .collect();
    let mut delta = DeltaConfig::from_repo(repo).unwrap_or_default();
    delta.allow_ofs_delta = options.allow_ofs_delta;
    delta.reuse_delta &= !options.no_reuse_delta;
    delta.reuse_object &= !options.no_reuse_object;
    // `if (!reuse_object) reuse_delta = 0;` (builtin/pack-objects.c:5370-5371).
    delta.reuse_delta &= delta.reuse_object;
    if let Some(window) = options.window {
        delta.search.window = window;
    }
    if let Some(depth) = options.depth {
        delta.search.depth = depth;
    }
    if let Some(limit) = options.window_memory {
        delta.search.window_memory_limit = limit;
    }
    if let Some(threads) = options.threads {
        delta.search.threads = threads;
    }
    write_pack(
        repo,
        &counts,
        compression(repo, &State::default()),
        &delta,
        options.progress,
        options.all_progress,
        options.to_stdout,
        boundary,
        options.enumerated,
        islands,
        &options.names,
        options.name_hash_version,
    )
}

/// git's `prefetch_to_pack()` followed by `promisor_remote_get_direct()`: obtain
/// every object the pack is to contain that this repository does not hold, and
/// die on the ones no promisor remote would supply.
///
/// ```c
/// static void prefetch_to_pack(uint32_t object_index_start) {
///         struct oid_array to_fetch = OID_ARRAY_INIT;
///         uint32_t i;
///
///         for (i = object_index_start; i < to_pack.nr_objects; i++) {
///                 struct object_entry *entry = to_pack.objects + i;
///
///                 if (!odb_read_object_info_extended(the_repository->objects,
///                                                    &entry->idx.oid,
///                                                    NULL,
///                                                    OBJECT_INFO_FOR_PREFETCH))
///                         continue;
///                 oid_array_append(&to_fetch, &entry->idx.oid);
///         }
///         promisor_remote_get_direct(the_repository,
///                                    to_fetch.oid, to_fetch.nr);
///         oid_array_clear(&to_fetch);
/// }
/// ```
///
/// (builtin/pack-objects.c:2234-2252, reached from `get_object_details()` on
/// every `pack-objects` run.) `OBJECT_INFO_FOR_PREFETCH` is
/// `OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK` (odb.h:339), so the
/// survey itself must not fetch — one round trip per object is exactly what the
/// batch exists to avoid. That is the `fetch_if_missing` flag turned off for the
/// survey and back on for the batch, which is the shape `backfill` already uses.
///
/// The batch is `promisor_remote_get_direct()`, and it is *not* gated on
/// `fetch_if_missing`: a caller that asked for these objects by name gets a
/// request even where an incidental read would not. What it does when the
/// request comes back empty is the point:
///
/// ```c
/// for (i = 0; i < remaining_nr; i++) {
///         if (is_promisor_object(repo, &remaining_oids[i]))
///                 die(_("could not fetch %s from promisor remote"),
///                     oid_to_hex(&remaining_oids[i]));
/// }
/// ```
///
/// (promisor-remote.c:320-324.) An object a promisor pack promised and no
/// remote will hand over ends the command, so `upload-pack` serving a partial
/// clone answers a request it cannot satisfy with a failure rather than with a
/// pack that quietly lacks the objects — which is what
/// `git clone --no-local <partial-repo>` gets from stock, and what it used to
/// get from here was a clone missing three blobs and an exit status of 0.
///
/// An object that is merely absent and was never promised is left alone, as it
/// is in git: the pack writer reports that one itself.
fn prefetch_to_pack(repo: &gix::Repository, ids: &[ObjectId]) -> Result<()> {
    // `OBJECT_INFO_SKIP_FETCH_OBJECT` for the survey.
    let restore = gix::odb::store::fetch_if_missing();
    gix::odb::store::set_fetch_if_missing(false);
    let mut missing: Vec<ObjectId> = Vec::new();
    for id in ids {
        if !repo.has_object(id) && !missing.contains(id) {
            missing.push(*id);
        }
    }
    gix::odb::store::set_fetch_if_missing(restore);
    if missing.is_empty() {
        return Ok(());
    }
    // `promisor_remote_get_direct()` reads no flag of its own, so the request is
    // made whatever the survey above was told. `fetch_objects()` is still the
    // one place `GIT_NO_LAZY_FETCH` is consulted, and it is what warns.
    gix::odb::store::set_fetch_if_missing(true);
    repo.objects.store_ref().fetch_from_promisor(&missing);
    gix::odb::store::set_fetch_if_missing(false);
    for id in &missing {
        if repo.has_object(id) {
            continue;
        }
        if super::rev_list::promisor_objects(repo).contains(id) {
            gix::odb::store::set_fetch_if_missing(restore);
            crate::git_fatal!("could not fetch {id} from promisor remote");
        }
    }
    gix::odb::store::set_fetch_if_missing(restore);
    Ok(())
}

/// git's delta-search knobs, resolved the way `cmd_pack_objects` resolves them:
/// `git_pack_config()` first, then the command line, then the post-parse clamps.
#[derive(Debug, Clone, Copy)]
struct DeltaConfig {
    search: pack::data::output::delta::Options,
    /// `--delta-base-offset`: emit `OBJ_OFS_DELTA` instead of `OBJ_REF_DELTA`.
    /// git's `allow_ofs_delta`, which defaults off — `git repack` is what turns
    /// it on, from `repack.useDeltaBaseOffset`.
    allow_ofs_delta: bool,
    /// `--[no-]reuse-delta`: whether an object already stored as a delta in one
    /// of the repository's packs keeps that delta instead of being searched for
    /// a fresh one. git's `reuse_delta`, which defaults on
    /// (`pack-objects.c:209`) and is what `check_object()` acts on.
    reuse_delta: bool,
    /// `--[no-]reuse-object`: whether an entry already in one of the
    /// repository's packs is copied out of it byte for byte instead of being
    /// deflated afresh. git's `reuse_object`, which defaults on
    /// (`pack-objects.c:210`) and is what `write_object()` acts on. It is why a
    /// repack of an already-packed repository ignores the compression level:
    /// nothing is compressed, the stored bytes are copied.
    reuse_object: bool,
}

impl Default for DeltaConfig {
    fn default() -> Self {
        DeltaConfig {
            search: pack::data::output::delta::Options::default(),
            allow_ofs_delta: false,
            reuse_delta: true,
            reuse_object: true,
        }
    }
}

/// [`DeltaConfig::from_repo`]'s refusal, for a caller that packs in-process
/// where git's `pack-objects` child would have read `pack.window`, `pack.depth`,
/// `pack.windowMemory`, `pack.deltaCacheSize`, `pack.deltaCacheLimit` and
/// `pack.threads` (builtin/pack-objects.c:3694-3758) and died on one it cannot
/// parse: `repack -a -d` and `gc` under `-c pack.deltaCacheSize=abc`.
pub(crate) fn delta_config_refusal(repo: &gix::Repository) -> Option<String> {
    DeltaConfig::from_repo(repo).err()
}

impl DeltaConfig {
    /// The `pack.*` half, as `git_pack_config()` reads it. `Err` carries the
    /// `fatal:` line git dies with for a value it cannot read.
    fn from_repo(repo: &gix::Repository) -> Result<Self, String> {
        let mut cfg = DeltaConfig::default();
        let search = &mut cfg.search;
        if let Some(v) = crate::config::config_int(repo, "pack.window")? {
            search.window = usize::try_from(v).unwrap_or(0);
        }
        if let Some(v) = crate::config::config_int(repo, "pack.depth")? {
            search.depth = usize::try_from(v).unwrap_or(0);
        }
        if let Some(v) = crate::config::config_ulong(repo, "pack.windowMemory")? {
            search.window_memory_limit = v;
        }
        if let Some(v) = crate::config::config_int(repo, "pack.deltaCacheSize")? {
            search.max_delta_cache_size = u64::try_from(v).unwrap_or(0);
        }
        if let Some(v) = crate::config::config_int(repo, "pack.deltaCacheLimit")? {
            search.cache_max_small_delta_size = u64::try_from(v).unwrap_or(0);
        }
        if let Some(v) = crate::config::config_int(repo, "pack.threads")? {
            if v < 0 {
                return Err(format!("invalid number of threads specified ({v})"));
            }
            search.threads = v as usize;
        }
        Ok(cfg)
    }

    /// Apply the command line over the config, then git's post-parse clamps from
    /// `cmd_pack_objects`: a negative `--window`/`--depth` means "off", and a
    /// depth or delta-cache limit beyond what git's bit-fields can hold is
    /// lowered with a warning.
    fn apply(mut self, st: &State) -> Self {
        if let Some(v) = st.window {
            self.search.window = usize::try_from(v).unwrap_or(0);
        }
        if let Some(v) = st.depth {
            self.search.depth = usize::try_from(v).unwrap_or(0);
        }
        if let Some(v) = st.window_memory {
            self.search.window_memory_limit = v;
        }
        if let Some(v) = st.threads {
            self.search.threads = usize::try_from(v).unwrap_or(0);
        }
        if let Some(v) = st.delta_base_offset {
            self.allow_ofs_delta = v;
        }
        if let Some(v) = st.reuse_object {
            self.reuse_object = v;
        }
        if let Some(v) = st.reuse_delta {
            self.reuse_delta = v;
        }
        // `if (!reuse_object) reuse_delta = 0;` (builtin/pack-objects.c:5370-5371),
        // after parse-options: `--no-reuse-object` takes delta reuse with it
        // whatever `--reuse-delta` said.
        self.reuse_delta &= self.reuse_object;

        // `depth >= 1 << OE_DEPTH_BITS` and `cache_max_small_delta_size >= 1 <<
        // OE_Z_DELTA_BITS`, with git's own wording.
        const MAX_DEPTH: usize = (1 << 12) - 1;
        const MAX_CACHE_LIMIT: u64 = (1 << 20) - 1;
        if self.search.depth > MAX_DEPTH {
            eprintln!(
                "warning: delta chain depth {} is too deep, forcing {MAX_DEPTH}",
                self.search.depth
            );
            self.search.depth = MAX_DEPTH;
        }
        if self.search.cache_max_small_delta_size > MAX_CACHE_LIMIT {
            eprintln!("warning: pack.deltaCacheLimit is too high, forcing {MAX_CACHE_LIMIT}");
            self.search.cache_max_small_delta_size = MAX_CACHE_LIMIT;
        }
        self
    }
}

/// Encode `counts` into a version-2 pack, delta-compressing it first.
///
/// Three phases, matching git's: resolve every object's type and size, run the
/// sliding-window delta search over them, then serialise. The write order is the
/// order `counts` arrives in, except that a delta's base is always emitted
/// first — which is what makes an `OBJ_OFS_DELTA`'s backwards distance
/// representable and what git's `write_one()` recursion guarantees too.
///
/// `boundary` is `show_edge()`'s commits — the edge of the revision walk that
/// produced `counts`, i.e. what the receiver already has. Passing them makes the
/// result a *thin* pack: their trees join the delta window as preferred bases
/// and are dropped before the write, so an entry may name a base the pack does
/// not carry. An empty slice is `pack-objects` without `--thin`, which asks for
/// no edges at all and so has no preferred base to find.
fn write_pack(
    repo: &gix::Repository,
    counts: &[pack::data::output::Count],
    level: gix::zlib::Compression,
    delta: &DeltaConfig,
    progress: bool,
    all_progress: bool,
    to_stdout: bool,
    boundary: &[ObjectId],
    enumerated: Option<usize>,
    islands: Option<IslandMarks>,
    names: &EntryNames,
    name_hash_version: i64,
) -> Result<Packed> {
    use crate::progress::Meter;
    use pack::data::output::delta;

    // `cmd_pack_objects()` opens with `disable_replace_refs()`, and it has to:
    // the packer writes each object *under its own name*, so reading it through
    // `refs/replace/<oid>` would store the replacement's bytes at the original's
    // id and produce a pack whose entries do not hash to their names. Stock git
    // reads such a pack back as `packed <oid> from <pack> is corrupt`, which is
    // exactly what `gc` on a repository with a `refs/replace/*` entry used to
    // leave behind here.
    //
    // The handle carries the flag, so a clone of the repository with it set is
    // the whole of the substitution — no caller has to remember to pass an
    // unreplaced repository in.
    let repo = &{
        let mut plain = repo.clone();
        plain.objects.ignore_replacements = true;
        plain
    };

    // Entries are encoded before the header is written, because the header
    // carries the entry *count*, which is known only once every object in the
    // set has been shown to be readable.
    const HEADER_LEN: u64 = 12;

    // Phase 1: types and sizes, from the object headers alone.
    //
    // This is the pass git reports as `Counting objects`: one step per object in
    // the set the traversal handed over. An object whose header cannot be read is
    // fatal — git's `check_object()` tolerates it (recording `OBJ_BAD` so that a
    // missing *preferred base* can be ignored), but the entry stays in the pack
    // list and `write_no_reuse_object()` dies `unable to read <oid>` when the
    // write reaches it. Raising it here rather than at the write is a step
    // earlier than git; stdout is empty and the exit code 128 either way, since
    // git's pack bytes are still sitting in the hashfile buffer when it dies.
    // A thin pack adds its preferred bases to the list before `get_object_details()`
    // counts it, so the meter waits for [`interleave_preferred_bases`] there.
    let mut objects: Vec<delta::Object> = Vec::with_capacity(counts.len());
    for count in counts {
        use gix::odb::HeaderExt;
        let (kind, size) = match repo.objects.header(count.id) {
            Ok(header) => (header.kind(), header.size()),
            // ```c
            // static const struct inmemory_object empty_tree = {
            //         .type = OBJ_TREE,
            //         .buf = "",
            // };
            // if (oid->algo && oideq(oid, hash_algos[oid->algo].empty_tree))
            //         return &empty_tree;
            // ```
            //
            // (odb/source-inmemory.c:18-31, in `find_cached_object()`.) git's object database
            // answers for the empty tree whether or not it was ever written, so
            // `pack-objects <empty tree>` packs it out of nothing. gitoxide has no such
            // cached object, so it is supplied here.
            Err(_) if count.id == ObjectId::empty_tree(repo.object_hash()) => {
                (gix::object::Kind::Tree, 0)
            }
            Err(_) => crate::git_fatal!("unable to read {}", count.id),
        };
        objects.push(delta::Object {
            id: count.id,
            kind,
            size,
            name_hash: 0,
            preferred_base: false,
        });
    }
    let hash_of = name_hash_fn(name_hash_version);
    let mut names = names.resolve(repo, &objects);
    let pbase_entries =
        interleave_preferred_bases(repo, boundary, delta.search.window, hash_of, &mut objects, &mut names);
    if !boundary.is_empty() {
        // `add_object_entry()` ticks `Enumerating objects` before `have_duplicate_entry()`
        // (builtin/pack-objects.c:1875-1884), so each preferred base
        // `add_pbase_object()` offers is counted, a repeat included; `Counting objects`
        // is `to_pack.nr_objects`, the preferred bases among them (:2627-2629).
        if let Some(shown) = enumerated {
            let mut enumerating = Meter::unknown("Enumerating objects", progress);
            for _ in 0..shown + pbase_entries {
                enumerating.tick();
            }
            enumerating.stop("done");
        }
    }
    // `prepare_pack()` resolves the tree islands before `get_object_details()`
    // counts anything (builtin/pack-objects.c:3638-3641), and the marks the
    // traversal's `show_commit()` propagates (:4419-4420) are in place before
    // that. Neither needs more than the types, so both run here, ahead of the
    // `Counting objects` meter.
    let islands_state = match islands {
        Some(mut state) => {
            for object in &objects {
                if object.kind == gix::object::Kind::Commit && !object.preferred_base {
                    state.propagate_island_marks(repo, object.id);
                }
            }
            let depths = island_tree_depths(repo, &objects);
            state.resolve_tree_islands(repo, progress, &objects, &depths)?;
            Some(state)
        }
        None => None,
    };
    // `get_object_details()` ticks `display_progress(progress_state, i + 1)` per
    // entry and closes with `stop_progress()` (builtin/pack-objects.c:2627-2629),
    // which draws nothing for an empty list (progress.c:375-376). The headers
    // were all read above; the meter is drawn once the island pass git runs
    // first is done. A thin pack's count includes its preferred bases.
    let mut counting = Meter::counted("Counting objects", objects.len(), progress);
    for _ in 0..objects.len() {
        counting.tick();
    }
    counting.stop("done");
    // `create_object_entry(oid, type, pack_name_hash_fn(name), ...)`. A
    // preferred base already carries the hash `add_preferred_base_object()` gave
    // it, and `have_duplicate_entry()` returns before a later mention could
    // revise that: a boundary root tree keeps the zero of its NULL name.
    for (object, name) in objects.iter_mut().zip(&names) {
        if !object.preferred_base {
            object.name_hash = name.as_deref().map_or(0, hash_of);
        }
    }
    let no_try_delta = no_try_delta(repo, &names);

    // Phase 2: the delta search, steered by `pack.island` when asked. git
    // announces the thread count first, then reports the search itself as
    // `Compressing objects`. The search parallelises internally and reports
    // nothing until it returns, so the meter goes from nothing to complete in one
    // step — the line git leaves on screen either way.
    //
    // Both lines are skipped when no delta can be attempted at all, which is
    // `prepare_pack()`'s gate (builtin/pack-objects.c:3633-3667): a zero window
    // or depth returns early, and the search runs only for `nr_deltas && n > 1`.
    let islands = islands_state
        .as_ref()
        .map_or_else(delta::Islands::default, |state| state.for_objects(&objects));
    // `check_object()` runs before the search, because what it settles is also
    // what the search must leave alone: an object that keeps a delta from an
    // existing pack is not a search candidate at all. The same pass records how
    // every object is already stored, which is what `write_object()` consults to
    // decide whether the entry can be copied out byte for byte.
    let (packs, in_pack) = in_pack_table(repo, &objects);
    let mut reused = if delta.reuse_delta {
        reused_delta_bases(&objects, &in_pack, &islands)
    } else {
        vec![None; objects.len()]
    };
    // `break_delta_chains()` is the second pass of `get_object_details()`: the
    // reused chains are the only ones that exist yet, and nothing bounded their
    // length, so this is where `--depth` gets applied to them.
    break_delta_chains(&mut reused, delta.search.depth as u32);
    // `should_attempt_deltas()`: an object that kept a delta is not a candidate,
    // and neither is one whose path has the `delta` attribute unset or one over
    // `core.bigFileThreshold`, for which `get_object_details()` sets
    // `entry->no_try_delta`. The size floor of 50 bytes is the search's own.
    let threshold = super::fsck::big_file_threshold(repo);
    let already_deltified: Vec<bool> = objects
        .iter()
        .zip(&reused)
        .zip(&no_try_delta)
        .map(|((object, reused), no_try_delta)| reused.is_some() || *no_try_delta || object.size > threshold)
        .collect();
    // A preferred base is never written, so it is in neither of git's two
    // remaining totals: `Compressing objects` counts `nr_deltas` and `Writing
    // objects` counts `nr_result`, and `create_object_entry()` bumps neither for
    // an excluded entry.
    let to_write = objects.iter().filter(|object| !object.preferred_base).count();
    // `prepare_pack()` gathers what `should_attempt_deltas()` admits — not
    // already a delta, not `no_try_delta`, at least 50 bytes (builtin/
    // pack-objects.c:3376-3404) — as `n`, and counts the ones that will be
    // written as `nr_deltas`, the total `Compressing objects` reports.
    let candidates: Vec<&delta::Object> = objects
        .iter()
        .zip(&already_deltified)
        .filter(|(object, deltified)| !**deltified && object.size >= 50)
        .map(|(object, _)| object)
        .collect();
    let nr_deltas = candidates.iter().filter(|object| !object.preferred_base).count();
    let compressing_progress = progress
        && delta.search.window > 0
        && delta.search.depth > 0
        && nr_deltas > 0
        && candidates.len() > 1;
    // `ll_find_deltas()` announces threads only on its threaded path
    // (builtin/pack-objects.c:3209-3216); one thread searches silently.
    let threads = resolved_threads(delta.search.threads);
    // `progress > pack_to_stdout` (builtin/pack-objects.c:3214): a pack going to
    // stdout names its threads only under `progress = 2`.
    let writing_progress = progress && (all_progress || !to_stdout);
    if compressing_progress && writing_progress && threads > 1 {
        crate::progress::write_stderr(
            format!("Delta compression using up to {threads} threads\n").as_bytes(),
        );
    }
    let mut compressing =
        Meter::counted("Compressing objects", nr_deltas, compressing_progress);
    // The rest of what `check_object()` left the search: `IN_PACK(entry)` and
    // `entry->in_pack_type` per object, and the height of the reused chain
    // standing on each of them.
    let stored: Vec<Option<delta::InPack>> = in_pack
        .iter()
        .map(|stored| {
            stored.map(|stored| delta::InPack {
                pack: stored.pack,
                stored_delta: stored.stored_delta,
            })
        })
        .collect();
    let child_height = reused_child_heights(&reused);
    let reuse = delta::Reuse {
        enabled: delta.reuse_delta,
        already_deltified: &already_deltified,
        in_pack: &stored,
        child_height: &child_height,
    };
    let mut deltas = delta::find_deltas(
        &objects,
        &islands,
        &delta.search,
        &reuse,
        || repo.clone(),
        |repo, id| {
            let mut buf = Vec::new();
            repo.objects.find(id, &mut buf).ok().map(|(object, _)| object.data.to_owned())
        },
    );
    // The reused pairs join the result the search left a hole for. `data: None`
    // leaves the bytes to [`write_entry`], which copies the stored entry out
    // verbatim — `write_reuse_object()` — or, when the pack split made the base
    // unusable, recomputes the delta through `get_delta()`.
    for at in 0..reused.len() {
        let Some(entry) = reused[at] else { continue };
        deltas[at] = Some(delta::Delta {
            base: entry.base,
            size: entry.size,
            depth: reused_depth(&reused, &deltas, at),
            data: None,
        });
    }
    // `find_deltas()` calls `display_progress(progress_state, *processed)` once
    // per candidate it finishes; the search here returns them all at once, so
    // they are counted off afterwards and the meter redraws at the same steps.
    for _ in 0..nr_deltas {
        compressing.tick();
    }
    // `stop_progress(&progress_state)` (builtin/pack-objects.c:3664).
    compressing.stop("done");

    // Phase 3: serialise, base before delta. `write_entry` recurses into an
    // object's base first.
    let kept_delta: Vec<bool> = reused.iter().map(Option::is_some).collect();
    // `compute_pack_layers()` runs inside `compute_write_order()`
    // (builtin/pack-objects.c:1024-1027) and is the islands' last use.
    let layers = islands_state.as_ref().and_then(|state| state.compute_pack_layers(&objects));
    let write_order = compute_write_order(&objects, &deltas, &kept_delta, &tag_tips(repo), layers.as_deref());
    // `if (progress > pack_to_stdout)` (builtin/pack-objects.c:1340).
    let mut writing = Meter::counted("Writing objects", to_write, writing_progress);
    let mut body: Vec<u8> = Vec::new();
    let mut entries: Vec<PackedEntry> = Vec::with_capacity(objects.len());
    let mut offsets: Vec<Option<u64>> = vec![None; objects.len()];
    let mut summary = PackSummary::default();
    let from_reuse: Vec<bool> = reused.iter().map(Option::is_some).collect();
    let reuse = Reuse {
        enabled: delta.reuse_object,
        packs: &packs,
        in_pack: &in_pack,
        from_reuse: &from_reuse,
    };
    for at in write_order {
        if objects[at].preferred_base {
            continue;
        }
        write_entry(
            repo,
            at,
            &objects,
            &deltas,
            delta.allow_ofs_delta,
            level,
            &reuse,
            &mut body,
            &mut offsets,
            &mut entries,
            &mut summary,
        )?;
        // `display_progress(progress_state, written)`, which the bases that
        // went ahead of their delta have moved on as well (:1391).
        writing.set(entries.len());
    }
    if to_stdout {
        // `stop_progress()` runs after `finalize_hashfile()`, so the total the
        // hashfile last reported is the whole pack: header, entries and trailer.
        let kind = repo.object_hash();
        writing.done_with_throughput(HEADER_LEN + body.len() as u64 + kind.len_in_bytes() as u64);
    } else {
        // `display_progress(progress_state, written)` after each `write_one()`
        // and `stop_progress()` once the pack is closed (builtin/pack-objects.c:1388,
        // 1506): an empty pack never displayed, so it has no closing line.
        writing.stop("done");
    }
    // git's closing summary belongs to the pack write itself, so every caller —
    // `pack-objects` either way it emits, `repack` and `gc` — reports it.
    summary.written = entries.len();
    report_progress(progress, &summary);

    let kind = repo.object_hash();
    let mut bytes = Vec::with_capacity(HEADER_LEN as usize + body.len() + kind.len_in_bytes());
    bytes.extend_from_slice(b"PACK");
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    bytes.append(&mut body);

    let mut hasher = gix::hash::hasher(kind);
    hasher.update(&bytes[..]);
    let id = hasher.try_finalize()?;
    bytes.extend_from_slice(id.as_slice());
    Ok(Packed {
        bytes,
        id,
        entries,
    })
}

/// git's `check_object()`: how each object in the set is *already* stored.
///
/// git reads an object's existing representation before deciding anything else.
/// When the odb resolved it out of a pack, `check_object()` records the pack,
/// the entry offset, the header length and the stored type — everything
/// `write_object()` needs to decide whether the entry can be copied out
/// verbatim, and everything `write_reuse_object()` needs to do the copying.
///
/// Only the *first* index that holds an object is consulted, because that is the
/// one the odb resolves it from and therefore git's `IN_PACK(entry)`. A
/// multi-pack-index is asked before any single pack index, and a pack it covers
/// is not asked again, which is `find_pack_entry()`'s order:
///
/// ```c
/// for (m = r->objects->multi_pack_index; m; m = m->next) {
///         if (fill_midx_entry(r, oid, e, m))
///                 return 1;
/// }
/// list_for_each(pos, &r->objects->packed_git_mru) {
///         struct packed_git *p = list_entry(pos, struct packed_git, mru);
///         if (!p->multi_pack_index && fill_pack_entry(oid, e, p)) {
/// ```
///
/// (packfile.c, `find_pack_entry()`.) Without it a repository that has had
/// `multi-pack-index write` run over it — which `git maintenance` does on its
/// own — reports no object as packed at all, and every delta it already holds
/// is searched for again from scratch.
fn in_pack_table(
    repo: &gix::Repository,
    objects: &[pack::data::output::delta::Object],
) -> (Vec<pack::data::File>, Vec<Option<InPack>>) {
    use gix::odb::store::structure::Record;

    let mut packs: Vec<pack::data::File> = Vec::new();
    let mut out: Vec<Option<InPack>> = vec![None; objects.len()];
    let at: std::collections::HashMap<ObjectId, usize> = objects.iter().enumerate().map(|(i, o)| (o.id, i)).collect();
    // Which objects some earlier index already answered for, so a second copy in
    // a later pack cannot override the representation the odb actually reads.
    let mut decided = vec![false; objects.len()];
    let Ok(records) = repo.objects.store_ref().structure() else {
        return (packs, out);
    };
    let hash = repo.object_hash();

    // The multi-index round first, and the pack index paths it covers, so that
    // the second round can skip them the way git skips a `p->multi_pack_index`.
    let mut covered: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
    for record in &records {
        let Record::MultiIndex { path, .. } = record else { continue };
        let Ok(midx) = pack::multi_index::File::at(path, None) else { continue };
        let Some(dir) = path.parent() else { continue };
        // `m->packs[pack_int_id]`: the multi-index names each pack it covers by
        // its index file, and every object it answers for names one of them.
        let opened: Vec<Option<OpenedPack>> = midx
            .index_names()
            .iter()
            .map(|name| {
                let path = dir.join(name);
                covered.insert(path.clone());
                open_pack(&path, hash, &mut packs)
            })
            .collect();
        for entry in midx.iter() {
            let Some(&target) = at.get(&entry.oid) else { continue };
            if decided[target] {
                continue;
            }
            let Some(Some(opened)) = opened.get(entry.pack_index as usize) else { continue };
            decided[target] = true;
            out[target] = stored_as(&packs[opened.pack], opened, entry.pack_offset);
        }
    }

    for record in &records {
        let Record::Index { path, .. } = record else { continue };
        if covered.contains(path) {
            continue;
        }
        let Ok(idx) = pack::index::File::at(path, hash) else { continue };
        let Some(opened) = open_pack(path, hash, &mut packs) else { continue };
        for entry in idx.iter() {
            let Some(&target) = at.get(&entry.oid) else { continue };
            if decided[target] {
                continue;
            }
            decided[target] = true;
            out[target] = stored_as(&packs[opened.pack], &opened, entry.pack_offset);
        }
    }
    (packs, out)
}

/// One existing pack, opened once for [`in_pack_table`].
struct OpenedPack {
    /// Its position in the table [`in_pack_table`] returns.
    pack: usize,
    /// Every entry's offset with the object it holds, ascending: git's
    /// `pack_pos_to_offset()` and `nth_packed_object_id()` tables, which an
    /// `OBJ_OFS_DELTA`'s backwards distance needs to name a base and which say
    /// where an entry's stored bytes end.
    by_offset: Vec<(u64, ObjectId)>,
    /// Where the last entry ends: the start of the pack trailer.
    pack_end: u64,
}

/// Open the pack belonging to `index_path` and build its offset table, adding
/// the pack to `packs`. `None` for a pack that cannot be read, which leaves its
/// objects to be searched as though they were loose.
fn open_pack(index_path: &std::path::Path, hash: gix::hash::Kind, packs: &mut Vec<pack::data::File>) -> Option<OpenedPack> {
    let idx = pack::index::File::at(index_path, hash).ok()?;
    let data = pack::data::File::at(index_path.with_extension("pack"), hash).ok()?;
    let mut by_offset: Vec<(u64, ObjectId)> = idx.iter().map(|e| (e.pack_offset, e.oid)).collect();
    by_offset.sort_unstable_by_key(|(offset, _)| *offset);
    let pack_end = data.pack_end() as u64;
    let pack = packs.len();
    packs.push(data);
    Some(OpenedPack {
        pack,
        by_offset,
        pack_end,
    })
}

/// `check_object()`'s reading of one entry's header: what it is stored as, where
/// its deflated bytes are, and which object it deltifies against.
fn stored_as(data: &pack::data::File, opened: &OpenedPack, offset: u64) -> Option<InPack> {
    let pos_of = |offset: u64| opened.by_offset.binary_search_by_key(&offset, |(o, _)| *o).ok();
    let packed = data.entry(offset).ok()?;
    let pos = pos_of(offset)?;
    let ends_at = match opened.by_offset.get(pos + 1) {
        Some((offset, _)) => *offset,
        None => opened.pack_end,
    };
    let base_id = match packed.header {
        pack::data::entry::Header::OfsDelta { base_distance } => offset
            .checked_sub(base_distance)
            .and_then(|offset| pos_of(offset).map(|i| opened.by_offset[i].1)),
        pack::data::entry::Header::RefDelta { base_id } => Some(base_id),
        _ => None,
    };
    Some(InPack {
        pack: opened.pack,
        data_offset: packed.data_offset,
        data_len: ends_at.saturating_sub(packed.data_offset),
        stored_delta: base_id.is_some(),
        entry_size: packed.decompressed_size,
        base_id,
    })
}

/// git's `check_object()` delta reuse: for each position in `objects`, the
/// position of the base it should keep deltifying against, or `None` when it has
/// no delta to reuse and must be searched for one.
///
/// When the stored entry is an `OBJ_OFS_DELTA` or `OBJ_REF_DELTA`, its base is
/// resolved to an object id and handed to `can_reuse_delta()`, which keeps the
/// pair when the base is itself in the set being packed. The delta then survives
/// the repack untouched — which is why a clone of a packed repository reproduces
/// the source pack's delta bases rather than whatever a fresh window scan
/// happens to prefer, and why a pack written without this differs from git's.
///
/// An object stored whole, or stored as a delta on a base that is not being
/// packed, gets `None` and goes to the search.
fn reused_delta_bases(
    objects: &[pack::data::output::delta::Object],
    in_pack: &[Option<InPack>],
    islands: &pack::data::output::delta::Islands,
) -> Vec<Option<ReusedDelta>> {
    let mut out: Vec<Option<ReusedDelta>> = vec![None; objects.len()];
    let at: std::collections::HashMap<ObjectId, usize> = objects.iter().enumerate().map(|(i, o)| (o.id, i)).collect();
    for (target, stored) in in_pack.iter().enumerate() {
        let Some(stored) = stored else { continue };
        // `if (reuse_delta && !entry->preferred_base)` guards both delta arms of
        // `check_object()` (builtin/pack-objects.c:2304, :2336): a preferred base
        // is never written, so its stored delta is not reused and it stays a
        // whole candidate in the window the search slides over.
        if objects[target].preferred_base {
            continue;
        }
        // `can_reuse_delta()`: the base has to be in the packing list — sent, or a
        // preferred base under `--thin` — and islands must allow the pair. git's
        // second arm, a base a reachability bitmap says the receiver has
        // (:2223-2230), needs the bitmap walk this port does not do.
        let Some(base) = stored.base_id.and_then(|id| at.get(&id).copied()) else { continue };
        if base == target || !islands.in_same_island(target, base) {
            continue;
        }
        out[target] = Some(ReusedDelta {
            base,
            // `SET_DELTA_SIZE(entry, in_pack_size)`: a delta entry's header size
            // is the length of its instruction stream.
            size: stored.entry_size,
        });
    }
    out
}

/// How an object is stored in one of the repository's existing packs — git's
/// `IN_PACK(entry)` and the four `entry->in_pack_*` fields beside it.
#[derive(Debug, Clone, Copy)]
struct InPack {
    /// Which pack, as an index into the table [`in_pack_table`] returns.
    pack: usize,
    /// `entry->in_pack_offset + entry->in_pack_header_size`: where the deflated
    /// bytes start, past the header *and* past any delta base reference.
    data_offset: u64,
    /// `pack_pos_to_offset(p, pos + 1) - offset - in_pack_header_size`: the
    /// deflated bytes, bounded by the next entry or by the pack trailer.
    data_len: u64,
    /// `entry->in_pack_type` is a delta type.
    stored_delta: bool,
    /// The size the stored header encodes: the object's size, or for a delta the
    /// length of its instruction stream.
    entry_size: u64,
    /// The id the stored entry deltifies against, when it is a delta.
    base_id: Option<ObjectId>,
}

/// git's `break_delta_chains()` (builtin/pack-objects.c:2489), run over the
/// reused deltas — the only ones that exist when `get_object_details()` calls it.
///
/// A chain kept from an existing pack can be longer than `--depth` allows, so it
/// is snipped into pieces that are not:
///
/// ```c
/// cur->depth = (total_depth--) % (depth + 1);
/// if (!cur->depth)
///         drop_reused_delta(cur);
/// ```
///
/// The first pass walks to the bottom of the chain, memoizing what it has seen so
/// a shared tail is measured once, and cuts any cycle it finds before it can
/// loop. The second pass walks back up assigning the final depths, dropping every
/// entry whose depth comes out zero — which is what makes the cut.
fn break_delta_chains(reused: &mut [Option<ReusedDelta>], depth: u32) {
    #[derive(Clone, Copy, PartialEq)]
    enum Dfs {
        None,
        Active,
        Done,
    }
    let mut state = vec![Dfs::None; reused.len()];
    let mut depths = vec![0u32; reused.len()];

    for entry in 0..reused.len() {
        // ```c
        // for (cur = entry, total_depth = 0; cur; cur = DELTA(cur), total_depth++)
        // ```
        let mut total_depth = 0u32;
        let mut cursor = entry;
        loop {
            if state[cursor] == Dfs::Done {
                // Seen before and known acyclic; its measured depth completes ours.
                total_depth += depths[cursor];
                break;
            }
            let Some(entry) = reused[cursor] else {
                state[cursor] = Dfs::Done;
                break;
            };
            state[cursor] = Dfs::Active;
            if state[entry.base] == Dfs::Active {
                // `drop_reused_delta(cur)` — cutting here rather than further up
                // is what keeps `total_depth` honest for the entries above.
                reused[cursor] = None;
                depths[cursor] = 0;
                state[cursor] = Dfs::Done;
                break;
            }
            cursor = entry.base;
            total_depth += 1;
        }

        let mut cursor = entry;
        loop {
            let next = reused[cursor].map(|entry| entry.base);
            if state[cursor] == Dfs::Done {
                break;
            }
            depths[cursor] = total_depth % (depth + 1);
            total_depth = total_depth.saturating_sub(1);
            if depths[cursor] == 0 {
                reused[cursor] = None;
            }
            state[cursor] = Dfs::Done;
            match next {
                Some(next) => cursor = next,
                None => break,
            }
        }
    }
}

/// git's `check_delta_limit(entry, 0)` (builtin/pack-objects.c:2945) for every
/// object at once: how tall the tree of reused deltas resting on it is.
///
/// ```c
/// static unsigned int check_delta_limit(struct object_entry *me, unsigned int n)
/// {
///         struct object_entry *child = DELTA_CHILD(me);
///         unsigned int m = n;
///         while (child) {
///                 const unsigned int c = check_delta_limit(child, n + 1);
///                 if (m < c)
///                         m = c;
///                 child = DELTA_SIBLING(child);
///         }
///         return m;
/// }
/// ```
///
/// The child links exist only for deltas `check_object()` reused — the ones
/// `break_delta_chains()` has just finished pruning — because the search sets an
/// entry's base without ever linking it as a child, and
/// `compute_write_order()` rebuilds the network from scratch afterwards. So the
/// whole table is settled here, once, before the search reads it.
///
/// Each entry has at most one base, so the links form a forest: measuring every
/// node's distance to its root orders the nodes so that a child is always seen
/// before its parent, and one pass upwards then carries the heights.
fn reused_child_heights(reused: &[Option<ReusedDelta>]) -> Vec<usize> {
    let mut height = vec![0usize; reused.len()];
    let mut distance = vec![0usize; reused.len()];
    for at in 0..reused.len() {
        // Bounded by the chain length rather than trusted to terminate, for the
        // same reason [`reused_depth`] is: a corrupt pack must not hang us.
        let mut cursor = at;
        let mut steps = 0usize;
        while let Some(entry) = reused[cursor] {
            steps += 1;
            if steps > reused.len() {
                break;
            }
            cursor = entry.base;
        }
        distance[at] = steps;
    }
    let mut order: Vec<usize> = (0..reused.len()).collect();
    order.sort_unstable_by(|&a, &b| distance[b].cmp(&distance[a]));
    for at in order {
        let Some(entry) = reused[at] else { continue };
        height[entry.base] = height[entry.base].max(height[at] + 1);
    }
    height
}

/// How long the delta chain ending at `at` is, counting `at` itself.
///
/// A reused delta's base may itself be a reused delta, or an object the search
/// deltified; both are followed. The walk is bounded by the chain length rather
/// than trusted to terminate — an existing pack's chains are acyclic, but the
/// bound costs nothing and a corrupt one must not hang the writer.
fn reused_depth(
    reused: &[Option<ReusedDelta>],
    searched: &[Option<pack::data::output::delta::Delta>],
    at: usize,
) -> u32 {
    let mut depth = 0u32;
    let mut cursor = at;
    for _ in 0..reused.len() {
        let next = match reused[cursor] {
            Some(entry) => entry.base,
            None => match &searched[cursor] {
                Some(delta) => delta.base,
                None => return depth,
            },
        };
        depth += 1;
        cursor = next;
    }
    depth
}

/// One delta [`reused_delta_bases`] kept from an existing pack.
#[derive(Debug, Clone, Copy)]
struct ReusedDelta {
    /// Index into the object slice of the base this one is expressed against.
    base: usize,
    /// The length of the delta instruction stream as the existing pack stores it.
    size: u64,
}

/// The objects `mark_tagged()` marks: for every reference under `refs/tags`, the
/// id it holds and the id it peels to.
///
/// That is the whole input to [`compute_write_order`]'s regrouping, and it is
/// why a repository with no tags writes its pack in enumeration order.
fn tag_tips(repo: &gix::Repository) -> HashSet<ObjectId> {
    let mut out = HashSet::new();
    let Ok(platform) = repo.references() else { return out };
    let Ok(tags) = platform.prefixed("refs/tags/") else { return out };
    for reference in tags.flatten() {
        let mut reference = reference;
        if let Some(id) = reference.target().try_id() {
            out.insert(id.to_owned());
        }
        if let Ok(id) = reference.peel_to_id() {
            out.insert(id.detach());
        }
    }
    out
}

/// `compute_write_order()`: the positions of `objects`, in the order the pack
/// writes them.
///
/// With nothing tagged this is the identity. `compute_layer_order()`'s first
/// loop copies entries across until it meets a tagged one, and where that never
/// happens it copies all of them — which is why an ordinary pack comes out in
/// the order it was enumerated in. A tag tip stops that loop at `last_untagged`,
/// and everything from there is regrouped: the tag tips first, then the
/// remaining commits and tags, then the trees, then everything else walked
/// family by family so a delta base and its deltas stay together.
///
/// `layers` is `compute_pack_layers()`'s answer under `pack.islandCore`: the
/// whole of `compute_layer_order()` runs once per layer, each pass placing only
/// that layer's entries (`add_to_write_order()` refuses the rest), so the core
/// island's objects are written ahead of everything else. `None` is git's
/// single layer 0 (builtin/pack-objects.c:1024-1033).
fn compute_write_order(
    objects: &[pack::data::output::delta::Object],
    deltas: &[Option<pack::data::output::delta::Delta>],
    kept_delta: &[bool],
    tagged: &HashSet<ObjectId>,
    layers: Option<&[u8]>,
) -> Vec<usize> {
    let n = objects.len();

    // `delta_child`/`delta_sibling`, built by walking backwards and pushing each
    // delta to the front of its base's child list — which leaves every child list
    // in ascending, i.e. original recency, order.
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in (0..n).rev() {
        if let Some(d) = &deltas[i] {
            if d.base < n {
                children[d.base].insert(0, i);
            }
        }
    }
    // Where each entry sits in its parent's child list, so a "sibling" is the
    // next one along.
    let mut slot: Vec<usize> = vec![0; n];
    for list in &children {
        for (at, &child) in list.iter().enumerate() {
            slot[child] = at;
        }
    }
    let parent = |i: usize| deltas[i].as_ref().map(|d| d.base).filter(|b| *b < n);
    let sibling = |i: usize| {
        let p = parent(i)?;
        children[p].get(slot[i] + 1).copied()
    };

    let mut wo: Vec<usize> = Vec::with_capacity(n);
    let mut filled = vec![false; n];
    // `oe_layer()`: 0 for every entry without layers.
    let layer = |i: usize| layers.map_or(0, |layers| layers[i]);
    // `add_to_write_order()`: an entry is placed once, and only in its own
    // layer's pass.
    let add = |wo: &mut Vec<usize>, filled: &mut Vec<bool>, write_layer: u8, i: usize| {
        if !filled[i] && layer(i) == write_layer {
            filled[i] = true;
            wo.push(i);
        }
    };

    // `add_descendants_to_write_order()`, ported as its own loop: at each node
    // reached "from above" the node and all its later siblings are added, then
    // the walk descends into the first child and repeats; a node with no child
    // steps right, or climbs until it can, without adding again.
    let add_descendants = |wo: &mut Vec<usize>, filled: &mut Vec<bool>, write_layer: u8, root: usize| {
        let mut add_to_order = true;
        let mut e = Some(root);
        while let Some(cur) = e {
            if add_to_order {
                add(wo, filled, write_layer, cur);
                let mut s = sibling(cur);
                while let Some(next) = s {
                    add(wo, filled, write_layer, next);
                    s = sibling(next);
                }
            }
            if let Some(child) = children[cur].first().copied() {
                add_to_order = true;
                e = Some(child);
                continue;
            }
            add_to_order = false;
            if let Some(next) = sibling(cur) {
                e = Some(next);
                continue;
            }
            let mut up = parent(cur);
            while let Some(p) = up {
                if sibling(p).is_some() {
                    break;
                }
                up = parent(p);
            }
            match up {
                Some(p) => e = sibling(p),
                None => return,
            }
        }
    };

    // `oe_type()` of an entry `check_object()` kept a stored delta for is that
    // delta's in-pack type, `OBJ_OFS_DELTA` or `OBJ_REF_DELTA` —
    // `oe_set_type(entry, entry->in_pack_type)` (builtin/pack-objects.c:2351) —
    // so steps 3 and 4 pass over it and it is written with its family in step 5.
    let kind = |i: usize| (!kept_delta[i]).then_some(objects[i].kind);
    // `for (; write_layer < max_layers; ++write_layer) compute_layer_order(wo, &wo_end);`
    let max_layers: u8 = if layers.is_some() { 2 } else { 1 };
    for write_layer in 0..max_layers {
        // 1. Everything up to the first tagged entry, in enumeration order.
        let mut last_untagged = n;
        for i in 0..n {
            if tagged.contains(&objects[i].id) {
                last_untagged = i;
                break;
            }
            add(&mut wo, &mut filled, write_layer, i);
        }
        // 2. The tag tips.
        for i in last_untagged..n {
            if tagged.contains(&objects[i].id) {
                add(&mut wo, &mut filled, write_layer, i);
            }
        }
        // 3. The remaining commits and tags.
        for i in last_untagged..n {
            if matches!(kind(i), Some(gix::object::Kind::Commit | gix::object::Kind::Tag)) {
                add(&mut wo, &mut filled, write_layer, i);
            }
        }
        // 4. The trees.
        for i in last_untagged..n {
            if kind(i) == Some(gix::object::Kind::Tree) {
                add(&mut wo, &mut filled, write_layer, i);
            }
        }
        // 5. The rest of this layer, family by family from each family's root.
        for i in last_untagged..n {
            if !filled[i] && layer(i) == write_layer {
                let mut root = i;
                while let Some(p) = parent(root) {
                    root = p;
                }
                add_descendants(&mut wo, &mut filled, write_layer, root);
            }
        }
    }
    wo
}

/// The pack header is 12 bytes, so every entry offset is that much past its
/// position in the body being assembled.
const PACK_HEADER_LEN: u64 = 12;

/// Append one object to `body`, first appending whatever it deltifies against.
///
/// git's `write_one()`: recursion over the delta chain is what guarantees a base
/// precedes its deltas no matter which order the caller walks the objects in.
/// The chain is at most `pack.depth` long, so the recursion is bounded by the
/// same limit git bounds it by.
#[expect(clippy::too_many_arguments)]
fn write_entry(
    repo: &gix::Repository,
    at: usize,
    objects: &[pack::data::output::delta::Object],
    deltas: &[Option<pack::data::output::delta::Delta>],
    allow_ofs_delta: bool,
    level: gix::zlib::Compression,
    reuse: &Reuse<'_>,
    body: &mut Vec<u8>,
    offsets: &mut [Option<u64>],
    entries: &mut Vec<PackedEntry>,
    summary: &mut PackSummary,
) -> Result<()> {
    // ```c
    // } else if (e->idx.offset || e->preferred_base) {
    //         /* offset is non zero if object is written already. */
    //         return WRITE_ONE_SKIP;
    // }
    // ```
    //
    // (`write_one()`, builtin/pack-objects.c.) A preferred base is in the list
    // only to be deltified against; it is never written, and the recursion below
    // reaching one is exactly how a thin pack's base ends up absent.
    if offsets[at].is_some() || objects[at].preferred_base {
        return Ok(());
    }
    if let Some(delta) = &deltas[at] {
        write_entry(
            repo,
            delta.base,
            objects,
            deltas,
            allow_ofs_delta,
            level,
            reuse,
            body,
            offsets,
            entries,
            summary,
        )?;
    }

    // A delta whose base was itself dropped cannot be written as a delta.
    let base_offset = deltas[at].as_ref().and_then(|delta| offsets[delta.base]);
    // A delta on a *preferred* base has no offset and never will: the base is
    // not in this pack. git names it by id, because `DELTA(entry)->idx.offset`
    // stays zero and `write_no_reuse_object()` reads
    // `type = (allow_ofs_delta && DELTA(entry)->idx.offset) ? OBJ_OFS_DELTA :
    // OBJ_REF_DELTA` — so `--delta-base-offset` does not reach a thin base.
    let base_is_thin = deltas[at]
        .as_ref()
        .is_some_and(|delta| objects[delta.base].preferred_base);
    let has_base = base_offset.is_some() || base_is_thin;

    // ```c
    // if (!reuse_object)
    //         to_reuse = 0;                    /* explicit */
    // else if (!IN_PACK(entry))
    //         to_reuse = 0;                    /* can't reuse what we don't have */
    // else if (oe_type(entry) == OBJ_REF_DELTA || oe_type(entry) == OBJ_OFS_DELTA)
    //         to_reuse = usable_delta;         /* check_object() decided it for us ... */
    // else if (oe_type(entry) != entry->in_pack_type)
    //         to_reuse = 0;                    /* pack has delta which is unusable */
    // else if (DELTA(entry))
    //         to_reuse = 0;                    /* we want to pack afresh */
    // else
    //         to_reuse = 1;                    /* we have it in-pack undeltified, and
    //                                             we do not need to deltify it. */
    // ```
    //
    // (builtin/pack-objects.c:759-775, in `write_object()`.) `oe_type(entry)` is a delta type
    // exactly when `check_object()` kept the stored delta, which here is `from_reuse`; the
    // `usable_delta` it then falls back on is whether the base made it into this pack, which
    // is `base_offset`. Everything else stored as a delta we did not keep, and everything the
    // search deltified afresh, has to be written the long way.
    let stored = reuse.enabled.then(|| reuse.in_pack[at]).flatten();
    let to_reuse = stored.filter(|stored| match reuse.from_reuse[at] {
        true => has_base,
        false => !stored.stored_delta && deltas[at].is_none(),
    });
    if let Some(stored) = to_reuse {
        return write_reuse_entry(
            at,
            objects,
            deltas,
            allow_ofs_delta,
            reuse,
            &stored,
            base_offset,
            has_base,
            body,
            offsets,
            entries,
            summary,
        );
    }

    let mut buf = Vec::new();
    let found = repo.objects.find(&objects[at].id, &mut buf).map(|(object, _)| object);
    let object = match found {
        Ok(object) => object,
        // `find_cached_object()`'s empty tree again; see [`write_pack`].
        Err(_) if objects[at].id == ObjectId::empty_tree(repo.object_hash()) => {
            gix::objs::Data::new(&[], gix::object::Kind::Tree, repo.object_hash())
        }
        // Readable header, unreadable body: drop it, and with it any delta that
        // named it as a base, which the `offsets` gap below takes care of.
        Err(_) => return Ok(()),
    };

    let payload = match (&deltas[at], has_base) {
        (Some(delta), true) => delta_bytes(repo, &objects[delta.base].id, delta, &object)?,
        _ => None,
    };

    let start = body.len();
    let offset = PACK_HEADER_LEN + start as u64;
    let (header, decompressed_size, raw) = match (payload, has_base) {
        (Some(delta), true) => {
            let header = match base_offset.filter(|_| allow_ofs_delta) {
                Some(base_offset) => pack::data::entry::Header::OfsDelta {
                    base_distance: offset - base_offset,
                },
                None => pack::data::entry::Header::RefDelta {
                    base_id: objects[deltas[at].as_ref().expect("delta present").base].id,
                },
            };
            let size = delta.len() as u64;
            summary.written_delta += 1;
            (header, size, delta)
        }
        _ => {
            let header = match object.kind {
                gix::object::Kind::Tree => pack::data::entry::Header::Tree,
                gix::object::Kind::Blob => pack::data::entry::Header::Blob,
                gix::object::Kind::Commit => pack::data::entry::Header::Commit,
                gix::object::Kind::Tag => pack::data::entry::Header::Tag,
            };
            (header, object.data.len() as u64, object.data.to_owned())
        }
    };

    header.write_to(decompressed_size, body)?;
    deflate_into(&raw, level, body)?;
    offsets[at] = Some(offset);
    entries.push(PackedEntry {
        id: objects[at].id,
        offset,
        crc32: gix::features::hash::crc32(&body[start..]),
        kind: object.kind,
        name_hash: objects[at].name_hash,
    });
    Ok(())
}

/// Everything [`write_entry`] needs in order to copy an entry out of an existing
/// pack instead of deflating it again.
struct Reuse<'a> {
    /// `reuse_object`, i.e. `--[no-]reuse-object`.
    enabled: bool,
    /// The packs [`in_pack_table`] opened, indexed by [`InPack::pack`].
    packs: &'a [pack::data::File],
    /// How each object in the set is already stored, if it is.
    in_pack: &'a [Option<InPack>],
    /// Whether the delta at this position is one `check_object()` kept, rather
    /// than one the window search found.
    from_reuse: &'a [bool],
}

/// git's `write_reuse_object()` (builtin/pack-objects.c:633): re-encode the
/// entry header and the delta base reference for the *new* pack, then copy the
/// stored deflate stream across without touching it.
///
/// This is why a repack of an already-packed repository ignores
/// `pack.compression`, `core.compression` and `--compression` for the objects it
/// finds in a pack: nothing is compressed, the bytes are copied. The size in the
/// header is the size the stored header encodes — the object's size, or for a
/// delta the length of its instruction stream — because that is what the copied
/// stream inflates to.
#[allow(clippy::too_many_arguments)]
fn write_reuse_entry(
    at: usize,
    objects: &[pack::data::output::delta::Object],
    deltas: &[Option<pack::data::output::delta::Delta>],
    allow_ofs_delta: bool,
    reuse: &Reuse<'_>,
    stored: &InPack,
    base_offset: Option<u64>,
    has_base: bool,
    body: &mut Vec<u8>,
    offsets: &mut [Option<u64>],
    entries: &mut Vec<PackedEntry>,
    summary: &mut PackSummary,
) -> Result<()> {
    let range = stored.data_offset..stored.data_offset + stored.data_len;
    let Some(data) = reuse.packs[stored.pack].entry_slice(range) else {
        // A pack that cannot hand back the span it indexed is corrupt; git's
        // `copy_pack_data()` would die. Dropping the entry keeps the pack
        // writable and consistent, and the object simply does not appear.
        return Ok(());
    };
    let data = data.to_owned();

    let start = body.len();
    let offset = PACK_HEADER_LEN + start as u64;
    // `if (DELTA(entry)) type = (allow_ofs_delta && DELTA(entry)->idx.offset) ?
    // OBJ_OFS_DELTA : OBJ_REF_DELTA;`
    let header = match (&deltas[at], has_base) {
        (Some(delta), true) => {
            summary.written_delta += 1;
            // `write_reuse_object()` bumps `reused_delta` in both delta arms.
            summary.reused_delta += 1;
            // A preferred base has no offset to count back to, so it can only be
            // named by id — the same `DELTA(entry)->idx.offset` arm as above.
            match base_offset.filter(|_| allow_ofs_delta) {
                Some(base_offset) => pack::data::entry::Header::OfsDelta {
                    base_distance: offset - base_offset,
                },
                None => pack::data::entry::Header::RefDelta {
                    base_id: objects[delta.base].id,
                },
            }
        }
        _ => match objects[at].kind {
            gix::object::Kind::Tree => pack::data::entry::Header::Tree,
            gix::object::Kind::Blob => pack::data::entry::Header::Blob,
            gix::object::Kind::Commit => pack::data::entry::Header::Commit,
            gix::object::Kind::Tag => pack::data::entry::Header::Tag,
        },
    };
    header.write_to(stored.entry_size, body)?;
    body.extend_from_slice(&data);
    summary.reused += 1;
    offsets[at] = Some(offset);
    entries.push(PackedEntry {
        id: objects[at].id,
        offset,
        crc32: gix::features::hash::crc32(&body[start..]),
        kind: objects[at].kind,
        name_hash: objects[at].name_hash,
    });
    Ok(())
}

/// The delta bytes for `at`: the ones the search cached, or a fresh delta
/// against the same base when the cache had no room for them. git does the same
/// in `get_delta()`.
///
/// `None` means the base could not be re-read or could not be indexed, in which
/// case the caller writes a base object instead — always valid, only larger.
fn delta_bytes(
    repo: &gix::Repository,
    base_id: &ObjectId,
    delta: &pack::data::output::delta::Delta,
    target: &gix::objs::Data<'_>,
) -> Result<Option<Vec<u8>>> {
    use pack::data::output::delta::Index;
    if let Some(data) = &delta.data {
        return Ok(Some(data.clone()));
    }
    let mut buf = Vec::new();
    let Ok((base, _location)) = repo.objects.find(base_id, &mut buf) else {
        return Ok(None);
    };
    let Some(index) = Index::new(base.data) else {
        return Ok(None);
    };
    Ok(index.create(target.data, 0))
}

/// Deflate `data` at `level` straight onto the end of `out`.
fn deflate_into(data: &[u8], level: gix::zlib::Compression, out: &mut Vec<u8>) -> Result<()> {
    let mut deflate = gix::zlib::stream::deflate::Write::new(std::mem::take(out), level);
    std::io::copy(&mut &data[..], &mut deflate)?;
    deflate.flush()?;
    *out = deflate.into_inner();
    Ok(())
}

/// Splice the preferred bases the boundary trees yield into `objects`, in the
/// places `get_object_list()` would have added them.
///
/// ```c
/// static void show_object(struct object *obj, const char *name, void *data)
/// {
///         add_preferred_base_object(name);
///         add_object_entry(&obj->oid, obj->type, name, 0);
/// }
/// ```
///
/// (builtin/pack-objects.c.) The pbase entries for a path therefore land
/// immediately *before* the first object shown at that path, which is what puts
/// the boundary root tree just ahead of the first root tree in the set and so
/// what `compute_write_order()` sees. `show_commit()` carries no name and calls
/// none of this, which is why a commit never brings a preferred base with it.
///
/// A pbase id already in the list is not appended twice; it marks the entry that
/// is there:
///
/// ```c
/// if (exclude) {
///         if (!entry->preferred_base)
///                 nr_result--;
///         entry->preferred_base = 1;
/// }
/// ```
///
/// (`have_duplicate_entry()`.) That is how an object the receiver demonstrably
/// holds — it hangs off a boundary tree at the same path — drops out of the pack
/// rather than being sent again.
///
/// # Departure
///
/// `names` is each object's `name`, kept parallel to `objects`.
///
/// Returns how many preferred bases `add_pbase_object()` offered to
/// `add_object_entry()`, repeats included: each one ticked `Enumerating objects`.
fn interleave_preferred_bases(
    repo: &gix::Repository,
    boundary: &[ObjectId],
    window: usize,
    hash_of: fn(&[u8]) -> u32,
    objects: &mut Vec<pack::data::output::delta::Object>,
    names: &mut Vec<Option<Vec<u8>>>,
) -> usize {
    if boundary.is_empty() {
        return 0;
    }
    let mut bases = PreferredBases::new(repo, boundary, window, hash_of);
    if bases.trees.is_empty() {
        return 0;
    }
    let mut offered = 0usize;

    let mut position: std::collections::HashMap<ObjectId, usize> = std::collections::HashMap::new();
    let mut out: Vec<pack::data::output::delta::Object> = Vec::with_capacity(objects.len());
    let mut out_names: Vec<Option<Vec<u8>>> = Vec::with_capacity(objects.len());
    let mut push = |out: &mut Vec<pack::data::output::delta::Object>,
                    position: &mut std::collections::HashMap<ObjectId, usize>,
                    object: pack::data::output::delta::Object,
                    name: Option<Vec<u8>>| {
        match position.get(&object.id) {
            // `have_duplicate_entry()`: an id already in the list is never a
            // second entry. An exclusion still takes hold of the one that is
            // there; an inclusion of something already excluded is dropped.
            Some(&at) => out[at].preferred_base |= object.preferred_base,
            None => {
                position.insert(object.id, out.len());
                out.push(object);
                out_names.push(name);
            }
        }
    };

    for (object, path) in std::mem::take(objects).into_iter().zip(std::mem::take(names)) {
        if let Some(path) = &path {
            for base in bases.for_name(repo, path) {
                offered += 1;
                let Ok(header) = gix::odb::HeaderExt::header(&repo.objects, base.id) else {
                    // `check_object()` records `OBJ_BAD` for a preferred base it
                    // cannot read and `prepare_pack()` skips it; nothing else
                    // ever looks at it, so it simply does not join the list.
                    continue;
                };
                push(
                    &mut out,
                    &mut position,
                    pack::data::output::delta::Object {
                        id: base.id,
                        kind: base.kind,
                        size: header.size(),
                        name_hash: base.name_hash,
                        preferred_base: true,
                    },
                    // `add_object_entry(..., fullname, 1)`, or NULL for a root tree.
                    Some(path.clone()).filter(|path| name_cmp_len(path) != 0),
                );
            }
        }
        push(&mut out, &mut position, object, path);
    }
    *objects = out;
    *names = out_names;
    offered
}

/// git's `pbase_tree` list: the boundary trees a thin pack is allowed to deltify
/// against, and the memo that keeps each path from being looked up twice.
///
/// ```c
/// static void add_preferred_base(struct object_id *oid)
/// {
///         struct pbase_tree *it;
///         void *data;
///         unsigned long size;
///         struct object_id tree_oid;
///
///         if (window <= num_preferred_base++)
///                 return;
///
///         data = read_object_with_reference(the_repository, oid,
///                                           OBJ_TREE, &size, &tree_oid);
///         if (!data)
///                 return;
///
///         for (it = pbase_tree; it; it = it->next) {
///                 if (oideq(&it->pcache.oid, &tree_oid)) {
///                         free(data);
///                         return;
///                 }
///         }
///
///         CALLOC_ARRAY(it, 1);
///         it->next = pbase_tree;
///         pbase_tree = it;
///
///         oidcpy(&it->pcache.oid, &tree_oid);
///         it->pcache.tree_data = data;
///         it->pcache.tree_size = size;
/// }
/// ```
///
/// (builtin/pack-objects.c.) `show_edge()` calls this for every commit at the
/// edge of the walk, so what a thin pack may lean on is the *tree of each
/// boundary commit* — the receiver reached those commits already, so it holds
/// everything under them. `pack-objects` only asks for edges under `--thin`
/// (`cmd_pack_objects()` pushes `--objects-edge` there and plain `--objects`
/// otherwise), which is why a repack or a `pack-objects` run without the flag
/// has no preferred bases at all and is unaffected by any of this.
struct PreferredBases {
    /// The distinct boundary trees, most recently added first: `add_preferred_base()`
    /// pushes onto the head of `pbase_tree` and `add_preferred_base_object()`
    /// walks it from there.
    trees: Vec<(ObjectId, Vec<u8>)>,
    /// `num_preferred_base`, which counts calls rather than trees — it is
    /// incremented before the read, so a boundary commit that cannot be read
    /// still consumes one of the `window` slots.
    considered: usize,
    /// `done_pbase_paths`: the name hashes already answered for.
    done: HashSet<u32>,
    /// `pack_name_hash_fn()`.
    hash_of: fn(&[u8]) -> u32,
}

/// One entry `add_preferred_base_object()` produced: an object the receiver is
/// known to hold, to be carried in the pack list as a delta base and dropped
/// before the write.
struct PreferredBase {
    id: ObjectId,
    kind: gix::object::Kind,
    /// `pack_name_hash(fullname)`, or zero for a boundary root tree, which
    /// `add_object_entry(&it->pcache.oid, OBJ_TREE, NULL, 1)` names with a NULL.
    name_hash: u32,
}

/// `strcspn(name, "\n/")`, git's `name_cmp_len()`: how much of `name` is its
/// first path component.
fn name_cmp_len(name: &[u8]) -> usize {
    name.iter().position(|&c| c == b'\n' || c == b'/').unwrap_or(name.len())
}

impl PreferredBases {
    /// `add_preferred_base()` for each boundary commit, in the order
    /// `mark_edges_uninteresting()` reported them.
    fn new(repo: &gix::Repository, boundary: &[ObjectId], window: usize, hash_of: fn(&[u8]) -> u32) -> Self {
        let mut out = PreferredBases {
            hash_of,
            trees: Vec::new(),
            considered: 0,
            done: HashSet::new(),
        };
        for id in boundary {
            if window <= out.considered {
                out.considered += 1;
                continue;
            }
            out.considered += 1;
            // `read_object_with_reference(oid, OBJ_TREE, …)`: peel a commit or a
            // tag until a tree comes out.
            let Some(tree) = repo
                .find_object(*id)
                .ok()
                .and_then(|object| object.peel_to_tree().ok())
            else {
                continue;
            };
            let tree_id = tree.id;
            if out.trees.iter().any(|(id, _)| *id == tree_id) {
                continue;
            }
            out.trees.insert(0, (tree_id, tree.data.clone()));
        }
        out
    }

    /// ```c
    /// static void add_preferred_base_object(const char *name)
    /// {
    ///         struct pbase_tree *it;
    ///         size_t cmplen;
    ///         unsigned hash = pack_name_hash(name);
    ///
    ///         if (!num_preferred_base || check_pbase_path(hash))
    ///                 return;
    ///
    ///         cmplen = name_cmp_len(name);
    ///         for (it = pbase_tree; it; it = it->next) {
    ///                 if (cmplen == 0) {
    ///                         add_object_entry(&it->pcache.oid, OBJ_TREE, NULL, 1);
    ///                 }
    ///                 else {
    ///                         struct tree_desc tree;
    ///                         init_tree_desc(&tree, &it->pcache.oid,
    ///                                        it->pcache.tree_data, it->pcache.tree_size);
    ///                         add_pbase_object(&tree, name, cmplen, name);
    ///                 }
    ///         }
    /// }
    /// ```
    ///
    /// The empty name is the root tree's, and it is the arm that puts the
    /// boundary root trees themselves into the pack list — which is what lets
    /// the first tree of a `main..div` bundle come out as a delta against the
    /// tree the receiver already has.
    fn for_name(&mut self, repo: &gix::Repository, name: &[u8]) -> Vec<PreferredBase> {
        let mut out = Vec::new();
        if self.considered == 0 || !self.done.insert((self.hash_of)(name)) {
            return out;
        }
        let cmplen = name_cmp_len(name);
        for (id, data) in &self.trees {
            if cmplen == 0 {
                out.push(PreferredBase {
                    id: *id,
                    kind: gix::object::Kind::Tree,
                    name_hash: 0,
                });
            } else {
                add_pbase_object(repo, data, name, cmplen, name, self.hash_of, &mut out);
            }
        }
        out
    }
}

/// ```c
/// static void add_pbase_object(struct tree_desc *tree,
///                              const char *name,
///                              size_t cmplen,
///                              const char *fullname)
/// {
///         struct name_entry entry;
///         int cmp;
///
///         while (tree_entry(tree,&entry)) {
///                 if (S_ISGITLINK(entry.mode))
///                         continue;
///                 cmp = tree_entry_len(&entry) != cmplen ? 1 :
///                       memcmp(name, entry.path, cmplen);
///                 if (cmp > 0)
///                         continue;
///                 if (cmp < 0)
///                         return;
///                 if (name[cmplen] != '/') {
///                         add_object_entry(&entry.oid,
///                                          object_type(entry.mode),
///                                          fullname, 1);
///                         return;
///                 }
///                 if (S_ISDIR(entry.mode)) {
///                         struct tree_desc sub;
///                         struct pbase_tree_cache *tree;
///                         const char *down = name+cmplen+1;
///                         size_t downlen = name_cmp_len(down);
///
///                         tree = pbase_tree_get(&entry.oid);
///                         if (!tree)
///                                 return;
///                         init_tree_desc(&sub, &tree->oid, tree->tree_data, tree->tree_size);
///
///                         add_pbase_object(&sub, down, downlen, fullname);
///                         pbase_tree_put(tree);
///                 }
///         }
/// }
/// ```
///
/// The comparison is not a plain path compare: a length mismatch is reported as
/// "the entry sorts before the name" whichever way round the names actually go,
/// so the scan only ever stops early on a same-length entry that sorts past it.
/// Ported as written, because which objects come out is a function of exactly
/// that.
fn add_pbase_object(
    repo: &gix::Repository,
    tree: &[u8],
    name: &[u8],
    cmplen: usize,
    fullname: &[u8],
    hash_of: fn(&[u8]) -> u32,
    out: &mut Vec<PreferredBase>,
) {
    let Ok(tree) = gix::objs::TreeRef::from_bytes(tree, repo.object_hash()) else {
        return;
    };
    for entry in &tree.entries {
        if entry.mode.is_commit() {
            continue;
        }
        let cmp = if entry.filename.len() != cmplen {
            std::cmp::Ordering::Greater
        } else {
            name[..cmplen].cmp(entry.filename)
        };
        match cmp {
            std::cmp::Ordering::Greater => continue,
            std::cmp::Ordering::Less => return,
            std::cmp::Ordering::Equal => {}
        }
        if name.get(cmplen) != Some(&b'/') {
            out.push(PreferredBase {
                id: entry.oid.to_owned(),
                kind: match entry.mode.is_tree() {
                    true => gix::object::Kind::Tree,
                    false => gix::object::Kind::Blob,
                },
                name_hash: hash_of(fullname),
            });
            return;
        }
        if entry.mode.is_tree() {
            let down = &name[cmplen + 1..];
            let downlen = name_cmp_len(down);
            let mut buf = Vec::new();
            let Ok((object, _)) = repo.objects.find(&entry.oid.to_owned(), &mut buf) else {
                return;
            };
            let sub = object.data.to_owned();
            add_pbase_object(repo, &sub, down, downlen, fullname, hash_of, out);
        }
    }
}

/// `no_try_delta()` (builtin/pack-objects.c:1521-1531) for each of `names`: the
/// path's `delta` gitattribute is unset, so the object is neither deltified nor
/// offered as a base. An object added with a NULL name is never asked about.
fn no_try_delta(repo: &gix::Repository, names: &[Option<Vec<u8>>]) -> Vec<bool> {
    use gix::bstr::ByteSlice;
    use gix::worktree::stack::state::attributes::Source;

    let mut out = vec![false; names.len()];
    if names.iter().all(Option::is_none) {
        return out;
    }
    // `default_attr_source()` (attr.c:1201-1243): a tree named by
    // `GIT_ATTR_SOURCE` or `attr.tree` stands in for the worktree and the index.
    let source = std::env::var("GIT_ATTR_SOURCE")
        .ok()
        .or_else(|| repo.config_snapshot().string("attr.tree").map(|v| v.to_string()))
        .and_then(|spec| crate::objname::resolve(repo, &spec))
        .and_then(|id| repo.find_object(id).ok()?.peel_to_tree().ok())
        .and_then(|tree| repo.index_from_tree(&tree.id).ok());
    let stack = match &source {
        Some(index) => repo.attributes_only(index, Source::IdMapping),
        None => match repo.index_or_empty() {
            Ok(index) => repo.attributes_only(&index, Source::WorktreeThenIdMapping),
            Err(_) => return out,
        },
    };
    let Ok(mut stack) = stack else { return out };

    let mode = Some(gix::index::entry::Mode::FILE);
    let mut outcome = gix::attrs::search::Outcome::default();
    let mut unset = |name: &[u8]| {
        // A root tree, a loose object and a commit of `--stdin-packs=follow` are
        // asked about under the empty path, which only a pattern matching every
        // name covers. The stack has no entry for it, so a name no written
        // pattern spells stands in.
        let path = if name.is_empty() { b"\x01\x02\x01".as_bstr() } else { name.as_bstr() };
        // The stack knows an attribute only once a file declaring it is parsed:
        // descend first, size the outcome, then match.
        if stack.at_entry(path, mode).is_err() {
            return false;
        }
        outcome.initialize_with_selection(stack.attributes_collection(), ["delta"]);
        let Ok(platform) = stack.at_entry(path, mode) else { return false };
        platform.matching_attributes(&mut outcome);
        let unset = outcome
            .iter_selected()
            .next()
            .is_some_and(|m| m.assignment.state == gix::attrs::StateRef::Unset);
        unset
    };
    let mut asked: std::collections::HashMap<&[u8], bool> = std::collections::HashMap::new();
    for (out, name) in out.iter_mut().zip(names) {
        if let Some(name) = name {
            *out = *asked.entry(name).or_insert_with(|| unset(name));
        }
    }
    out
}

/// The name each object was reached at, indexed like `objects` — git's `name`
/// argument to `show_object()`, which is what `pack_name_hash()` hashes, what
/// `no_try_delta()` looks up and what `add_preferred_base_object()` finds in the
/// boundary trees.
///
/// The walk that produced `objects` keeps no names, so they are recovered by
/// running `traverse_non_commits()` (list-objects.c:344-375) over the set's
/// commits again: each commit's root tree under the empty path, its entries
/// depth first, the first path an object is met at being the one it is shown
/// under. A tag is pending under its own `tag` header
/// (`add_pending_object(revs, object, tag->tag)`, revision.c), and an index
/// entry or cache tree no commit reaches under its index path. A commit is
/// shown with a NULL name, and `unnamed` objects were never shown at all.
fn traversal_paths(
    repo: &gix::Repository,
    objects: &[(ObjectId, gix::object::Kind)],
    unnamed: &HashSet<ObjectId>,
) -> Vec<Option<Vec<u8>>> {
    use gix::object::Kind;

    struct Descent<'a> {
        repo: &'a gix::Repository,
        position: std::collections::HashMap<ObjectId, usize>,
        seen: HashSet<ObjectId>,
        out: Vec<Option<Vec<u8>>>,
    }
    impl Descent<'_> {
        fn show(&mut self, id: ObjectId, path: &[u8]) {
            if let Some(&at) = self.position.get(&id) {
                self.out[at] = Some(path.to_vec());
            }
        }
        fn tree(&mut self, id: ObjectId, path: &mut Vec<u8>) {
            if !self.seen.insert(id) {
                return;
            }
            let Some(entries) = tree_entries(self.repo, id) else { return };
            self.show(id, path);
            for (child, name, is_tree) in entries {
                let base = path.len();
                if base != 0 {
                    path.push(b'/');
                }
                path.extend_from_slice(&name);
                if is_tree {
                    self.tree(child, path);
                } else if self.seen.insert(child) {
                    self.show(child, path);
                }
                path.truncate(base);
            }
        }
    }

    let mut walk = Descent {
        repo,
        position: objects
            .iter()
            .enumerate()
            .filter(|(_, (id, _))| !unnamed.contains(id))
            .map(|(at, (id, _))| (*id, at))
            .collect(),
        seen: HashSet::new(),
        out: vec![None; objects.len()],
    };
    for (id, kind) in objects {
        if !walk.position.contains_key(id) {
            continue;
        }
        match kind {
            Kind::Commit => {
                if let Some((tree, _)) = commit_tree_and_parents(repo, *id) {
                    walk.tree(tree, &mut Vec::new());
                }
            }
            Kind::Tag => {
                if let Some(name) = tag_name(repo, *id) {
                    walk.show(*id, &name);
                }
            }
            Kind::Tree | Kind::Blob => {}
        }
    }

    // What only `--indexed-objects` reached: `add_index_objects_to_pending()`
    // pends each entry under its name and each cache tree under its path.
    let unreached = |walk: &Descent<'_>, id: &ObjectId| walk.position.get(id).is_some_and(|&at| walk.out[at].is_none());
    let any_unreached = objects.iter().any(|(id, kind)| matches!(kind, Kind::Tree | Kind::Blob) && unreached(&walk, id));
    if let Some(index) = any_unreached.then(|| repo.index_or_empty().ok()).flatten() {
        for entry in index.entries() {
            if unreached(&walk, &entry.id) {
                walk.show(entry.id, entry.path(&index));
            }
        }
        let mut trees: Vec<(&gix::index::extension::Tree, Vec<u8>)> =
            index.tree().into_iter().map(|tree| (tree, Vec::new())).collect();
        while let Some((tree, path)) = trees.pop() {
            if tree.num_entries.is_some() && unreached(&walk, &tree.id) {
                walk.show(tree.id, &path);
            }
            for child in &tree.children {
                let mut below = path.clone();
                if !below.is_empty() {
                    below.push(b'/');
                }
                below.extend_from_slice(&child.name);
                trees.push((child, below));
            }
        }
    }
    walk.out
}

/// The `tag` header of the tag object `id`.
pub(super) fn tag_name(repo: &gix::Repository, id: ObjectId) -> Option<Vec<u8>> {
    let tag = repo.find_object(id).ok()?.try_into_tag().ok()?;
    let name = tag.decode().ok()?.name.to_vec();
    Some(name)
}

/// The `.idx` for a pack, in version 1 or 2.
///
/// `sorted` must be ordered by object id, which is the order both formats store
/// entries in and the order the 256-entry fan-out summarises.
///
/// A v2 index cannot represent an offset of 2 GiB or more inline; git spills
/// those into a 64-bit table flagged by the high bit. Packs written here are far
/// below that, but the table is emitted correctly rather than assumed away.
pub(super) fn index_file(
    kind: gix::hash::Kind,
    version: u64,
    pack_id: &ObjectId,
    sorted: &[PackedEntry],
) -> Result<Vec<u8>> {
    index_file_with(kind, version, DEFAULT_OFF32_LIMIT, &[], pack_id, sorted)
}

/// `reset_pack_idx_option()`'s `off32_limit` (pack-write.c:17-23).
pub(super) const DEFAULT_OFF32_LIMIT: u32 = 0x7fff_ffff;

/// [`index_file`] under an `--index-version=<v>,<off32-limit>`:
/// `write_idx_file()` (pack-write.c:57-180) with `need_large_offset()`
/// (:40-51), which sends an offset past `off32_limit` to the 64-bit table as
/// well as one of 2 GiB or more — and writes a v2 index whatever version was
/// asked for when the last object's offset needs one. `anomalies` are the
/// offsets below 4 GiB an index being verified keeps in its 64-bit table
/// anyway (`read_v2_anomalous_offsets()`, builtin/index-pack.c:1708-1740),
/// which `need_large_offset()` sends there too.
pub(super) fn index_file_with(
    kind: gix::hash::Kind,
    version: u64,
    off32_limit: u32,
    anomalies: &[u32],
    pack_id: &ObjectId,
    sorted: &[PackedEntry],
) -> Result<Vec<u8>> {
    let need_large_offset = |offset: u64| {
        (offset >> 31) != 0 || u64::from(off32_limit) < offset || anomalies.contains(&(offset as u32))
    };
    let last_obj_offset = sorted.iter().map(|e| e.offset).max().unwrap_or(0);
    let version = if need_large_offset(last_obj_offset) { 2 } else { version };
    let mut bytes = Vec::new();
    let v2 = version >= 2;
    if v2 {
        bytes.extend_from_slice(&[0xff, b't', b'O', b'c']);
        bytes.extend_from_slice(&2u32.to_be_bytes());
    }

    // Fan-out: for each leading byte, how many ids sort at or below it.
    let mut fanout = [0u32; 256];
    for entry in sorted {
        fanout[entry.id.as_slice()[0] as usize] += 1;
    }
    let mut running = 0u32;
    for slot in &mut fanout {
        running += *slot;
        *slot = running;
    }
    for slot in fanout {
        bytes.extend_from_slice(&slot.to_be_bytes());
    }

    if v2 {
        for entry in sorted {
            bytes.extend_from_slice(entry.id.as_slice());
        }
        for entry in sorted {
            bytes.extend_from_slice(&entry.crc32.to_be_bytes());
        }
        let mut large: Vec<u64> = Vec::new();
        for entry in sorted {
            if need_large_offset(entry.offset) {
                let slot = large.len() as u32;
                large.push(entry.offset);
                bytes.extend_from_slice(&(slot | 0x8000_0000).to_be_bytes());
            } else {
                bytes.extend_from_slice(&(entry.offset as u32).to_be_bytes());
            }
        }
        for offset in large {
            bytes.extend_from_slice(&offset.to_be_bytes());
        }
    } else {
        // v1 interleaves a 4-byte offset with each id.
        for entry in sorted {
            bytes.extend_from_slice(&(entry.offset as u32).to_be_bytes());
            bytes.extend_from_slice(entry.id.as_slice());
        }
    }

    bytes.extend_from_slice(pack_id.as_slice());
    append_checksum(&mut bytes, kind)?;
    Ok(bytes)
}

/// The `.rev` for a pack: `RIDX`, the format version, the hash identifier, then
/// the index positions of the entries ordered by their offset in the pack.
///
/// `gix_pack::index::write_reverse_index` writes the same bytes from a parsed
/// `.idx` on disk. That entry point is the one to use when a pack is already
/// indexed; this one exists because the entries here have not been written
/// anywhere yet — and must not be, since the destination may be unwritable and
/// the resulting diagnostic has to name the `.pack`, not a temporary.
pub(super) fn reverse_index_file(
    kind: gix::hash::Kind,
    pack_id: &ObjectId,
    sorted: &[PackedEntry],
) -> Result<Vec<u8>> {
    let mut by_offset: Vec<(u64, u32)> = sorted
        .iter()
        .enumerate()
        .map(|(position, entry)| (entry.offset, position as u32))
        .collect();
    by_offset.sort_unstable();

    let mut bytes = Vec::with_capacity(12 + 4 * sorted.len() + 2 * kind.len_in_bytes());
    bytes.extend_from_slice(b"RIDX");
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&hash_id(kind).to_be_bytes());
    for (_, position) in &by_offset {
        bytes.extend_from_slice(&position.to_be_bytes());
    }
    bytes.extend_from_slice(pack_id.as_slice());
    append_checksum(&mut bytes, kind)?;
    Ok(bytes)
}

/// `delta-islands.c`'s file-scope state — `island_marks`, `island_counter`,
/// `island_counter_core` and `core_island_name` — as [`load_delta_islands`]
/// leaves it and the traversal then grows it.
///
/// # What an island is for
///
/// On a server hosting many forks of one repository, every fork's refs live in
/// one object store. Left alone the delta search will happily express a blob
/// only fork A can reach as a delta against one only fork B can reach, and then
/// serving fork A means sending fork B's object too. An island is the set of
/// refs one fork owns; marking objects with the islands that reach them lets
/// the search refuse exactly those cross-fork deltas.
///
/// # How the marks are derived
///
/// Each `pack.island` value is a regex over ref names, anchored at the start.
/// A ref belongs to the island named by joining that regex's capture groups
/// with `-`, so `refs/heads/(.*)` puts every branch on its own island and
/// `refs/remotes/([^/]+)/` puts each remote on one. Later values win over
/// earlier ones. Two islands whose refs sum to the same hash are collapsed into
/// one, which is what keeps a thousand identical forks from costing a thousand
/// bits.
///
/// The marks then flow the way objects are reachable: the traversal hands each
/// commit it shows to [`IslandMarks::propagate_island_marks`], which passes the
/// commit's marks to its tree and its parents, and
/// [`IslandMarks::resolve_tree_islands`] then passes each tree's marks to
/// everything it names, shallowest trees first.
#[derive(Debug, Default)]
pub(crate) struct IslandMarks {
    /// `island_marks`: every object some island reaches, with the bitmap of
    /// those islands. Keyed by object id because git's hash holds objects the
    /// pack never carries — every ref a regex matched, and every parent a shown
    /// commit names.
    marks: std::collections::HashMap<ObjectId, Vec<u32>>,
    /// `island_bitmap_size`, in 32-bit words.
    words: usize,
    /// `island_counter`: how many islands survived deduplication.
    island_counter: u32,
    /// `island_counter_core`: the bit of the `pack.islandCore` island. It stays
    /// 0 when no island has that name, which [`IslandMarks::compute_pack_layers`]
    /// then reads as bit 0 all the same.
    island_counter_core: u32,
    /// `core_island_name`, `pack.islandCore`.
    core_island_name: Option<String>,
}

/// `struct remote_island` (delta-islands.c:28-31).
struct RemoteIsland {
    hash: u64,
    oids: Vec<ObjectId>,
}

/// `load_delta_islands()` (delta-islands.c:484-500): read `pack.island` and
/// `pack.islandCore`, sort every ref into the island its last matching regex
/// names, collapse duplicate islands, and mark each island's tips.
///
/// git calls it from `get_object_list()` (builtin/pack-objects.c:4955-4956)
/// once the revisions are read and before the traversal, so only a pack built
/// by the internal rev list has islands at all: a bare object list,
/// `--stdin-packs` and `--cruft` leave `island_marks` NULL, which every island
/// question answers as "no islands".
pub(crate) fn load_delta_islands(repo: &gix::Repository, progress: bool) -> Result<IslandMarks> {
    let mut state = IslandMarks::default();

    // `repo_config(r, island_config_callback, &ild)` (delta-islands.c:340-370):
    // every value in config order, a regex compiled the moment it is read.
    let mut regexes: Vec<PosixRegex> = Vec::new();
    for value in crate::config::walk_config(repo) {
        match value.key.as_str() {
            "pack.island" => {
                let Some(v) = value.value.as_deref() else {
                    return Err(crate::default_config::nonbool(&value).into_error());
                };
                // ```c
                // if (*v != '^')
                //         strbuf_addch(&re, '^');
                // strbuf_addstr(&re, v);
                // if (regcomp(&ild->rx[ild->nr], re.buf, REG_EXTENDED))
                //         die(_("failed to load island regex for '%s': %s"), k, re.buf);
                // ```
                let re = if v.starts_with('^') { v.to_owned() } else { format!("^{v}") };
                match PosixRegex::extended(&re) {
                    Some(regex) => regexes.push(regex),
                    None => crate::git_fatal!("failed to load island regex for '{}': {re}", value.key),
                }
            }
            // `git_config_string(&core_island_name, k, v)`.
            "pack.islandcore" => match value.value.as_deref() {
                Some(v) => state.core_island_name = Some(v.to_owned()),
                None => return Err(crate::default_config::nonbool(&value).into_error()),
            },
            _ => {}
        }
    }

    // `refs_for_each_ref(..., find_island_for_ref, &ild)` (delta-islands.c:393-436):
    // `remote_islands` is a khash keyed by island name, so the names are kept
    // in the order they were first put, which is what [`khash_str_order`]
    // replays.
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut islands: Vec<RemoteIsland> = Vec::new();
    let mut by_name: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
    if !regexes.is_empty() {
        if let Ok(platform) = repo.references() {
            if let Ok(all) = platform.all() {
                for reference in all.flatten() {
                    // `refs_for_each_ref()` calls back only for a ref that resolves,
                    // with `ref->oid` the object it names, unpeeled.
                    let name = reference.name().as_bstr().to_vec();
                    let mut reference = reference;
                    let Ok(id) = reference.follow_to_object() else { continue };
                    // ```c
                    // /* walk backwards to get last-one-wins ordering */
                    // for (i = ild->nr - 1; i >= 0; i--) {
                    //         if (!regexec(&ild->rx[i], ref->name,
                    //                      ARRAY_SIZE(matches), matches, 0))
                    //                 break;
                    // }
                    // ```
                    let Some(matches) = regexes.iter().rev().find_map(|regex| regex.exec(&name)) else {
                        continue;
                    };
                    if matches[ISLAND_MATCHES - 1].is_some() {
                        eprintln!(
                            "warning: island regex from config has too many capture groups (max={})",
                            ISLAND_MATCHES - 2
                        );
                    }
                    // Every group that took part, joined with `-`; an empty
                    // match still contributes its (empty) piece.
                    let mut island_name: Vec<u8> = Vec::new();
                    for (so, eo) in matches[1..].iter().flatten() {
                        if !island_name.is_empty() {
                            island_name.push(b'-');
                        }
                        island_name.extend_from_slice(&name[*so..*eo]);
                    }
                    // `add_ref_to_island()` (delta-islands.c:372-391): the
                    // island's hash is the wrapping sum of the first eight bytes
                    // of each tip, read as a native-endian `uint64_t`.
                    let at = *by_name.entry(island_name.clone()).or_insert_with(|| {
                        names.push(island_name);
                        islands.push(RemoteIsland {
                            hash: 0,
                            oids: Vec::new(),
                        });
                        islands.len() - 1
                    });
                    let bytes: [u8; 8] = id.as_bytes()[..8].try_into().expect("8 bytes");
                    islands[at].hash = islands[at].hash.wrapping_add(u64::from_ne_bytes(bytes));
                    islands[at].oids.push(id.detach());
                }
            }
        }
    }

    // `deduplicate_islands()` (delta-islands.c:449-482): the islands in
    // `kh_foreach_value()` order, each later one carrying an earlier one's hash
    // dropped.
    let mut list: Vec<usize> = khash_str_order(&names);
    let mut reference = 0;
    while reference + 1 < list.len() {
        let hash = islands[list[reference]].hash;
        let mut kept: Vec<usize> = list[..=reference].to_vec();
        kept.extend(list[reference + 1..].iter().copied().filter(|&at| islands[at].hash != hash));
        list = kept;
        reference += 1;
    }
    state.words = list.len() / 32 + 1;
    // `get_core_island()`: looked up by name, then recognised by hash.
    let core_hash = state
        .core_island_name
        .as_deref()
        .and_then(|name| by_name.get(name.as_bytes()))
        .map(|&at| islands[at].hash);
    for &at in &list {
        state.mark_remote_island_1(repo, &islands[at], core_hash == Some(islands[at].hash));
    }

    if progress {
        crate::progress::write_stderr(format!("Marked {} islands, done.\n", state.island_counter).as_bytes());
    }
    Ok(state)
}

/// `regmatch_t matches[16]` in `find_island_for_ref()` (delta-islands.c:402):
/// the whole match and fifteen groups, the last of which only exists to tell a
/// regex with too many groups apart.
const ISLAND_MATCHES: usize = 16;

/// A regex compiled by the C library's `regcomp(REG_EXTENDED)`, which is what
/// `island_config_callback()` uses: POSIX leftmost-longest matching decides
/// which text each group captures, and a pattern the library refuses is the
/// one git dies over.
pub(crate) struct PosixRegex(Box<libc::regex_t>);

impl PosixRegex {
    pub(crate) fn extended(pattern: &str) -> Option<Self> {
        let pattern = std::ffi::CString::new(pattern.split('\0').next().unwrap_or_default()).ok()?;
        // SAFETY: `regex_t` is plain data that `regcomp()` initialises in place;
        // it is boxed so the address the library may have recorded stays put.
        unsafe {
            let mut regex: Box<libc::regex_t> = Box::new(std::mem::zeroed());
            if libc::regcomp(&mut *regex, pattern.as_ptr(), libc::REG_EXTENDED) != 0 {
                return None;
            }
            Some(PosixRegex(regex))
        }
    }

    /// `!regexec(&rx, text, 0, NULL, 0)`: whether the pattern matches anywhere in
    /// `text`, which is read as the C string it would be.
    pub(crate) fn is_match(&self, text: &[u8]) -> bool {
        let text = text.split(|&b| b == 0).next().unwrap_or_default();
        self.exec(text).is_some()
    }

    /// `regexec(&rx, name, ARRAY_SIZE(matches), matches, 0)`: the byte range of
    /// the match and of each group, `None` for a group that took no part
    /// (`rm_so == -1`), or `None` overall when the name does not match.
    fn exec(&self, name: &[u8]) -> Option<[Option<(usize, usize)>; ISLAND_MATCHES]> {
        let name = std::ffi::CString::new(name.to_vec()).ok()?;
        // SAFETY: the regex was compiled by `regcomp()` and `matches` has room
        // for exactly the number of entries passed.
        let mut matches: [libc::regmatch_t; ISLAND_MATCHES] = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::regexec(&*self.0, name.as_ptr(), ISLAND_MATCHES, matches.as_mut_ptr(), 0) };
        if rc != 0 {
            return None;
        }
        let mut out = [None; ISLAND_MATCHES];
        for (slot, m) in out.iter_mut().zip(&matches) {
            if m.rm_so >= 0 && m.rm_eo >= m.rm_so {
                *slot = Some((m.rm_so as usize, m.rm_eo as usize));
            }
        }
        Some(out)
    }
}

impl Drop for PosixRegex {
    fn drop(&mut self) {
        // SAFETY: only a successfully compiled regex is ever wrapped.
        unsafe { libc::regfree(&mut *self.0) }
    }
}

/// The order `kh_foreach()` visits a `kh_str_t` built by `kh_put_str()` of
/// `keys` in order (khash.h): ascending bucket index over the open-addressed
/// table, which starts empty, grows to four buckets on the first put and
/// doubles once 77% full, relocating in place with khash's kick-out.
///
/// Returns indices into `keys`; the keys are distinct.
fn khash_str_order(keys: &[Vec<u8>]) -> Vec<usize> {
    /// `__ac_X31_hash_string()`, over `char` as the platform signs it.
    fn x31(key: &[u8]) -> u32 {
        let mut bytes = key.iter().map(|&b| b as std::ffi::c_char as u32);
        let Some(mut h) = bytes.next() else { return 0 };
        if h != 0 {
            for c in bytes {
                h = (h << 5).wrapping_sub(h).wrapping_add(c);
            }
        }
        h
    }

    // `slots[i]` is the key in bucket `i`; with no deletions, "empty" is the
    // only other state a bucket can be in.
    let mut slots: Vec<Option<usize>> = Vec::new();
    let mut upper_bound = 0usize;
    for (key, bytes) in keys.iter().enumerate() {
        // `if (h->n_occupied >= h->upper_bound)`: grow first, then place.
        let size = slots.iter().flatten().count();
        if size >= upper_bound {
            let new_buckets = (slots.len() + 1).next_power_of_two().max(4);
            // `kh_resize()`'s rehash (khash.h), in place: each bucket in
            // ascending order hands its key to the new geometry, and a key
            // landing on a bucket whose old occupant has not moved yet kicks
            // that occupant out to be placed next.
            let old_len = slots.len();
            slots.resize(new_buckets, None);
            let mut moved = vec![false; old_len];
            let mut taken = vec![false; new_buckets];
            let mask = new_buckets - 1;
            for j in 0..old_len {
                if moved[j] {
                    continue;
                }
                let Some(mut carried) = slots[j] else { continue };
                moved[j] = true;
                slots[j] = None;
                loop {
                    let mut i = x31(&keys[carried]) as usize & mask;
                    let mut step = 0;
                    while taken[i] {
                        step += 1;
                        i = (i + step) & mask;
                    }
                    taken[i] = true;
                    if i < old_len && !moved[i] && slots[i].is_some() {
                        let kicked = slots[i].replace(carried).expect("occupied");
                        moved[i] = true;
                        carried = kicked;
                    } else {
                        slots[i] = Some(carried);
                        break;
                    }
                }
            }
            upper_bound = (new_buckets as f64 * 0.77 + 0.5) as usize;
        }
        // `kh_put()`'s probe: the first empty bucket along the quadratic path.
        let mask = slots.len() - 1;
        let mut i = x31(bytes) as usize & mask;
        let mut step = 0;
        while slots[i].is_some() {
            step += 1;
            i = (i + step) & mask;
        }
        slots[i] = Some(key);
    }
    slots.into_iter().flatten().collect()
}

impl IslandMarks {
    /// `island_bitmap_set()` on `create_or_get_island_marks()`.
    fn set_bit(&mut self, id: ObjectId, bit: u32) {
        let words = self.words;
        let marks = self.marks.entry(id).or_insert_with(|| vec![0; words]);
        marks[bit as usize / 32] |= 1 << (bit % 32);
    }

    /// `set_island_marks()` (delta-islands.c:161-188): OR `marks` into the
    /// object's bitmap, creating it when the object has none. git shares the
    /// bitmap copy-on-write; the bits are the same.
    fn set_island_marks(&mut self, id: ObjectId, marks: &[u32]) {
        let words = self.words;
        let target = self.marks.entry(id).or_insert_with(|| vec![0; words]);
        for (word, bits) in target.iter_mut().zip(marks) {
            *word |= bits;
        }
    }

    /// `mark_remote_island_1()` (delta-islands.c:190-224): set this island's
    /// bit on each tip `parse_object()` can read, and on everything a tag tip
    /// peels through.
    fn mark_remote_island_1(&mut self, repo: &gix::Repository, island: &RemoteIsland, is_core_island: bool) {
        let bit = self.island_counter;
        for &tip in &island.oids {
            let Ok(object) = repo.find_object(tip) else { continue };
            self.set_bit(tip, bit);
            // ```c
            // /* If it was a tag, also make sure we hit the underlying object. */
            // while (obj && obj->type == OBJ_TAG) {
            //         obj = ((struct tag *)obj)->tagged;
            //         if (obj) {
            //                 parse_object(r, &obj->oid);
            //                 marks = create_or_get_island_marks(obj);
            //                 island_bitmap_set(marks, island_counter);
            //         }
            // }
            // ```
            let mut kind = object.kind;
            let mut data = object.detach();
            while kind == gix::object::Kind::Tag {
                let Ok(target) = gix::objs::TagRefIter::from_bytes(&data.data, repo.object_hash()).target_id() else { break };
                self.set_bit(target, bit);
                let Ok(next) = repo.find_object(target) else { break };
                kind = next.kind;
                data = next.detach();
            }
        }
        if is_core_island {
            self.island_counter_core = self.island_counter;
        }
        self.island_counter += 1;
    }

    /// `propagate_island_marks()` (delta-islands.c:502-516), which `show_commit()`
    /// calls for every commit the traversal shows (builtin/pack-objects.c:4419-4420):
    /// a marked commit passes its marks to its tree and to every parent.
    ///
    /// The traversal runs under `--topo-order` when islands are on
    /// (builtin/pack-objects.c:5440-5441), so a commit is shown only after every
    /// child that could mark it.
    fn propagate_island_marks(&mut self, repo: &gix::Repository, commit: ObjectId) {
        let Some(root_marks) = self.marks.get(&commit).cloned() else { return };
        let Ok(commit) = repo.find_commit(commit) else { return };
        if let Ok(tree) = commit.tree_id() {
            self.set_island_marks(tree.detach(), &root_marks);
        }
        for parent in commit.parent_ids() {
            self.set_island_marks(parent.detach(), &root_marks);
        }
    }

    /// `resolve_tree_islands()` (delta-islands.c:239-310): every tree in the
    /// pack list, shallowest first, passes its marks to every entry but a
    /// gitlink. Shallow first so that a subtree several trees share has all of
    /// their marks before it hands them on.
    ///
    /// The order is `QSORT(todo, nr, tree_depth_compare)` through the platform
    /// `qsort()`, which is what decides between trees of equal depth.
    fn resolve_tree_islands(
        &mut self,
        repo: &gix::Repository,
        progress: bool,
        objects: &[pack::data::output::delta::Object],
        depths: &[u32],
    ) -> Result<()> {
        #[repr(C)]
        struct Todo {
            at: usize,
            depth: u32,
        }
        unsafe extern "C" fn tree_depth_compare(a: *const libc::c_void, b: *const libc::c_void) -> libc::c_int {
            // SAFETY: `qsort()` hands back pointers into the `todo` array.
            let (a, b) = unsafe { (&*a.cast::<Todo>(), &*b.cast::<Todo>()) };
            // `return todo_a->depth - todo_b->depth;`, unsigned arithmetic
            // narrowed to the `int` the comparator returns.
            a.depth.wrapping_sub(b.depth) as libc::c_int
        }

        let mut todo: Vec<Todo> = objects
            .iter()
            .enumerate()
            .filter(|(_, object)| object.kind == gix::object::Kind::Tree)
            .map(|(at, _)| Todo { at, depth: depths[at] })
            .collect();
        // `sane_qsort()` skips the call for fewer than two elements.
        if todo.len() > 1 {
            // SAFETY: `todo` is a live, initialised array of `Todo` of the stated
            // length and element size; the comparator only reads two of them.
            unsafe {
                libc::qsort(
                    todo.as_mut_ptr().cast::<libc::c_void>(),
                    todo.len(),
                    std::mem::size_of::<Todo>(),
                    Some(tree_depth_compare),
                );
            }
        }

        let mut meter = crate::progress::Meter::counted("Propagating island marks", todo.len(), progress);
        let mut buf = Vec::new();
        for (i, item) in todo.iter().enumerate() {
            let id = objects[item.at].id;
            // An unmarked tree is skipped before `display_progress(progress_state,
            // i+1)`, so the closing line shows the last marked tree's count.
            let Some(root_marks) = self.marks.get(&id).cloned() else { continue };
            let entries: Vec<ObjectId> = match repo.objects.find(&id, &mut buf) {
                Ok((object, _)) if object.kind == gix::object::Kind::Tree => {
                    match gix::objs::TreeRef::from_bytes(object.data, repo.object_hash()) {
                        Ok(tree) => tree
                            .entries
                            .iter()
                            .filter(|entry| !entry.mode.is_commit())
                            .map(|entry| entry.oid.to_owned())
                            .collect(),
                        Err(_) => crate::git_fatal!("bad tree object {id}"),
                    }
                }
                _ => crate::git_fatal!("bad tree object {id}"),
            };
            for entry in entries {
                self.set_island_marks(entry, &root_marks);
            }
            meter.set(i + 1);
        }
        meter.stop("done");
        Ok(())
    }

    /// The marks of `objects`, indexed like them, for the delta search.
    fn for_objects(&self, objects: &[pack::data::output::delta::Object]) -> pack::data::output::delta::Islands {
        pack::data::output::delta::Islands {
            marks: objects
                .iter()
                .map(|object| self.marks.get(&object.id).map(|marks| std::sync::Arc::from(&marks[..])))
                .collect(),
            qsort: Some(platform_qsort),
        }
    }

    /// `compute_pack_layers()` (delta-islands.c:534-556): with `pack.islandCore`
    /// set, the objects the core island reaches are written as layer 0 and
    /// everything else as layer 1; without it there is one layer and `None`.
    fn compute_pack_layers(&self, objects: &[pack::data::output::delta::Object]) -> Option<Vec<u8>> {
        self.core_island_name.as_ref()?;
        let core = self.island_counter_core as usize;
        Some(
            objects
                .iter()
                .map(|object| match self.marks.get(&object.id) {
                    Some(marks) if marks[core / 32] & (1 << (core % 32)) != 0 => 0,
                    _ => 1,
                })
                .collect(),
        )
    }
}

/// `QSORT(delta_list, n, type_size_sort)` (builtin/pack-objects.c:3682) as git
/// makes the call: the C library's `qsort()` over an array of pointers, one per
/// entry, so the algorithm sees the same element count and the same answers
/// from the comparator. With islands that is what decides the order, since
/// `island_delta_cmp()` puts each of two objects on unrelated islands ahead of
/// the other.
pub(super) fn platform_qsort(list: &mut [usize], cmp: &dyn Fn(usize, usize) -> std::cmp::Ordering) {
    struct Entry<'a> {
        at: usize,
        cmp: &'a dyn Fn(usize, usize) -> std::cmp::Ordering,
    }

    unsafe extern "C" fn compare(a: *const libc::c_void, b: *const libc::c_void) -> libc::c_int {
        // SAFETY: `qsort()` hands back pointers into the array of entry pointers
        // below, each naming an `Entry` that outlives the call.
        let (a, b) = unsafe { (&**a.cast::<*const Entry<'_>>(), &**b.cast::<*const Entry<'_>>()) };
        (a.cmp)(a.at, b.at) as libc::c_int
    }

    // `sane_qsort()` skips the call for fewer than two elements.
    if list.len() < 2 {
        return;
    }
    let entries: Vec<Entry<'_>> = list.iter().map(|&at| Entry { at, cmp }).collect();
    let mut sorted: Vec<*const Entry<'_>> = entries.iter().map(std::ptr::from_ref).collect();
    // SAFETY: `sorted` is a live, initialised array of pointers of the stated
    // length and element size, each pointing into `entries`, which stays alive
    // and unmoved until the loop below has read them back.
    unsafe {
        libc::qsort(
            sorted.as_mut_ptr().cast::<libc::c_void>(),
            sorted.len(),
            std::mem::size_of::<*const Entry<'_>>(),
            Some(compare),
        );
    }
    for (slot, entry) in list.iter_mut().zip(&sorted) {
        // SAFETY: as above.
        *slot = unsafe { (**entry).at };
    }
}

/// `oe_tree_depth()` for every entry of `objects`: the depth `record_tree_depth()`
/// (builtin/pack-objects.c:2750-2764) took from the name `show_object()` was
/// handed — zero for a root tree, one more per path component.
///
/// The names are recovered by replaying the traversal's tree walk: `objects` is
/// in the order the traversal showed them, so each tree not yet reached from
/// an earlier one is a root `traverse_non_commits()` took from `pending` at
/// depth zero, and its subtrees are reached depth-first in entry order with
/// everything already shown skipped, as `process_tree()` does. Anything the
/// walk never names keeps the zero `CALLOC_ARRAY()` leaves.
fn island_tree_depths(repo: &gix::Repository, objects: &[pack::data::output::delta::Object]) -> Vec<u32> {
    fn walk(
        repo: &gix::Repository,
        id: ObjectId,
        depth: u32,
        position: &std::collections::HashMap<ObjectId, usize>,
        seen: &mut HashSet<ObjectId>,
        depths: &mut [u32],
    ) {
        if let Some(&at) = position.get(&id) {
            depths[at] = depth;
        }
        let mut buf = Vec::new();
        let Ok((object, _)) = repo.objects.find(&id, &mut buf) else { return };
        let Ok(tree) = gix::objs::TreeRef::from_bytes(object.data, repo.object_hash()) else {
            return;
        };
        let entries: Vec<(ObjectId, bool)> = tree
            .entries
            .iter()
            .filter(|entry| !entry.mode.is_commit())
            .map(|entry| (entry.oid.to_owned(), entry.mode.is_tree()))
            .collect();
        for (child, is_tree) in entries {
            if seen.insert(child) && is_tree {
                walk(repo, child, depth + 1, position, seen, depths);
            }
        }
    }

    let position: std::collections::HashMap<ObjectId, usize> = objects
        .iter()
        .enumerate()
        .filter(|(_, object)| !object.preferred_base)
        .map(|(at, object)| (object.id, at))
        .collect();
    let mut depths = vec![0u32; objects.len()];
    let mut seen: HashSet<ObjectId> = HashSet::new();
    for object in objects {
        if object.preferred_base {
            continue;
        }
        if object.kind != gix::object::Kind::Tree {
            seen.insert(object.id);
            continue;
        }
        if seen.insert(object.id) {
            walk(repo, object.id, 0, &position, &mut seen, &mut depths);
        }
    }
    depths
}

/// Whether a `.bitmap` accompanies the pack, and what goes in it.
///
/// git resolves these in `git_pack_config()`; `write` on top of that is the
/// `-b`/`--write-bitmap-index` flag or `repack.writeBitmaps`, depending on which
/// command is asking.
#[derive(Debug, Clone, Default)]
pub(crate) struct BitmapOptions {
    /// Write a `.bitmap` at all.
    pub(crate) write: bool,
    /// `pack.writeBitmapHashCache`, on by default in git.
    pub(crate) hash_cache: bool,
    /// `pack.writeBitmapLookupTable`, off by default in git.
    pub(crate) lookup_table: bool,
    /// `pack.preferBitmapTips`: ref prefixes whose tips are pulled into the
    /// selection ahead of whatever the spacing rule would otherwise pick.
    pub(crate) preferred_tips: Vec<String>,
    /// `bitmapPseudoMerge.<name>.*`: the groups that batch un-bitmapped ref tips
    /// into shared bitmaps. Empty means the `.bitmap` carries no pseudo-merge
    /// section at all, which is git's default.
    pub(crate) pseudo_merges: Vec<PseudoMergeGroup>,
}

impl BitmapOptions {
    /// The `pack.*` half, with git's defaults. `write` is left to the caller.
    pub(crate) fn from_repo(repo: &gix::Repository) -> Self {
        let snapshot = repo.config_snapshot();
        BitmapOptions {
            write: false,
            hash_cache: snapshot.boolean("pack.writeBitmapHashCache").unwrap_or(true),
            lookup_table: snapshot.boolean("pack.writeBitmapLookupTable").unwrap_or(false),
            preferred_tips: snapshot
                .strings("pack.preferBitmapTips")
                .map(|values| values.iter().map(|v| v.to_string()).collect())
                .unwrap_or_default(),
            pseudo_merges: load_pseudo_merges_from_config(repo),
        }
    }
}

/// One `bitmapPseudoMerge.<name>.*` section; git's `struct pseudo_merge_group`.
///
/// The defaults are `pseudo_merge_group_init()`'s.
#[derive(Debug, Clone)]
pub(crate) struct PseudoMergeGroup {
    /// `.pattern`, anchored at the start of a ref name because git anchors it —
    /// it prepends a `^` to any value that does not already open with one.
    pattern: regex::Regex,
    /// `.decay`, the exponent `k` in the `f(n) = C * n^-k` series that sizes
    /// each successive unstable merge, so a larger value front-loads them.
    decay: f64,
    /// `.maxMerges`, the ceiling on how many merges the unstable half produces.
    max_merges: u32,
    /// `.sampleRate`, the fraction of eligible unstable tips that actually
    /// become parents. One in `1/sampleRate`, counted by position.
    sample_rate: f64,
    /// `.threshold`: a tip committed after this is too new to be worth merging
    /// at all, since it is still likely to be walked directly.
    threshold: i64,
    /// `.stableThreshold`: a tip committed before this is unlikely to move
    /// again, so it goes into a fixed-size merge that stays valid across
    /// repacks instead of a decaying one.
    stable_threshold: i64,
    /// `.stableSize`, how many tips one stable merge takes.
    stable_size: u32,
}

/// git's `MIN_PSEUDO_MERGE_SIZE`: below this the group stops decaying and takes
/// everything that is left in one merge.
const MIN_PSEUDO_MERGE_SIZE: usize = 8;

/// git's `load_pseudo_merges_from_config()`.
///
/// # Deliberate departure from git
///
/// Five things take the whole of git's `pack-objects` down with an exit of 128:
/// a group with no pattern, a pattern that will not compile, a `threshold`
/// older than the group's own `stableThreshold`, an unparseable timestamp, and
/// a value that is not a number where one is wanted. Here each is reported with
/// git's wording and then drops its group, which costs the pack that group's
/// pseudo-merges and nothing else. Dropping rather than defaulting is the point: a mistyped threshold must not quietly
/// become the built-in one and fill the file with merges nobody asked for.
///
/// The out-of-range numeric values are not in that set. git only warns about
/// those and carries on with the default, and so does this.
fn load_pseudo_merges_from_config(repo: &gix::Repository) -> Vec<PseudoMergeGroup> {
    /// What a group looks like before its pattern has been checked for.
    struct Partial {
        pattern: Option<regex::Regex>,
        /// Set by anything git would `die()` over, which drops the group.
        invalid: bool,
        decay: f64,
        max_merges: u32,
        sample_rate: f64,
        threshold: i64,
        stable_threshold: i64,
        stable_size: u32,
    }

    let now = std::time::SystemTime::now();
    let seconds_now = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // `DEFAULT_PSEUDO_MERGE_*`. The two thresholds are `approxidate()` calls in
    // git, so they move with the clock rather than being fixed offsets.
    let default = |pattern| Partial {
        pattern,
        invalid: false,
        decay: 1.0,
        max_merges: 64,
        sample_rate: 1.0,
        threshold: seconds_now - 7 * 24 * 60 * 60,
        stable_threshold: seconds_now - 30 * 24 * 60 * 60,
        stable_size: 512,
    };

    let snapshot = repo.config_snapshot();
    let Some(sections) = snapshot.plumbing().sections_by_name("bitmapPseudoMerge") else {
        return Vec::new();
    };

    // Insertion-ordered so that a group keeps the position its first mention
    // gave it, and later sections only overwrite values.
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Partial> = std::collections::HashMap::new();

    for section in sections {
        // git's `parse_config_key()` requires a subsection; `bitmapPseudoMerge.decay`
        // with no name in between matches nothing.
        let Some(subsection) = section.header().subsection_name() else {
            continue;
        };
        if subsection.is_empty() {
            continue;
        }
        let name = subsection.to_string();
        if !groups.contains_key(&name) {
            order.push(name.clone());
            groups.insert(name.clone(), default(None));
        }
        let group = groups.get_mut(&name).expect("just inserted");

        let value = |key: &str| section.value(key).map(|v| v.to_string());
        // git names the variable back at the user through `parse_config_key()`,
        // which has already lowered the section and the key while leaving the
        // subsection alone.
        let var = |key: &str| format!("bitmappseudomerge.{name}.{}", key.to_lowercase());
        let bad_number = |raw: &str, key: &str| {
            eprintln!("fatal: bad numeric config value '{raw}' for '{}'", var(key));
        };

        if let Some(raw) = value("pattern") {
            // git prepends the anchor itself unless the value carries one.
            let anchored = if raw.starts_with('^') { raw.clone() } else { format!("^{raw}") };
            match regex::Regex::new(&anchored) {
                Ok(re) => group.pattern = Some(re),
                Err(_) => {
                    // git's `die()` here prints `sub` with `%s` rather than
                    // `%.*s`, so the subsection runs on into the key it was
                    // parsed out of and the name comes out as `<name>.pattern`.
                    eprintln!("fatal: failed to load pseudo-merge regex for {name}.pattern: '{anchored}'");
                    group.pattern = None;
                    group.invalid = true;
                }
            }
        }
        if let Some(raw) = value("decay") {
            match raw.parse::<f64>() {
                Ok(decay) if decay >= 0.0 => group.decay = decay,
                Ok(_) => {
                    eprintln!("warning: {} must be non-negative, using default", var("decay"));
                    group.decay = 1.0;
                }
                Err(_) => {
                    bad_number(&raw, "decay");
                    group.invalid = true;
                }
            }
        }
        if let Some(raw) = value("sampleRate") {
            match raw.parse::<f64>() {
                Ok(rate) if rate > 0.0 && rate <= 1.0 => group.sample_rate = rate,
                Ok(_) => {
                    eprintln!(
                        "warning: {} must be between 0 (exclusive) and 1, using default",
                        var("sampleRate")
                    );
                    group.sample_rate = 1.0;
                }
                Err(_) => {
                    bad_number(&raw, "sampleRate");
                    group.invalid = true;
                }
            }
        }
        if let Some(raw) = value("threshold") {
            match parse_expiry_date(&raw) {
                Some(at) => group.threshold = at,
                None => {
                    eprintln!("error: '{raw}' for '{}' is not a valid timestamp", var("threshold"));
                    group.invalid = true;
                }
            }
        }
        if let Some(raw) = value("maxMerges") {
            match raw.parse::<i64>() {
                Ok(max) if max >= 0 => group.max_merges = max.min(i64::from(u32::MAX)) as u32,
                Ok(_) => {
                    eprintln!("warning: {} must be non-negative, using default", var("maxMerges"));
                    group.max_merges = 64;
                }
                Err(_) => {
                    bad_number(&raw, "maxMerges");
                    group.invalid = true;
                }
            }
        }
        if let Some(raw) = value("stableThreshold") {
            match parse_expiry_date(&raw) {
                Some(at) => group.stable_threshold = at,
                None => {
                    eprintln!("error: '{raw}' for '{}' is not a valid timestamp", var("stableThreshold"));
                    group.invalid = true;
                }
            }
        }
        if let Some(raw) = value("stableSize") {
            match raw.parse::<i64>() {
                Ok(size) if size > 0 => group.stable_size = size.min(i64::from(u32::MAX)) as u32,
                Ok(_) => {
                    eprintln!("warning: {} must be positive, using default", var("stableSize"));
                    group.stable_size = 512;
                }
                Err(_) => {
                    bad_number(&raw, "stableSize");
                    group.invalid = true;
                }
            }
        }
    }

    let mut out = Vec::new();
    for name in order {
        let partial = groups.remove(&name).expect("named on the way in");
        if partial.invalid {
            continue;
        }
        let Some(pattern) = partial.pattern else {
            eprintln!("fatal: pseudo-merge group '{name}' missing required pattern");
            continue;
        };
        if partial.threshold < partial.stable_threshold {
            eprintln!("fatal: pseudo-merge group '{name}' has unstable threshold before stable one");
            continue;
        }
        out.push(PseudoMergeGroup {
            pattern,
            decay: partial.decay,
            max_merges: partial.max_merges,
            sample_rate: partial.sample_rate,
            threshold: partial.threshold,
            stable_threshold: partial.stable_threshold,
            stable_size: partial.stable_size,
        });
    }
    out
}

// git's `parse_expiry_date()` (date.c:957), which `--unpack-unreachable` and
// `--cruft-expiration` both take (`builtin/pack-objects.c:4981`). Shared with every other
// expiry option; `1.week.ago` needs no rewriting, since approxidate's own tokenizer treats
// every non-alphanumeric byte as a separator.
use crate::date::parse_expiry_date;

/// The `.bitmap` for a freshly written pack, or `None` when one cannot be
/// written.
///
/// git's `bitmap_writer_*` sequence, in the order `write_pack_file()` runs it:
/// build the four type bitmaps over the pack, select the commits worth an entry,
/// compute each one's reachable set, and serialise. The serialising half lives in
/// [`gix_pack::data::output::bitmap`]; this is the half that needs a repository.
///
/// # Reachability, and what "cannot be written" means
///
/// A bitmap answers "which objects in this pack does commit X reach", so it is
/// only meaningful when the pack holds *every* such object. When the walk
/// reaches something the pack does not have, git warns and fails the whole
/// command; this warns with git's wording and writes no `.bitmap`, leaving a
/// pack that is correct and merely uncached.
///
/// # Deliberate departure from git
///
/// git's `bitmap_builder_init()` runs a first-parent topological walk to find
/// the *maximal* commits — the ones whose bitmaps can be shared between several
/// selected commits — and builds those too, so a selected commit's bitmap is
/// often assembled from parts rather than walked for. The set of bits each
/// selected commit ends up with is the same either way; sharing decides how much
/// walking it takes to get there. Here each selected commit is walked from, in
/// ascending date order, stopping at any commit whose bitmap is already known —
/// which is git's own `fill_bitmap_commit()` short-circuit and recovers most of
/// the sharing on a linear history.
pub(crate) fn bitmap_file(
    repo: &gix::Repository,
    packed: &Packed,
    options: &BitmapOptions,
) -> Option<Vec<u8>> {
    if packed.entries.is_empty() {
        return None;
    }

    // The two coordinate systems a `.bitmap` uses: bits address pack positions
    // (offset order, which is how `packed.entries` was built), entry headers and
    // the hash cache address index positions (object id order).
    let pack_order: Vec<ObjectId> = packed.entries.iter().map(|entry| entry.id).collect();
    let mut by_oid: Vec<&PackedEntry> = packed.entries.iter().collect();
    by_oid.sort_unstable_by_key(|entry| entry.id);
    let index_position: std::collections::HashMap<ObjectId, u32> = by_oid
        .iter()
        .enumerate()
        .map(|(at, entry)| (entry.id, at as u32))
        .collect();

    let kinds: Vec<gix::object::Kind> = packed.entries.iter().map(|entry| entry.kind).collect();
    let name_hashes: Vec<u32> = by_oid.iter().map(|entry| entry.name_hash).collect();

    // git's `indexed_commits`: every commit in the object list, newest first.
    let preferred = preferred_tip_commits(repo, &options.preferred_tips);
    let mut commits: Vec<(ObjectId, i64, bool, bool)> = Vec::new();
    for entry in &packed.entries {
        if entry.kind != gix::object::Kind::Commit {
            continue;
        }
        let Ok(commit) = repo.find_commit(entry.id) else {
            continue;
        };
        let date = walk_date(&commit);
        let merge = commit.parent_ids().count() > 1;
        commits.push((entry.id, date, merge, preferred.contains(&entry.id)));
    }
    commits.sort_by(|a, b| b.1.cmp(&a.1));
    if commits.is_empty() {
        return None;
    }

    build_bitmap(
        repo,
        &packed.id,
        &pack_order,
        &kinds,
        &name_hashes,
        &index_position,
        &commits,
        options,
    )
}

/// The half of a `.bitmap` that is the same for a pack and for a multi-pack
/// index, given both coordinate systems spelled out.
///
/// A single-pack bitmap addresses its bits by *pack position* (offset order)
/// and its entry headers by *index position* (object id order). A multi-pack
/// bitmap addresses its bits by the MIDX's pseudo-pack order —
/// `midx_pack_order_cmp()`, which is `(preferred-demoted pack, offset)` — and
/// its entry headers by the MIDX's lexicographic order. The two callers differ
/// in nothing else, which is why git runs one `bitmap_writer_*` sequence for
/// both (`write_midx_bitmap()`, midx-write.c:881-952, v2.55.0, and
/// `write_pack_file()`).
///
/// `pack_order` is the object ids in bit order, `kinds` is indexed the same way,
/// `name_hashes` and `index_position` address the entry-header order, and
/// `commits` is the candidate list in the order git's `indexed_commits` holds it,
/// which is sorted here the way `bitmap_writer_select_commits()` sorts it.
#[expect(clippy::too_many_arguments)]
pub(crate) fn build_bitmap(
    repo: &gix::Repository,
    checksum: &gix::hash::oid,
    pack_order: &[ObjectId],
    kinds: &[gix::object::Kind],
    name_hashes: &[u32],
    index_position: &std::collections::HashMap<ObjectId, u32>,
    commits: &[(ObjectId, i64, bool, bool)],
    options: &BitmapOptions,
) -> Option<Vec<u8>> {
    use pack::data::output::bitmap;

    // No candidate commits is not a failure: `bitmap_writer_select_commits()`
    // selects none and `bitmap_writer_finish()` still writes the type bitmaps
    // (pack-bitmap-write.c:1045-1060), which is what a MIDX bitmap over an empty
    // `--refs-snapshot` is on stock. [`bitmap_file`] keeps its own refusal.
    if pack_order.is_empty() {
        return None;
    }
    let pack_position: std::collections::HashMap<ObjectId, u32> = pack_order
        .iter()
        .enumerate()
        .map(|(at, id)| (*id, at as u32))
        .collect();

    // `QSORT(indexed_commits, indexed_commits_nr, date_compare)` opens
    // `bitmap_writer_select_commits()` (pack-bitmap-write.c:1045-1051).
    let commit_dates: Vec<i64> = commits.iter().map(|(_, date, _, _)| *date).collect();
    let indexed: Vec<(ObjectId, i64, bool, bool)> = qsort_by_date(&commit_dates, DateOrder::NewestFirst)
        .into_iter()
        .map(|at| commits[at])
        .collect();
    let selected_ids = select_commits(&indexed);

    // `compute_xor_offsets()` puts the selected commits in ascending date order
    // with `QSORT(writer->selected, nr, bitmapped_commit_date_cmp)`
    // (pack-bitmap-write.c:344-353), the order the entries are written in; and
    // walking oldest first is also most likely to run into an ancestor whose
    // bitmap has already been computed. `bitmap::write` sorts by date again,
    // stably, which leaves this order as it is.
    let dates: std::collections::HashMap<ObjectId, i64> =
        commits.iter().map(|(id, date, _, _)| (*id, *date)).collect();
    let selected_dates: Vec<i64> = selected_ids.iter().map(|id| dates.get(id).copied().unwrap_or(0)).collect();
    let order: Vec<ObjectId> = if selected_ids.len() > 1 {
        qsort_by_date(&selected_dates, DateOrder::OldestFirst)
            .into_iter()
            .map(|at| selected_ids[at])
            .collect()
    } else {
        selected_ids.clone()
    };

    let words = pack_order.len().div_ceil(64);
    let mut computed: std::collections::HashMap<ObjectId, Vec<u64>> = std::collections::HashMap::new();
    for id in &order {
        let Some(reachable) = reachable_bitmap(repo, *id, words, &pack_position, &computed) else {
            return None;
        };
        computed.insert(*id, reachable);
    }

    // git's `select_pseudo_merges()` runs at the tail of commit selection, so
    // that it can tell which tips already got an entry of their own; and
    // `build_pseudo_merge_bitmaps()` runs after the entries have been built, so
    // the walks below can reuse everything already computed.
    let bitmapped: HashSet<ObjectId> = selected_ids.iter().copied().collect();
    let mut pseudo_merges: Vec<bitmap::PseudoMerge> = Vec::new();
    for parents in select_pseudo_merges(repo, &options.pseudo_merges, &pack_position, &bitmapped) {
        // git builds one bitmap by walking the synthetic merge, whose parents
        // are these commits. Walking each parent and OR-ing reaches the same
        // set, and leaves each parent memoised for the merges that follow.
        let mut reachable = vec![0u64; words];
        for parent in &parents {
            if !computed.contains_key(parent) {
                let Some(walked) = reachable_bitmap(repo, *parent, words, &pack_position, &computed) else {
                    return None;
                };
                computed.insert(*parent, walked);
            }
            for (word, bits) in reachable.iter_mut().zip(&computed[parent]) {
                *word |= bits;
            }
        }
        let mut parent_bits = vec![0u64; words];
        for parent in &parents {
            let at = pack_position[parent] as usize;
            parent_bits[at / 64] |= 1 << (at % 64);
        }
        pseudo_merges.push(bitmap::PseudoMerge {
            parents: parent_bits,
            reachable,
        });
    }

    let selected: Vec<bitmap::Commit> = order
        .iter()
        .map(|id| bitmap::Commit {
            index_position: index_position[id],
            date: dates.get(id).copied().unwrap_or(0),
            reachable: computed.remove(id).expect("just computed"),
        })
        .collect();

    bitmap::write(
        repo.object_hash(),
        checksum,
        kinds,
        name_hashes,
        selected,
        &pseudo_merges,
        bitmap::Options {
            hash_cache: options.hash_cache,
            lookup_table: options.lookup_table,
        },
    )
    .ok()
}

/// The ref tips a group matched, split by how likely they are to move; git's
/// `struct pseudo_merge_matches`.
#[derive(Default)]
struct PseudoMergeMatches {
    /// Committed before `stableThreshold`. These go into fixed-size merges,
    /// which the next repack can reproduce byte for byte and reuse.
    stable: Vec<(ObjectId, i64)>,
    /// Committed after `stableThreshold` but before `threshold`, and carrying no
    /// bitmap of their own. These go into the decaying merges.
    unstable: Vec<(ObjectId, i64)>,
}

/// git's `select_pseudo_merges()`: match every ref against every group, split
/// the matches by age, and partition each split into merges.
///
/// Returns one parent list per merge, in the order the merges are written.
/// `bitmapped` is the set of commits that already got an entry of their own,
/// git's `bitmap_writer_has_bitmapped_object_id()`; a tip in there is not worth
/// batching, since a reader will find its exact bitmap anyway.
///
/// # Deliberate departure from git
///
/// git holds a group's matches in a `strmap` and walks it with
/// `strmap_for_each_entry()`, so the order the capture-group names are
/// partitioned in is hash order and varies with the names present. This walks
/// them in sorted order, which is the same set of merges in a fixed sequence.
fn select_pseudo_merges(
    repo: &gix::Repository,
    groups: &[PseudoMergeGroup],
    pack_position: &std::collections::HashMap<ObjectId, u32>,
    bitmapped: &HashSet<ObjectId>,
) -> Vec<Vec<ObjectId>> {
    if groups.is_empty() {
        return Vec::new();
    }

    let mut matched: Vec<std::collections::BTreeMap<String, PseudoMergeMatches>> =
        groups.iter().map(|_| Default::default()).collect();

    let Ok(platform) = repo.references() else {
        return Vec::new();
    };
    let Ok(all) = platform.all() else {
        return Vec::new();
    };
    for reference in all.flatten() {
        let name = reference.name().as_bstr().to_string();
        let mut reference = reference;
        // git peels the ref first, since it is the commit a tag points at that
        // can be a merge parent, not the tag object.
        let Ok(id) = reference.peel_to_id_in_place() else {
            continue;
        };
        let id = id.detach();
        // git's `packlist_find()`: a tip the pack does not hold cannot be one.
        if !pack_position.contains_key(&id) {
            continue;
        }
        let Ok(commit) = repo.find_commit(id) else {
            continue;
        };
        let date = walk_date(&commit);
        let has_bitmap = bitmapped.contains(&id);

        for (group, matches) in groups.iter().zip(&mut matched) {
            let Some(captures) = group.pattern.captures(&name) else {
                continue;
            };
            // git hands `regexec()` sixteen capture slots and joins every one
            // that matched with a dash, so `refs/heads/(.*)/(.*)` buckets by
            // both halves at once. The whole-match slot is skipped only when the
            // pattern brought groups of its own.
            if captures.len() > 15 && captures.get(15).is_some() {
                eprintln!("warning: pseudo-merge regex from config has too many capture groups (max=14)");
            }
            let first = usize::from(captures.len() > 1);
            let bucket = (first..captures.len().min(16))
                .filter_map(|at| captures.get(at))
                .map(|group| group.as_str())
                .collect::<Vec<_>>()
                .join("-");

            let entry = matches.entry(bucket).or_default();
            if date <= group.stable_threshold {
                entry.stable.push((id, date));
            } else if date <= group.threshold && !has_bitmap {
                entry.unstable.push((id, date));
            }
        }
    }

    let mut out = Vec::new();
    for (group, matches) in groups.iter().zip(&mut matched) {
        for entry in matches.values_mut() {
            // git's `sort_pseudo_merge_matches()`: oldest first, so that the
            // merges a repack reproduces stay aligned as history grows.
            entry.stable.sort_by_key(|(_, date)| *date);
            entry.unstable.sort_by_key(|(_, date)| *date);
            partition_pseudo_merges(group, entry, &mut out);
        }
    }
    out
}

/// git's `select_pseudo_merges_1()`: cut one group's matches into merges.
///
/// The stable half is cut into equal `stableSize` slices. The unstable half is
/// cut into slices that shrink along a power series, so the newest tips — the
/// ones most likely to be asked for — land in small merges that a reader
/// satisfies easily, while old ones are swept up in bulk. Once a slice would
/// fall below [`MIN_PSEUDO_MERGE_SIZE`] the remainder goes into one final merge,
/// since a merge of two or three tips saves a reader almost nothing.
fn partition_pseudo_merges(group: &PseudoMergeGroup, matches: &PseudoMergeMatches, out: &mut Vec<Vec<ObjectId>>) {
    if matches.stable.is_empty() && matches.unstable.is_empty() {
        return;
    }

    let stable_size = (group.stable_size as usize).max(1);
    let mut stable_merges_nr = matches.stable.len() / stable_size;
    if matches.stable.len() % stable_size != 0 {
        stable_merges_nr += 1;
    }

    let mut at = 0usize;
    for _ in 0..stable_merges_nr {
        let mut parents = Vec::new();
        // git's do-while: take one, then keep taking until the running count
        // lands on a multiple of `stableSize`.
        loop {
            let Some((id, _)) = matches.stable.get(at) else {
                break;
            };
            parents.push(*id);
            at += 1;
            if at % stable_size == 0 {
                break;
            }
        }
        if !parents.is_empty() {
            out.push(parents);
        }
    }

    // git's `j % (uint32_t)(1.0 / group->sample_rate)`: one tip in every
    // `1/sampleRate`, counted by position rather than sampled at random, so two
    // runs over the same history choose the same tips.
    let stride = ((1.0 / group.sample_rate) as usize).max(1);

    let mut at = 0usize;
    for merge in 0..group.max_merges as usize {
        let size = pseudo_merge_group_size(group, matches.unstable.len(), merge);
        let end = if size < MIN_PSEUDO_MERGE_SIZE {
            matches.unstable.len()
        } else {
            at + size
        };
        let mut parents = Vec::new();
        while at < end && at < matches.unstable.len() {
            if at % stride == 0 {
                parents.push(matches.unstable[at].0);
            }
            at += 1;
        }
        if !parents.is_empty() {
            out.push(parents);
        }
        if end >= matches.unstable.len() {
            break;
        }
    }
}

/// git's `pseudo_merge_group_size()`: how many tips the `at`-th unstable merge
/// takes.
///
/// Sizes follow `f(n) = C * n^-k`, with `k` the decay and `C` scaled so that the
/// `maxMerges` sizes sum to the number of unstable tips.
fn pseudo_merge_group_size(group: &PseudoMergeGroup, unstable_nr: usize, at: usize) -> usize {
    // git's `gitexp()` declares its exponent `int` while `decay` is a `double`,
    // so C truncates at the call site and a decay of 1.5 behaves as 1. Rounding
    // here instead would size every merge differently from git.
    let decay = group.decay as i32;
    let mut scale = 0.0f64;
    for n in 0..group.max_merges {
        scale += 1.0 / gitexp(f64::from(n + 1), decay);
    }
    scale = unstable_nr as f64 / scale;
    ((scale / gitexp((at + 1) as f64, decay)) + 0.5) as usize
}

/// git's `gitexp()`: exponentiation by squaring, for a non-negative integer
/// power. `decay` is validated non-negative when it is read, so the loop always
/// terminates.
fn gitexp(mut base: f64, mut exp: i32) -> f64 {
    let mut result = 1.0;
    loop {
        if exp % 2 != 0 {
            result *= base;
        }
        exp >>= 1;
        if exp == 0 {
            break;
        }
        base *= base;
    }
    result
}

/// The commits every `pack.preferBitmapTips` prefix points at, git's
/// `for_each_preferred_bitmap_tip()` feeding `mark_bitmap_preferred_tip()`.
///
/// A prefix without a trailing slash grows one, so `refs/heads` matches
/// `refs/heads/main` but not `refs/headsfoo`. Tags are peeled, since it is the
/// commit that can carry a bitmap, not the tag object.
pub(crate) fn preferred_tip_commits(repo: &gix::Repository, prefixes: &[String]) -> HashSet<ObjectId> {
    let mut out = HashSet::new();
    for prefix in prefixes {
        let prefix = if prefix.ends_with('/') {
            prefix.clone()
        } else {
            format!("{prefix}/")
        };
        let Ok(platform) = repo.references() else { continue };
        let Ok(iter) = platform.prefixed(prefix.as_bytes()) else {
            continue;
        };
        for reference in iter.flatten() {
            let mut reference = reference;
            let Ok(id) = reference.peel_to_id_in_place() else {
                continue;
            };
            if repo.find_commit(id).is_ok() {
                out.insert(id.detach());
            }
        }
    }
    out
}

/// Which of the two date comparators [`qsort_by_date`] runs.
#[derive(Clone, Copy)]
enum DateOrder {
    /// `date_compare()` (pack-bitmap-write.c:1038-1043).
    NewestFirst,
    /// `bitmapped_commit_date_cmp()` (pack-bitmap-write.c:332-342).
    OldestFirst,
}

/// `QSORT(..., date_compare)` or `QSORT(..., bitmapped_commit_date_cmp)` over
/// commits with these dates, run through the `qsort` git runs it through; the
/// answer is the permutation, as indices into `dates`.
///
/// `QSORT` is `sane_qsort()` -> libc `qsort` (git-compat-util.h), which is not
/// stable, and commits sharing a committer date tie under both comparators, so
/// the order libc leaves them in is the order the bitmap entries are written
/// in. Only the date travels into the C, as it is the only field either
/// comparator reads.
fn qsort_by_date(dates: &[i64], order: DateOrder) -> Vec<usize> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Key {
        date: i64,
        ix: usize,
    }

    /// ```c
    /// return (long)b->date - (long)a->date;
    /// ```
    ///
    /// The difference is truncated to the comparator's `int`.
    unsafe extern "C" fn newest_first(a: *const libc::c_void, b: *const libc::c_void) -> libc::c_int {
        // SAFETY: `qsort` only hands back pointers into the `Key` array below.
        let (a, b) = unsafe { (&*a.cast::<Key>(), &*b.cast::<Key>()) };
        b.date.wrapping_sub(a.date) as libc::c_int
    }

    unsafe extern "C" fn oldest_first(a: *const libc::c_void, b: *const libc::c_void) -> libc::c_int {
        // SAFETY: as above.
        let (a, b) = unsafe { (&*a.cast::<Key>(), &*b.cast::<Key>()) };
        match a.date.cmp(&b.date) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Greater => 1,
            std::cmp::Ordering::Equal => 0,
        }
    }

    let mut keys: Vec<Key> = dates.iter().enumerate().map(|(ix, &date)| Key { date, ix }).collect();
    // `sane_qsort()` skips the call for fewer than two elements.
    if keys.len() > 1 {
        let cmp = match order {
            DateOrder::NewestFirst => newest_first,
            DateOrder::OldestFirst => oldest_first,
        };
        // SAFETY: `keys` is a live, initialised slice of `Key`; the length and
        // element size describe it exactly, and `cmp` only reads two `Key`s.
        unsafe {
            libc::qsort(
                keys.as_mut_ptr().cast::<libc::c_void>(),
                keys.len(),
                std::mem::size_of::<Key>(),
                Some(cmp),
            );
        }
    }
    keys.into_iter().map(|k| k.ix).collect()
}

/// git's `bitmap_writer_select_commits()`: take every commit when there are few
/// of them, otherwise walk the date-ordered list in widening steps and take one
/// commit from each step.
///
/// `commits` is `(id, date, is_merge, is_preferred_tip)`, newest first. Within a
/// step git prefers a commit that a `pack.preferBitmapTips` ref points at, then
/// the last merge it saw, and falls back to the commit the step lands on.
fn select_commits(commits: &[(ObjectId, i64, bool, bool)]) -> Vec<ObjectId> {
    /// git's `next_commit_index()`: no gap at all for the first hundred commits,
    /// then a gap that widens to a hundred, then to five thousand.
    fn next_commit_index(idx: usize) -> usize {
        const MIN_COMMITS: usize = 100;
        const MAX_COMMITS: usize = 5000;
        const MUST_REGION: usize = 100;
        const MIN_REGION: usize = 20000;

        if idx <= MUST_REGION {
            return 0;
        }
        if idx <= MIN_REGION {
            return (idx - MUST_REGION).min(MIN_COMMITS);
        }
        (idx - MIN_REGION).min(MAX_COMMITS).max(MIN_COMMITS)
    }

    if commits.len() < 100 {
        return commits.iter().map(|(id, _, _, _)| *id).collect();
    }

    let mut out = Vec::new();
    let mut i = 0usize;
    loop {
        let next = next_commit_index(i);
        if i + next >= commits.len() {
            break;
        }
        let mut chosen = commits[i + next].0;
        if next != 0 {
            for step in 0..=next {
                let (id, _, merge, preferred) = commits[i + step];
                if preferred {
                    chosen = id;
                    break;
                }
                if merge {
                    chosen = id;
                }
            }
        }
        out.push(chosen);
        i += next + 1;
    }
    out
}

/// Every object in the pack reachable from `start`, as a plain bitmap over pack
/// positions; git's `fill_bitmap_commit()` plus `fill_bitmap_tree()`.
///
/// `None` means the pack does not hold the whole closure, which is the one
/// condition under which no bitmap may be written.
fn reachable_bitmap(
    repo: &gix::Repository,
    start: ObjectId,
    words: usize,
    pack_position: &std::collections::HashMap<ObjectId, u32>,
    computed: &std::collections::HashMap<ObjectId, Vec<u64>>,
) -> Option<Vec<u64>> {
    fn get(bitmap: &[u64], at: u32) -> bool {
        bitmap[at as usize / 64] & (1 << (at % 64)) != 0
    }
    fn set(bitmap: &mut [u64], at: u32) {
        bitmap[at as usize / 64] |= 1 << (at % 64);
    }

    let mut bitmap = vec![0u64; words];
    let mut queue: Vec<ObjectId> = vec![start];
    let mut trees: Vec<ObjectId> = Vec::new();

    while let Some(id) = queue.pop() {
        if id != start {
            if let Some(known) = computed.get(&id) {
                for (word, bits) in bitmap.iter_mut().zip(known) {
                    *word |= bits;
                }
                continue;
            }
        }
        let Some(&pos) = pack_position.get(&id) else {
            return warn_not_closed(&id);
        };
        set(&mut bitmap, pos);

        let Ok(commit) = repo.find_commit(id) else {
            return warn_not_closed(&id);
        };
        let Ok(tree) = commit.tree_id() else {
            return warn_not_closed(&id);
        };
        trees.push(tree.detach());
        for parent in commit.parent_ids() {
            let parent = parent.detach();
            let Some(&at) = pack_position.get(&parent) else {
                return warn_not_closed(&parent);
            };
            if !get(&bitmap, at) {
                set(&mut bitmap, at);
                queue.push(parent);
            }
        }
    }

    for tree in trees {
        let Some(&pos) = pack_position.get(&tree) else {
            return warn_not_closed(&tree);
        };
        if get(&bitmap, pos) {
            continue;
        }
        fill_tree(repo, &mut bitmap, tree, pos, pack_position)?;
    }
    Some(bitmap)
}

/// git's warning when an object the walk reached is not in the pack, and the
/// `None` that abandons the `.bitmap` because of it.
fn warn_not_closed<T>(id: &ObjectId) -> Option<T> {
    eprintln!(
        "warning: Failed to write bitmap index. Packfile doesn't have full closure \
         (object {id} is missing)"
    );
    None
}

/// git's `fill_bitmap_tree()`: set the tree's own bit, then descend into every
/// entry whose bit is not set yet.
///
/// A set bit means the whole subtree below it is already accounted for, which is
/// what keeps this from re-walking shared trees.
fn fill_tree(
    repo: &gix::Repository,
    bitmap: &mut [u64],
    tree: ObjectId,
    pos: u32,
    pack_position: &std::collections::HashMap<ObjectId, u32>,
) -> Option<()> {
    bitmap[pos as usize / 64] |= 1 << (pos % 64);

    let mut buf = Vec::new();
    let Ok((object, _location)) = repo.objects.find(&tree, &mut buf) else {
        return warn_not_closed(&tree);
    };
    let Ok(parsed) = gix::objs::TreeRef::from_bytes(object.data, repo.object_hash()) else {
        return warn_not_closed(&tree);
    };
    let entries: Vec<(ObjectId, gix::object::tree::EntryMode)> = parsed
        .entries
        .iter()
        .map(|entry| (entry.oid.to_owned(), entry.mode))
        .collect();

    for (id, mode) in entries {
        if mode.is_tree() {
            let Some(&child) = pack_position.get(&id) else {
                return warn_not_closed(&id);
            };
            if bitmap[child as usize / 64] & (1 << (child % 64)) != 0 {
                continue;
            }
            fill_tree(repo, bitmap, id, child, pack_position)?;
        } else if mode.is_blob_or_symlink() {
            let Some(&child) = pack_position.get(&id) else {
                return warn_not_closed(&id);
            };
            bitmap[child as usize / 64] |= 1 << (child % 64);
        }
        // A gitlink names a commit in another repository, which is never packed
        // here; git skips it too.
    }
    Some(())
}

/// Work out which objects this invocation packs, in the order they are written.
///
/// git has three mutually exclusive ways of naming an object set, and this
/// mirrors them:
///
///   1. **`--stdin-packs`** — the named packs' objects, plus every loose object
///      when `--unpacked` is also given; see [`super::pack_enumeration::read_stdin_packs`].
///   2. **`--cruft`** — what the packs named on stdin do not already cover; see
///      [`super::pack_enumeration::read_cruft_objects`].
///   3. **the rev list** — `--all`, `--reflog` and `--revs` supply commit tips
///      whose full ancestry is walked, `--indexed-objects` adds the index's
///      blobs and cache-tree, and an invocation with none of those reads a plain
///      object list from stdin. Tips are expanded to their trees and blobs by
///      `gix-pack`'s counter rather than by a walk written here.
///
/// `--unpacked` and `--incremental` then drop anything already in a pack. Only
/// the rev list runs `--filter`, inside its traversal: `--stdin-packs` refuses a
/// filter outright and `read_cruft_objects()` walks with a fresh `rev_info`
/// that carries none (builtin/pack-objects.c:4274-4280).
///
/// Objects reached by a walk that cannot be found are skipped rather than fatal:
/// a reflog naming a pruned commit is ordinary, and git drops those too. An id
/// read straight off stdin is different — git carries it into the pack list and
/// dies on it at write time — so those are kept; see [`read_object_list_from_stdin`].
///
/// `Err` carries a `fatal:` body: the one diagnostic git raises while building
/// the set rather than while parsing argv.
fn collect_counts(
    repo: &gix::Repository,
    st: &State,
    stdin: &[u8],
    edges: &mut Vec<ObjectId>,
) -> Result<Enumeration, String> {
    let mut inventory = PackInventory::load(
        repo,
        &PackScan {
            keep_packs: &st.keep_packs,
            honor_pack_keep: st.honor_pack_keep,
            local: st.local,
            incremental: st.incremental,
        },
    );
    if st.stdin_packs {
        return super::pack_enumeration::read_stdin_packs(
            repo,
            &mut inventory,
            stdin,
            st.stdin_packs_follow,
            st.unpacked,
            st.exclude_promisor,
        );
    }
    if st.cruft {
        let expiration = st.cruft_expiration.as_deref().map_or(0, crate::date::approxidate);
        return super::pack_enumeration::read_cruft_objects(repo, &mut inventory, stdin, expiration);
    }
    // `read_object_list_from_stdin()` or `get_object_list()`: every object
    // either one shows goes through `add_object_entry()`, which drops a repeat
    // and asks `want_object_in_pack()` about the rest.
    let mut listed = (!st.internal_rev_list_at_stdin()).then(std::collections::HashMap::new);
    let mut ids = rev_list_objects(repo, st, stdin, edges, &inventory, listed.as_mut())?;
    dedup(&mut ids);
    ids.retain(|id| inventory.want(id));
    let traversed = ids.len();
    after_traversal(repo, st, &inventory, &mut ids)?;
    let names = match listed {
        Some(names) => EntryNames::Listed(names),
        None => EntryNames::Traversal { unnamed: ids[traversed..].iter().copied().collect() },
    };
    Ok(Enumeration { seen: ids.len(), ids, names, ..Enumeration::default() })
}

/// What one of `cmd_pack_objects()`'s enumerations
/// (builtin/pack-objects.c:5479-5496) leaves in the packing list.
#[derive(Default)]
pub(super) struct Enumeration {
    /// `to_pack.objects`, in the order they were added.
    pub(super) ids: Vec<ObjectId>,
    pub(super) names: EntryNames,
    /// `oe_cruft_mtime()`, for a cruft pack's `.mtimes`.
    pub(super) mtimes: std::collections::HashMap<ObjectId, u32>,
    /// `nr_seen`: how often `add_object_entry()` and its siblings ticked the
    /// enumeration's meter.
    pub(super) seen: usize,
    /// `nr_seen` of the second phase of a cruft pack with an expiration,
    /// `Traversing cruft objects` (:4311-4317).
    pub(super) traversed: Option<usize>,
}

impl Enumeration {
    /// The `.mtimes` table for a pack of these objects: each one's date, in
    /// object id order like `sorted`.
    pub(super) fn stamps(&self, sorted: &[PackedEntry]) -> Vec<u32> {
        sorted.iter().map(|entry| self.mtimes.get(&entry.id).copied().unwrap_or(0)).collect()
    }

    /// The meters the enumeration closes with: `Enumerating objects`, or for a
    /// cruft pack `Enumerating cruft objects` and, under an expiration,
    /// `Traversing cruft objects` (:4262-4317, :5476-5478, :5501).
    pub(super) fn draw_meters(&self, cruft: bool, progress: bool) {
        let phase = |title: &'static str, seen: usize| {
            let mut meter = crate::progress::Meter::unknown(title, progress);
            for _ in 0..seen {
                meter.tick();
            }
            meter.stop("done");
        };
        phase(if cruft { "Enumerating cruft objects" } else { "Enumerating objects" }, self.seen);
        if let Some(traversed) = self.traversed {
            phase("Traversing cruft objects", traversed);
        }
    }
}

/// One entry of the pack list `repo_for_each_pack()` walks: this repository's
/// packs and every alternate's, each with the flags `want_found_object()`,
/// `add_objects_in_unpacked_packs()` and `loosen_unused_packed_objects()` read.
pub(super) struct KnownPack {
    pub(super) index: pack::index::File,
    /// `pack_basename(p)`, the `.pack` file's name.
    pub(super) basename: String,
    /// `p->pack_local`: the pack lives in this repository's own object directory.
    pub(super) local: bool,
    /// `p->pack_keep`: a `.keep` file sits beside it.
    pub(super) keep: bool,
    /// `p->pack_keep_in_core`: `--keep-pack` named it (`add_extra_kept_packs()`),
    /// or the pack list on stdin marked it.
    pub(super) keep_in_core: bool,
    /// `p->pack_keep_in_core_open`: a `!` line of `--stdin-packs=follow`.
    pub(super) keep_in_core_open: bool,
    /// `p->is_cruft`: a `.mtimes` file sits beside it.
    pub(super) cruft: bool,
    /// `p->pack_promisor`: a `.promisor` file sits beside it.
    pub(super) promisor: bool,
    /// `p->mtime`, the `.pack` file's modification time.
    pub(super) mtime: i64,
}

impl KnownPack {
    /// `for_each_object_in_pack(..., ODB_FOR_EACH_OBJECT_PACK_ORDER)`
    /// (packfile.c:1957-1999): the objects by pack offset, each with its
    /// position in the index.
    pub(super) fn in_pack_order(&self) -> Vec<(ObjectId, usize)> {
        let mut entries: Vec<(u64, ObjectId, usize)> =
            self.index.iter().enumerate().map(|(pos, e)| (e.pack_offset, e.oid, pos)).collect();
        entries.sort_unstable_by_key(|(offset, _, _)| *offset);
        entries.into_iter().map(|(_, id, pos)| (id, pos)).collect()
    }
}

/// The options that steer [`PackInventory::load`].
#[derive(Default)]
pub(super) struct PackScan<'a> {
    /// `--keep-pack`.
    pub(super) keep_packs: &'a [String],
    pub(super) honor_pack_keep: bool,
    pub(super) local: bool,
    pub(super) incremental: bool,
}

/// The packs and the switches that decide `want_object_in_pack()`
/// (builtin/pack-objects.c:1622-1829) for every object `add_object_entry()` is
/// offered.
pub(super) struct PackInventory {
    /// In `repo_for_each_pack()`'s order: source by source, this repository's
    /// own first, and in each the packs no MIDX covers, youngest first
    /// (`sort_pack()`, odb/source-packed.c:805-830), then the MIDX's packs in
    /// its order, which `packfile_store_get_packs()` opens only then.
    pub(super) packs: Vec<KnownPack>,
    /// The alternates' object directories, for `--local`'s loose-object check.
    alternates: Vec<std::path::PathBuf>,
    incremental: bool,
    local: bool,
    /// `ignore_packed_keep_on_disk`, cleared when no local pack has a `.keep`
    /// (:5447-5455).
    ignore_keep_on_disk: bool,
    /// `ignore_packed_keep_in_core`, set by `add_extra_kept_packs()` when a
    /// `--keep-pack` name matched (:5002-5025) and by every pack list on stdin
    /// (:4125, :4328).
    pub(super) ignore_keep_in_core: bool,
    /// `ignore_packed_keep_in_core_open`, set by `--stdin-packs=follow` (:4132).
    pub(super) ignore_keep_in_core_open: bool,
    /// `ignore_packed_keep_in_core_has_cruft` (:4254-4255).
    pub(super) keep_in_core_has_cruft: bool,
}

impl PackInventory {
    pub(super) fn load(repo: &gix::Repository, scan: &PackScan<'_>) -> Self {
        let hash = repo.object_hash();
        let own = repo.objects.store_ref().path().to_path_buf();
        let alternates = repo.objects.store_ref().alternate_db_paths().unwrap_or_default();
        // `fspathcmp()` (dir.c): `core.ignoreCase` makes the name match case-blind.
        let ignore_case = repo.config_snapshot().boolean("core.ignorecase").unwrap_or(false);
        let mut packs = Vec::new();
        let mut ignore_keep_in_core = false;
        for (objdir, local) in std::iter::once((&own, true)).chain(alternates.iter().map(|d| (d, false))) {
            let dir = objdir.join("pack");
            let midx = super::multi_pack_index::midx_pack_names(&dir).unwrap_or_default();
            let in_midx = |basename: &str| {
                let stem = basename.strip_suffix(".pack").unwrap_or(basename);
                midx.iter().position(|name| name.strip_suffix(".idx") == Some(stem))
            };
            let mut found: Vec<KnownPack> = Vec::new();
            for name in super::prune::read_dir_raw(&dir).unwrap_or_default() {
                let name = name.to_string_lossy().into_owned();
                let Some(base) = name.strip_suffix(".idx") else { continue };
                let pack_name = format!("{base}.pack");
                let Some(mtime) = super::prune::mtime_of(&dir.join(&pack_name)) else { continue };
                let Ok(index) = pack::index::File::at(dir.join(&name), hash) else { continue };
                // `add_extra_kept_packs()` compares `basename(p->pack_name)` and
                // only ever marks a local pack.
                let keep_in_core = local
                    && scan.keep_packs.iter().any(|want| match ignore_case {
                        true => want.eq_ignore_ascii_case(&pack_name),
                        false => *want == pack_name,
                    });
                ignore_keep_in_core |= keep_in_core;
                found.push(KnownPack {
                    index,
                    basename: pack_name,
                    local,
                    keep: dir.join(format!("{base}.keep")).exists(),
                    keep_in_core,
                    keep_in_core_open: false,
                    cruft: dir.join(format!("{base}.mtimes")).exists(),
                    promisor: dir.join(format!("{base}.promisor")).exists(),
                    mtime,
                });
            }
            found.sort_by(|a, b| match (in_midx(&a.basename), in_midx(&b.basename)) {
                (None, None) => b.mtime.cmp(&a.mtime),
                (a, b) => a.cmp(&b),
            });
            packs.append(&mut found);
        }
        let ignore_keep_on_disk = scan.honor_pack_keep && packs.iter().any(|p| p.local && p.keep);
        PackInventory {
            packs,
            alternates,
            incremental: scan.incremental,
            local: scan.local,
            ignore_keep_on_disk,
            ignore_keep_in_core,
            ignore_keep_in_core_open: false,
            keep_in_core_has_cruft: false,
        }
    }

    pub(super) fn containing<'a>(&'a self, id: &'a ObjectId) -> impl Iterator<Item = &'a KnownPack> + 'a {
        self.packs.iter().filter(move |p| p.index.lookup(id).is_some())
    }

    /// `is_not_in_promisor_pack_obj()` (builtin/pack-objects.c:5090-5100): the pack a lookup
    /// of `id` ends in is not a promisor's.
    fn not_promised(&self, id: &ObjectId) -> bool {
        !self.containing(id).next().is_some_and(|p| p.promisor)
    }

    /// `has_object_pack()` (packfile.c:1922-1933): some pack, ours or an
    /// alternate's, holds `id`.
    pub(super) fn has_object_pack(&self, id: &ObjectId) -> bool {
        self.containing(id).next().is_some()
    }

    /// `want_object_in_pack()` for an object that is not a preferred base.
    ///
    /// `--local` first drops anything an alternate holds loose (:1765-1777).
    /// Then every pack holding the object is put to `want_found_object()`
    /// (:1622-1712): `--incremental` refuses any of them, `--local` a borrowed
    /// one, `--honor-pack-keep` one with a `.keep` and `--keep-pack` one it
    /// named — `has_object_kept_pack()` looks across every kept pack, so the
    /// pack git happens to find first does not change the answer. An object no
    /// pack holds is wanted.
    fn want(&self, id: &ObjectId) -> bool {
        self.want_dated(id, 0)
    }

    /// `p->pack_keep_in_core` and friends, for the switches that are on: the
    /// packs `packfile_store_get_kept_pack_cache()` gathers for
    /// `want_found_object()`.
    fn ignored(&self, p: &KnownPack) -> bool {
        (self.ignore_keep_on_disk && p.keep)
            || (self.ignore_keep_in_core && p.keep_in_core)
            || (self.ignore_keep_in_core_open && p.keep_in_core_open)
    }

    /// `has_object_kept_pack(..., KEPT_PACK_IN_CORE)` (packfile.c:1935-1955).
    pub(super) fn in_core_kept_pack(&self, id: &ObjectId) -> bool {
        self.containing(id).any(|p| p.keep_in_core)
    }

    /// `want_object_in_pack_mtime()` (:1750-1833), [`Self::want`] for an object
    /// dated `mtime`. Once a cruft pack is among the in-core kept ones, a kept
    /// copy only refuses the object when it is no older than `mtime`
    /// (`want_cruft_object_mtime()`, :1565-1618).
    pub(super) fn want_dated(&self, id: &ObjectId, mtime: u32) -> bool {
        if self.local {
            let hex = id.to_hex().to_string();
            if self.alternates.iter().any(|objdir| objdir.join(&hex[..2]).join(&hex[2..]).is_file()) {
                return false;
            }
        }
        !self.containing(id).any(|p| {
            self.incremental
                || (self.local && !p.local)
                || (self.ignored(p)
                    && (!self.keep_in_core_has_cruft || !p.cruft || cruft_copy_mtime(p, id) >= mtime))
        })
    }

    /// `has_sha1_pack_kept_or_nonlocal()` (:4583-4607).
    fn kept_or_nonlocal(&self, id: &ObjectId) -> bool {
        self.containing(id).any(|p| !p.local || p.keep || p.keep_in_core)
    }

    /// The local packs neither `.keep` nor `--keep-pack` protects, which both
    /// `add_objects_in_unpacked_packs()` (its `ODB_FOR_EACH_OBJECT_LOCAL_ONLY |
    /// SKIP_IN_CORE_KEPT_PACKS | SKIP_ON_DISK_KEPT_PACKS` walk, :4513-4539) and
    /// `loosen_unused_packed_objects()` (:4555-4558) read.
    pub(super) fn unkept_local(&self) -> impl Iterator<Item = &KnownPack> {
        self.packs.iter().filter(|p| p.local && !p.keep && !p.keep_in_core)
    }
}

/// The date `want_cruft_object_mtime()` gives the copy of `id` in the cruft pack
/// `p` (:1599-1606): `nth_packed_mtime()` at the object's position *in the
/// pack*, though `.mtimes` is in index order, or the pack's own date when its
/// `.mtimes` does not load.
fn cruft_copy_mtime(p: &KnownPack, id: &ObjectId) -> u32 {
    let own = p.mtime.clamp(0, i64::from(u32::MAX)) as u32;
    super::repack::read_mtimes(&p.index.path().with_extension("mtimes"), p.index.num_objects())
        .and_then(|mtimes| {
            let position = p.in_pack_order().iter().position(|(other, _)| other == id)?;
            mtimes.get(position).copied()
        })
        .unwrap_or(own)
}

/// The tail of `get_object_list()` (builtin/pack-objects.c:4980-4998) and the
/// `--include-tag` pass after it (:5497-5499): the objects added once the
/// traversal is done, and the loose copies `--unpack-unreachable` writes.
/// `ids` is `to_pack` so far.
fn after_traversal(repo: &gix::Repository, st: &State, inventory: &PackInventory, ids: &mut Vec<ObjectId>) -> Result<(), String> {
    let mut packed: HashSet<ObjectId> = ids.iter().copied().collect();
    let mut add = |id: ObjectId, ids: &mut Vec<ObjectId>, packed: &mut HashSet<ObjectId>| {
        // `add_object_entry()`: a repeat is dropped, the rest go through
        // `want_object_in_pack()`.
        if !packed.contains(&id) && inventory.want(&id) {
            packed.insert(id);
            ids.push(id);
        }
    };

    // `add_objects_in_unpacked_packs()`: every object of an unkept local pack,
    // pack by pack, each in pack order (`ODB_FOR_EACH_OBJECT_PACK_ORDER`).
    if st.keep_unreachable {
        for p in inventory.unkept_local() {
            for (id, _) in p.in_pack_order() {
                add(id, ids, &mut packed);
            }
        }
    }

    if st.unpack_unreachable {
        loosen_unused_packed_objects(repo, st, inventory, &packed)?;
    }

    // `if (include_tag && nr_result) refs_for_each_tag_ref(..., add_ref_tag)`.
    if st.include_tag && !ids.is_empty() {
        let mut tags: Vec<(String, ObjectId)> = Vec::new();
        if let Ok(platform) = repo.references() {
            if let Ok(iter) = platform.prefixed("refs/tags/") {
                for mut reference in iter.flatten() {
                    if let Ok(id) = reference.follow_to_object() {
                        tags.push((reference.name().as_bstr().to_string(), id.detach()));
                    }
                }
            }
        }
        tags.sort();
        for (_, tip) in tags {
            add_ref_tag(repo, tip, ids, &mut packed, &mut add)?;
        }
    }
    Ok(())
}

/// `add_ref_tag()` and `add_tag_chain()` (builtin/pack-objects.c:3357-3394): a
/// tag ref whose fully peeled target is being packed brings its tag object, and
/// every tag that one names, into the pack.
fn add_ref_tag(
    repo: &gix::Repository,
    tip: ObjectId,
    ids: &mut Vec<ObjectId>,
    packed: &mut HashSet<ObjectId>,
    add: &mut impl FnMut(ObjectId, &mut Vec<ObjectId>, &mut HashSet<ObjectId>),
) -> Result<(), String> {
    // `reference_get_peeled_oid()` fails for a ref that names no tag, so a
    // lightweight tag contributes nothing.
    let Ok(object) = repo.find_object(tip) else { return Ok(()) };
    if object.kind != gix::object::Kind::Tag {
        return Ok(());
    }
    drop(object);
    let Some(peeled) = repo.find_object(tip).ok().and_then(|o| o.peel_tags_to_end().ok()) else {
        return Ok(());
    };
    if !packed.contains(&peeled.id) {
        return Ok(());
    }
    // `if (obj_is_packed(oid)) return;`
    if packed.contains(&tip) {
        return Ok(());
    }
    let mut id = tip;
    loop {
        let tagged = repo
            .find_object(id)
            .ok()
            .and_then(|o| o.try_into_tag().ok())
            .and_then(|t| t.decode().ok().map(|t| (t.target(), t.target_kind)));
        let Some((target, kind)) = tagged else {
            return Err(format!("unable to pack objects reachable from tag {tip}"));
        };
        add(id, ids, packed);
        if kind != gix::object::Kind::Tag {
            return Ok(());
        }
        id = target;
    }
}

/// `loosen_unused_packed_objects()` (builtin/pack-objects.c:4549-4577): every
/// object of an unkept local pack that is not going into the new pack, that no
/// kept or borrowed pack also holds, and that `--unpack-unreachable=<time>`
/// does not let go, is written out loose, dated with its pack.
fn loosen_unused_packed_objects(
    repo: &gix::Repository,
    st: &State,
    inventory: &PackInventory,
    packed: &HashSet<ObjectId>,
) -> Result<(), String> {
    let objdir = repo.objects.store_ref().path().to_path_buf();
    // `unpack_unreachable_expiration = approxidate(arg)`, zero when no date —
    // and zero again unless `--all`, `--reflog` and `--indexed-objects` were all
    // given, since only then is everything else known to be unreachable
    // (builtin/pack-objects.c:5396-5397).
    let expiration = match st.all && st.reflog && st.indexed_objects {
        true => st.unpack_unreachable_expiration.as_deref().map_or(0, crate::date::approxidate),
        false => 0,
    };
    // `recent_objects`: what `add_unseen_recent_objects_to_traversal()`
    // (reachable.c:247-284) seeds — every local loose object dated after the
    // cut, and every object of a local pack dated after it — and the second
    // traversal reaches from there (:4980-4990).
    let recent: HashSet<ObjectId> = match expiration {
        0 => HashSet::new(),
        cut => {
            let mut tips: Vec<ObjectId> = Vec::new();
            for id in super::prune::loose_object_ids(repo, &objdir) {
                let hex = id.to_hex().to_string();
                if super::prune::mtime_of(&objdir.join(&hex[..2]).join(&hex[2..])).is_some_and(|m| m > cut) {
                    tips.push(id);
                }
            }
            for p in inventory.packs.iter().filter(|p| p.local) {
                let mtimes = super::repack::read_mtimes(&p.index.path().with_extension("mtimes"), p.index.num_objects());
                for (pos, entry) in p.index.iter().enumerate() {
                    let dated = mtimes.as_ref().and_then(|m| m.get(pos)).map_or(p.mtime, |m| i64::from(*m));
                    if dated > cut {
                        tips.push(entry.oid);
                    }
                }
            }
            super::prune::close_over(repo, tips, super::prune::TrueParents::Keep)
        }
    };
    // `loosened_object_can_be_discarded()` (:4618-4628).
    let discardable = |id: &ObjectId, mtime: i64| expiration != 0 && mtime <= expiration && !recent.contains(id);
    for p in inventory.unkept_local() {
        for n in 0..p.index.num_objects() {
            let id = p.index.oid_at_index(n).to_owned();
            if !packed.contains(&id) && !inventory.kept_or_nonlocal(&id) && !discardable(&id, p.mtime) {
                super::repack::force_object_loose(repo, &objdir, id, p.mtime)
                    .map_err(|_| "unable to force loose object".to_string())?;
            }
        }
    }
    Ok(())
}

/// `get_object_list()`'s traversal (builtin/pack-objects.c:4969-4978):
/// `prepare_revision_walk()`, `mark_edges_uninteresting()` and
/// `traverse_commit_list()` over the revisions `pending` (shown) and `hidden`
/// (`UNINTERESTING`), in the order `show_commit()` and `show_object()` see the
/// objects.
///
/// An exclusion does not remove everything it reaches. Its commits, and every
/// commit behind them, are `UNINTERESTING` (`mark_parents_uninteresting()`,
/// `limit_list()`), but of trees and blobs only these are:
///
///   * a tree or blob named as an exclusion itself, a tree with everything
///     under it (`handle_commit()`, revision.c:382-475);
///   * the trees of the excluded parents of a commit the walk shows — every
///     object under them without `sparse` (`mark_edge_parents_uninteresting()`,
///     list-objects.c:236-253), or with it (the `pack.useSparse` default) only
///     along the paths where an excluded tree meets an included one
///     (`mark_trees_uninteresting_sparse()`, revision.c:214-252).
///
/// So an object an excluded commit reaches is still listed when no shown commit
/// has an excluded parent leading to it — `--indexed-objects` under `--not`
/// lists the index's blobs whatever history holds them.
///
/// `--unpacked` (`revs->unpacked`) ignores a commit some pack holds
/// (`commit_early_ignore()`, revision.c:4225-4241), so its tree is never pended,
/// and `show_object()` (list-objects.c:38-49) drops any other object a pack
/// holds; the walk still goes through both.
///
/// `include` is `revs->include_check` and `include_check_obj`, the packs
/// `--exclude-promisor-objects-best-effort` asks (builtin/pack-objects.c:5490-5493):
/// a commit in a promisor pack is shown, but not its parents (revision.c:1133-1135),
/// and a tree in one is passed over (list-objects.c:166-168).
#[allow(clippy::too_many_arguments)]
fn traverse_revs(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    pending: &[ObjectId],
    paths: &[Vec<u8>],
    hidden: &[ObjectId],
    sparse: bool,
    unpacked: Option<&PackInventory>,
    filter: Option<&FilterOptions>,
    missing: MissingAction,
    marked: &HashSet<ObjectId>,
    include: Option<&PackInventory>,
) -> Result<Vec<ObjectId>, String> {
    use gix::object::Kind;

    let included = |id: &ObjectId| include.is_none_or(|inventory| inventory.not_promised(id));
    let cut;
    let repo = match include {
        Some(_) => {
            cut = without_parents_of(repo, pending.iter().chain(hidden), &|id| !included(id));
            &cut
        }
        None => repo,
    };

    // `marked` is what `--exclude-promisor-objects` flags `UNINTERESTING`
    // before the walk is set up (revision.c:4001-4003).
    let mut uninteresting: HashSet<ObjectId> = marked.clone();
    // `handle_commit()` for each excluded revision: a tag is marked and peeled,
    // a commit marked and queued, a tree marked with its contents, a blob marked.
    let mut excluded_commits: Vec<ObjectId> = Vec::new();
    for &tip in hidden {
        let mut id = tip;
        for _ in 0..16 {
            let Ok(object) = repo.find_object(id) else { break };
            match object.kind {
                Kind::Tag => {
                    uninteresting.insert(id);
                    let Ok(target) = object.into_tag().decode().map(|t| t.target()) else { break };
                    id = target;
                }
                Kind::Commit => {
                    uninteresting.insert(id);
                    excluded_commits.push(id);
                    break;
                }
                Kind::Tree => {
                    drop(object);
                    mark_tree_uninteresting(repo, operands, id, &mut uninteresting)?;
                    break;
                }
                Kind::Blob => {
                    uninteresting.insert(id);
                    break;
                }
            }
        }
    }
    // `revs->limited`: an excluded commit makes `prepare_revision_walk()` run
    // `limit_list()`, which paints the whole ancestry of every excluded commit.
    let limited = !excluded_commits.is_empty();
    let mut stack = excluded_commits.clone();
    while let Some(id) = stack.pop() {
        if let Some((_, parents)) = commit_tree_and_parents(repo, id) {
            for parent in parents {
                if uninteresting.insert(parent) {
                    stack.push(parent);
                }
            }
        }
    }

    // `revs->commits`: the excluded commits join the date-ordered list with
    // the rest, and `limit_list()` keeps only the interesting ones, in the
    // order it pops them.
    let mut tips: Vec<ObjectId> = pending.to_vec();
    tips.extend(excluded_commits.iter().copied());
    let CommitWalk { mut commits, unread, .. } = walk_commits(repo, tips, false, &WalkLimits::default());
    commits.retain(|id| !uninteresting.contains(id));
    if !unread.is_empty() {
        walk_commits_or_die(repo, operands, pending, hidden)?;
        // A commit only the commit-graph still has is shown, and the writer dies on it.
        commits.extend(unread.into_iter().filter(|id| !uninteresting.contains(id) && operands.is_commit(*id)));
    }

    if limited {
        if sparse {
            // `mark_edges_uninteresting(revs, show_edge, 1)` (list-objects.c:283-306)
            // with `add_edge_parents()` (:255-281): every interesting commit's
            // tree and every parent's tree join the set, an excluded parent's
            // tree marked but not its contents.
            let mut set: Vec<ObjectId> = Vec::new();
            let mut in_set: HashSet<ObjectId> = HashSet::new();
            for &commit in &commits {
                let Some((tree, parents)) = commit_tree_and_parents(repo, commit) else { continue };
                if in_set.insert(tree) {
                    set.push(tree);
                }
                for parent in parents {
                    let Some((parent_tree, _)) = commit_tree_and_parents(repo, parent) else { continue };
                    if in_set.insert(parent_tree) {
                        set.push(parent_tree);
                    }
                    if uninteresting.contains(&parent) {
                        uninteresting.insert(parent_tree);
                    }
                }
            }
            mark_trees_uninteresting_sparse(repo, operands, &set, &mut uninteresting)?;
        } else {
            // `mark_edge_parents_uninteresting()` for each interesting commit.
            for &commit in &commits {
                let Some((_, parents)) = commit_tree_and_parents(repo, commit) else { continue };
                for parent in parents {
                    if !uninteresting.contains(&parent) {
                        continue;
                    }
                    if let Some((parent_tree, _)) = commit_tree_and_parents(repo, parent) {
                        mark_tree_uninteresting(repo, operands, parent_tree, &mut uninteresting)?;
                    }
                }
            }
        }
    }

    let packed = |id: &ObjectId| unpacked.is_some_and(|inventory| inventory.has_object_pack(id));
    show_commit_list(repo, operands, pending, paths, &commits, &uninteresting, &packed, &included, filter, missing)
}

/// `repo` with the parents cut from every commit `stop` names that is reached from `tips`.
fn without_parents_of<'a>(
    repo: &gix::Repository,
    tips: impl Iterator<Item = &'a ObjectId>,
    stop: &dyn Fn(&ObjectId) -> bool,
) -> gix::Repository {
    let mut cut: Vec<ObjectId> = repo.shallow_commits().ok().flatten().map_or_else(Vec::new, |c| c.iter().copied().collect());
    let mut queue: Vec<ObjectId> = tips.filter_map(|id| repo.find_object(*id).ok()?.peel_to_commit().ok().map(|c| c.id)).collect();
    let mut seen: HashSet<ObjectId> = queue.iter().copied().collect();
    while let Some(id) = queue.pop() {
        if stop(&id) {
            cut.push(id);
        } else if let Some((_, parents)) = commit_tree_and_parents(repo, id) {
            queue.extend(parents.into_iter().filter(|parent| seen.insert(*parent)));
        }
    }
    repo.with_shallow_commits(&cut)
}

/// The `die()` a walk over the commits alone ends with when one of them cannot be read,
/// from `pending` with `hidden` excluded, all read through `operands`.
pub(super) fn check_commit_walk(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    pending: &[ObjectId],
    hidden: &[ObjectId],
) -> Result<(), String> {
    match walk_commits(repo, pending.to_vec(), false, &WalkLimits::default()).unread.is_empty() {
        true => Ok(()),
        false => walk_commits_or_die(repo, operands, pending, hidden),
    }
}

/// The commit walk of `prepare_revision_walk()` and `get_revision()` once more, over
/// the object table the operands were read through, for the `die()` a commit that
/// cannot be read ends it with. [`walk_commits`] met one; whether git does depends on
/// what the table already holds, on the commit-graph, and on where `limit_list()`
/// stops, so an `Ok` means it never gets there.
fn walk_commits_or_die(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    pending: &[ObjectId],
    hidden: &[ObjectId],
) -> Result<(), String> {
    use std::cmp::Reverse;
    /// `SLOP` (revision.c:1097).
    const SLOP: u32 = 5;

    operands.prepare().map_err(|died| died.0)?;
    let mut uninteresting: HashSet<ObjectId> = HashSet::new();
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut queue: std::collections::BinaryHeap<(i64, Reverse<usize>, ObjectId)> = Default::default();
    for (ids, not) in [(hidden, true), (pending, false)] {
        for &id in ids {
            let Some(commit) = operands.commit_of(id) else { continue };
            if !operands.parse_commit(commit).map_err(|died| died.0)? {
                return Err(format!("unable to parse commit {id}"));
            }
            if not {
                uninteresting.insert(commit);
            }
            if seen.insert(commit) {
                queue.push((commit_date(repo, commit), Reverse(seen.len()), commit));
            }
        }
    }
    let limited = !uninteresting.is_empty();
    let mut slop = SLOP;
    let mut date = i64::MAX;
    while let Some((id_date, _, id)) = queue.pop() {
        let parents = operands.parents(id).to_vec();
        if uninteresting.contains(&id) {
            // `process_parents()` on an uninteresting commit (revision.c:1149-1175).
            for parent in parents {
                uninteresting.insert(parent);
                if !operands.parse_commit_gently(parent, true).map_err(|died| died.0)? {
                    continue;
                }
                // `mark_parents_uninteresting()`, as far as the commits are parsed.
                let mut stack = operands.parents(parent).to_vec();
                while let Some(id) = stack.pop() {
                    if uninteresting.insert(id) {
                        stack.extend_from_slice(operands.parents(id));
                    }
                }
                if seen.insert(parent) {
                    queue.push((commit_date(repo, parent), Reverse(seen.len()), parent));
                }
            }
            // `still_interesting()` (revision.c:1099-1118).
            let Some((next, _, _)) = queue.peek() else { break };
            slop = match date <= *next || queue.iter().any(|(_, _, id)| !uninteresting.contains(id)) {
                true => SLOP,
                false => slop - 1,
            };
            if slop == 0 {
                break;
            }
            continue;
        }
        for parent in parents {
            if !operands.parse_commit(parent).map_err(|died| died.0)? {
                return Err(match limited {
                    // `limit_list()` under `prepare_revision_walk()`.
                    true => "revision walk setup failed".to_string(),
                    // `get_revision_1()` (revision.c:4381-4384).
                    false => format!("Failed to traverse parents of commit {id}"),
                });
            }
            if seen.insert(parent) {
                queue.push((commit_date(repo, parent), Reverse(seen.len()), parent));
            }
        }
        date = id_date;
    }
    Ok(())
}

/// `traverse_commit_list_filtered()` (list-objects.c:377-448) over `commits`, the list
/// `prepare_revision_walk()` left in `revs->commits`, and the operands `pending`.
#[allow(clippy::too_many_arguments)]
fn show_commit_list(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    pending: &[ObjectId],
    paths: &[Vec<u8>],
    commits: &[ObjectId],
    uninteresting: &HashSet<ObjectId>,
    packed: &dyn Fn(&ObjectId) -> bool,
    included: &dyn Fn(&ObjectId) -> bool,
    filter: Option<&FilterOptions>,
    missing: MissingAction,
) -> Result<Vec<ObjectId>, String> {
    use gix::object::Kind;

    // `traverse_commit_list_filtered()` builds the filter before the walk
    // (list-objects.c:440-441); `sparse:oid=` dies there on a blob it cannot
    // read.
    let filter = match filter {
        Some(options) => Some(Filter::init(repo, options, false)?),
        None => None,
    };
    let mut walk = Walk {
        repo,
        uninteresting,
        packed,
        included,
        filter,
        missing,
        revisit: ShownButRevisit::default(),
        seen: HashSet::new(),
        not_user_given: HashSet::new(),
        unread: None,
        out: Vec::new(),
    };
    // `prepare_revision_walk()` leaves the named tags, trees and blobs in
    // `revs->pending` (`handle_commit()` pends a tag before following it, and a
    // tree or blob with the path its operand named), and `do_traverse()` appends
    // each shown commit's tree as it shows the commit. The commits a revision
    // peels to are the user-given ones: `process_parents()` sets
    // `NOT_USER_GIVEN` only on a parent not yet `SEEN` (revision.c:1214-1217),
    // and every named commit is `SEEN` before the walk starts.
    let mut objects: Vec<(ObjectId, Vec<u8>)> = Vec::new();
    let mut named_commits: HashSet<ObjectId> = HashSet::new();
    for (at, &tip) in pending.iter().enumerate() {
        let path = paths.get(at).cloned().unwrap_or_default();
        let mut id = tip;
        for _ in 0..16 {
            let Ok(object) = repo.find_object(id) else { break };
            match object.kind {
                Kind::Tag => {
                    objects.push((id, Vec::new()));
                    let Ok(target) = object.into_tag().decode().map(|t| t.target()) else { break };
                    id = target;
                }
                Kind::Commit => {
                    named_commits.insert(id);
                    break;
                }
                Kind::Tree | Kind::Blob => {
                    objects.push((id, path));
                    break;
                }
            }
        }
    }
    // `do_traverse()` (list-objects.c:377-424): the filter is asked about each
    // commit first, the commit's root tree is pended flagged `NOT_USER_GIVEN`
    // whatever it answered, and the commit is shown only on `LOFR_DO_SHOW`.
    for &commit in commits {
        if packed(&commit) {
            continue;
        }
        let r = filter_object(
            repo,
            walk.filter.as_mut(),
            !named_commits.contains(&commit),
            Situation::Commit,
            commit,
            b"",
            b"",
            &mut walk.revisit,
        );
        if let Some((tree, _)) = commit_tree_and_parents(repo, commit) {
            walk.not_user_given.insert(tree);
            objects.push((tree, Vec::new()));
        }
        if r & LOFR_DO_SHOW != 0 {
            walk.out.push(commit);
        }
    }

    // `traverse_non_commits()` (list-objects.c:344-374): an `UNINTERESTING`
    // or already `SEEN` entry is passed over, a tag goes to `process_tag()`, a
    // tree to `process_tree()` and a blob to `process_blob()`, each under the
    // entry's path.
    for (id, path) in objects {
        if uninteresting.contains(&id) || walk.seen.contains(&id) {
            continue;
        }
        // An operand was read already, so what does not read is a root tree.
        let kind = repo.find_object(id).map_or(Kind::Tree, |object| object.kind);
        match kind {
            Kind::Tag => walk.process_tag(id),
            Kind::Tree => walk.process_tree(id, &mut Vec::new(), &path),
            Kind::Blob => walk.process_blob(id, &mut Vec::new(), &path),
            Kind::Commit => {}
        }
        if let Some(tree) = walk.unread {
            return Err(operands.bad_tree(tree).0);
        }
    }
    Ok(walk.out)
}

/// `arg_missing_action` once `cmd_pack_objects()` has settled it:
/// `--exclude-promisor-objects-best-effort` sets `MA_ALLOW_ANY` over any
/// `--missing` (builtin/pack-objects.c:5360-5364), and with either allowing
/// action `fetch_if_missing` is off for the rest of the run (:4478, :4485,
/// :5363), so the walk never fetches what it is about to skip.
fn missing_action(st: &State) -> MissingAction {
    let action = match st.exclude_promisor_best_effort && !st.exclude_promisor {
        true => MissingAction::AllowAny,
        false => st.missing,
    };
    if action != MissingAction::Error {
        gix::odb::store::set_fetch_if_missing(false);
    }
    action
}

/// `struct traversal_context` (list-objects.c:21-28) together with the object
/// flags its walk reads and writes.
struct Walk<'a> {
    repo: &'a gix::Repository,
    /// `UNINTERESTING`.
    uninteresting: &'a HashSet<ObjectId>,
    /// `revs->unpacked && has_object_pack()`: what `show_object()` drops.
    packed: &'a dyn Fn(&ObjectId) -> bool,
    /// `revs->include_check_obj`.
    included: &'a dyn Fn(&ObjectId) -> bool,
    /// Which `fn_show_object` receives what the walk shows.
    missing: MissingAction,
    filter: Option<Filter>,
    /// `FILTER_SHOWN_BUT_REVISIT`.
    revisit: ShownButRevisit,
    /// `SEEN`, which only the filter's `LOFR_MARK_SEEN` sets.
    seen: HashSet<ObjectId>,
    /// `NOT_USER_GIVEN`: set on a commit's root tree and on every tree entry
    /// before it is processed, and never cleared, so an object the user also
    /// named is still filtered once the walk has reached it.
    not_user_given: HashSet<ObjectId>,
    /// The first tree that would not read, where `process_tree()` dies.
    unread: Option<ObjectId>,
    /// What `show_commit()` and `show_object()` hand to `add_object_entry()`,
    /// in order.
    out: Vec<ObjectId>,
}

impl Walk<'_> {
    /// `show_object()` (list-objects.c:38-49), handing the object to the
    /// `fn_show_object` `--missing` chose. Neither `odb_has_object(..., 0)`
    /// rechecks the packs or fetches.
    fn show_object(&mut self, id: ObjectId) {
        let dropped = match self.missing {
            MissingAction::Error => false,
            MissingAction::AllowAny => !self.repo.has_object(id),
            MissingAction::AllowPromisor => {
                !self.repo.has_object(id) && super::rev_list::promisor_objects(self.repo).contains(&id)
            }
        };
        if dropped {
            return;
        }
        if !(self.packed)(&id) {
            self.out.push(id);
        }
    }

    /// Apply a `LOFR_*` answer for `id`: mark it seen, show it.
    fn take(&mut self, r: u8, id: ObjectId) {
        if r & LOFR_MARK_SEEN != 0 {
            self.seen.insert(id);
        }
        if r & LOFR_DO_SHOW != 0 {
            self.show_object(id);
        }
    }

    /// `process_tag()` (list-objects.c:221-234).
    fn process_tag(&mut self, id: ObjectId) {
        let r = filter_object(
            self.repo,
            self.filter.as_mut(),
            self.not_user_given.contains(&id),
            Situation::Tag,
            id,
            b"",
            b"",
            &mut self.revisit,
        );
        self.take(r, id);
    }

    /// `process_blob()` (list-objects.c:51-93). The blob is never read: only a
    /// `blob:limit=` filter looks at its size.
    fn process_blob(&mut self, id: ObjectId, path: &mut Vec<u8>, name: &[u8]) {
        if self.uninteresting.contains(&id) || self.seen.contains(&id) {
            return;
        }
        let pathlen = path.len();
        path.extend_from_slice(name);
        let r = filter_object(
            self.repo,
            self.filter.as_mut(),
            self.not_user_given.contains(&id),
            Situation::Blob,
            id,
            path,
            &path[pathlen..],
            &mut self.revisit,
        );
        self.take(r, id);
        path.truncate(pathlen);
    }

    /// `process_tree()` (list-objects.c:149-219): offer the tree to the filter
    /// as `LOFS_BEGIN_TREE`, walk its entries unless it answered
    /// `LOFR_SKIP_TREE`, then offer it again as `LOFS_END_TREE`. `base` is the
    /// path of the tree being walked into, `/`-terminated when non-empty, and
    /// is restored on return. A tree that does not read ends the walk.
    fn process_tree(&mut self, id: ObjectId, base: &mut Vec<u8>, name: &[u8]) {
        if self.unread.is_some() || self.uninteresting.contains(&id) || self.seen.contains(&id) {
            return;
        }
        if !(self.included)(&id) {
            return;
        }
        let Some(entries) = tree_entries(self.repo, id) else {
            self.unread = Some(id);
            return;
        };
        let not_user_given = self.not_user_given.contains(&id);
        let baselen = base.len();
        base.extend_from_slice(name);
        let r = filter_object(
            self.repo,
            self.filter.as_mut(),
            not_user_given,
            Situation::BeginTree,
            id,
            base,
            &base[baselen..],
            &mut self.revisit,
        );
        self.take(r, id);
        if !base.is_empty() {
            base.push(b'/');
        }
        // `process_tree_contents()` (list-objects.c:100-147): every entry is
        // flagged `NOT_USER_GIVEN` before it is processed.
        if r & LOFR_SKIP_TREE == 0 {
            for (child, filename, is_tree) in entries {
                self.not_user_given.insert(child);
                if is_tree {
                    self.process_tree(child, base, &filename);
                } else {
                    self.process_blob(child, base, &filename);
                }
            }
        }
        let r = filter_object(
            self.repo,
            self.filter.as_mut(),
            not_user_given,
            Situation::EndTree,
            id,
            base,
            &base[baselen..],
            &mut self.revisit,
        );
        self.take(r, id);
        base.truncate(baselen);
    }
}

/// A tree's entries in order, `(id, name, is a tree)`, gitlinks left out;
/// `None` for anything that does not read as a tree.
fn tree_entries(repo: &gix::Repository, id: ObjectId) -> Option<Vec<(ObjectId, Vec<u8>, bool)>> {
    let object = repo.find_object(id).ok()?;
    if object.kind != gix::object::Kind::Tree {
        return None;
    }
    let tree = gix::objs::TreeRef::from_bytes(&object.data, repo.object_hash()).ok()?;
    Some(
        tree.entries
            .iter()
            .filter(|e| e.mode.kind() != gix::objs::tree::EntryKind::Commit)
            .map(|e| (e.oid.to_owned(), e.filename.to_vec(), e.mode.is_tree()))
            .collect(),
    )
}

/// A commit's root tree and parents, as `parse_commit_buffer()` reads them.
fn commit_tree_and_parents(repo: &gix::Repository, id: ObjectId) -> Option<(ObjectId, Vec<ObjectId>)> {
    let object = repo.find_object(id).ok()?;
    if object.kind != gix::object::Kind::Commit {
        return None;
    }
    let info = gix::objs::commit::walk::WalkInfo::from_bytes(&object.data, object.id.kind()).ok()?;
    Some((info.tree, grafted_parents(repo, id, info.parents.into_vec())))
}

/// The parents `parse_commit_buffer()` leaves `id` with: those of its graft, which
/// a shallow commit has with none, else `own` (commit.c:557-590).
fn grafted_parents(repo: &gix::Repository, id: ObjectId, own: Vec<ObjectId>) -> Vec<ObjectId> {
    repo.commit_grafts().parents_of(&id).map_or(own, <[ObjectId]>::to_vec)
}

/// `mark_tree_uninteresting()` (revision.c:101-112): mark a tree and, unless it
/// was marked already, everything under it — gitlinks excepted.
fn mark_tree_uninteresting(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    tree: ObjectId,
    uninteresting: &mut HashSet<ObjectId>,
) -> Result<(), String> {
    match uninteresting.insert(tree) {
        true => mark_tree_contents_uninteresting(repo, operands, tree, uninteresting),
        false => Ok(()),
    }
}

/// `mark_tree_contents_uninteresting()` (revision.c:70-99).
fn mark_tree_contents_uninteresting(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    tree: ObjectId,
    uninteresting: &mut HashSet<ObjectId>,
) -> Result<(), String> {
    let Some(entries) = tree_entries(repo, tree) else {
        return operands.unread_tree(tree).map_err(|died| died.0);
    };
    for (child, _, is_tree) in entries {
        if is_tree {
            mark_tree_uninteresting(repo, operands, child, uninteresting)?;
        } else {
            uninteresting.insert(child);
        }
    }
    Ok(())
}


/// `mark_trees_uninteresting_sparse()` (revision.c:214-252) with
/// `add_children_by_path()` (:173-212): when the set holds both marked and
/// unmarked trees, the children of each marked tree are marked, and the trees
/// found at each entry name across the whole set are taken as the next set.
fn mark_trees_uninteresting_sparse(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    trees: &[ObjectId],
    uninteresting: &mut HashSet<ObjectId>,
) -> Result<(), String> {
    let marked = trees.iter().any(|t| uninteresting.contains(t));
    let unmarked = trees.iter().any(|t| !uninteresting.contains(t));
    if !marked || !unmarked {
        return Ok(());
    }
    // The hashmap of `path_and_oids_entry`, keyed by entry name; each value an
    // oidset, so a tree is listed once per name.
    let mut by_path: Vec<(Vec<ObjectId>, HashSet<ObjectId>)> = Vec::new();
    let mut slot: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
    for &tree in trees {
        let Ok(object) = repo.find_object(tree) else {
            operands.unread_tree(tree).map_err(|died| died.0)?;
            continue;
        };
        if object.kind != gix::object::Kind::Tree {
            continue;
        }
        let Ok(parsed) = gix::objs::TreeRef::from_bytes(&object.data, repo.object_hash()) else { continue };
        let tree_marked = uninteresting.contains(&tree);
        for entry in &parsed.entries {
            let child = entry.oid.to_owned();
            match entry.mode.kind() {
                gix::objs::tree::EntryKind::Tree => {
                    let name: &[u8] = entry.filename.as_ref();
                    let at = *slot.entry(name.to_vec()).or_insert_with(|| {
                        by_path.push((Vec::new(), HashSet::new()));
                        by_path.len() - 1
                    });
                    let (ids, members) = &mut by_path[at];
                    if members.insert(child) {
                        ids.push(child);
                    }
                    if tree_marked {
                        uninteresting.insert(child);
                    }
                }
                gix::objs::tree::EntryKind::Commit => {}
                _ => {
                    if tree_marked {
                        uninteresting.insert(child);
                    }
                }
            }
        }
    }
    for (ids, _) in by_path {
        mark_trees_uninteresting_sparse(repo, operands, &ids, uninteresting)?;
    }
    Ok(())
}

/// `--local`'s half of `want_object_in_pack()` (builtin/pack-objects.c:1615-1830):
/// leave out every object an alternate holds, loose or packed — "objects in
/// packs borrowed from elsewhere are discarded regardless of if they appear in
/// other packs that weren't borrowed". Shared with `repack -l`, which passes
/// `--local` to its `pack-objects`.
pub(crate) fn drop_borrowed(repo: &gix::Repository, ids: &mut Vec<ObjectId>) {
    let alternates = repo.objects.store_ref().alternate_db_paths().unwrap_or_default();
    if alternates.is_empty() {
        return;
    }
    let hash = repo.object_hash();
    let mut indices: Vec<pack::index::File> = Vec::new();
    for objdir in &alternates {
        let dir = objdir.join("pack");
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(base) = name.strip_suffix(".idx") else { continue };
            if !dir.join(format!("{base}.pack")).is_file() {
                continue;
            }
            if let Ok(index) = pack::index::File::at(dir.join(&name), hash) {
                indices.push(index);
            }
        }
    }
    ids.retain(|id| {
        let hex = id.to_hex().to_string();
        let loose = alternates.iter().any(|objdir| objdir.join(&hex[..2]).join(&hex[2..]).is_file());
        !loose && !indices.iter().any(|index| index.lookup(id).is_some())
    });
}

/// `read_object_list_from_stdin()`: the object list git reads when its internal
/// rev list is off.
///
/// Each `fgets` line is a raw object id — `parse_oid_hex`, never a rev — and the
/// rest of the line past one separator, its newline included, is the `name` the
/// object is added under (`add_object_entry(&oid, OBJ_NONE, p + 1, 0)`), first
/// mention winning; it goes to `names`. A `-` prefix names a *preferred base*,
/// whose tree the search may delta against without packing it
/// (`add_preferred_base()`); it goes to `edges`. Anything that is not a hex id
/// is fatal, and the returned message carries git's own two-line wording, the
/// offending line included verbatim.
///
/// Ids are *not* checked against the object database: git does not check them
/// here either, and one that names nothing is carried all the way to the write,
/// where it becomes `unable to read <oid>`.
fn read_object_list_from_stdin(
    stdin: &[u8],
    hex_len: usize,
    edges: &mut Vec<ObjectId>,
    names: &mut std::collections::HashMap<ObjectId, Vec<u8>>,
) -> Result<Vec<ObjectId>, String> {
    let mut out = Vec::new();
    // `split_inclusive` hands back exactly what `fgets` would: every line keeps
    // its newline, a final unterminated line is still a line, and the empty
    // remainder after a trailing newline is EOF rather than a blank line.
    for line in stdin.split_inclusive(|b| *b == b'\n') {
        let (body, what) = match line.split_first() {
            Some((b'-', rest)) => (rest, "edge object ID"),
            _ => (line, "object ID"),
        };
        // `parse_oid_hex()` reads exactly `the_hash_algo->hexsz` characters, so
        // the width comes from the repository being packed, not from a constant.
        let hex = body.get(..hex_len).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        let Some(id) = hex.and_then(|h| ObjectId::from_hex(h).ok()) else {
            let line = String::from_utf8_lossy(line);
            return Err(format!("expected {what}, got garbage:\n {line}"));
        };
        // A preferred base is never packed, only deltified against.
        if what == "object ID" {
            names.entry(id).or_insert_with(|| body.get(hex_len + 1..).unwrap_or_default().to_vec());
            out.push(id);
        } else {
            edges.push(id);
        }
    }
    Ok(out)
}

/// `get_object_list()`'s stdin loop (builtin/pack-objects.c:4834-4858), which is
/// what the internal rev list reads its *extra* revision arguments from:
///
/// ```c
/// while (fgets(line, sizeof(line), stdin) != NULL) {
///         int len = strlen(line);
///         if (len && line[len - 1] == '\n')
///                 line[--len] = 0;
///         if (!len)
///                 break;
///         if (*line == '-') {
///                 if (!strcmp(line, "--not")) {
///                         flags ^= UNINTERESTING;
///                         write_bitmap_index = 0;
///                         continue;
///                 }
///                 if (starts_with(line, "--shallow ")) {
///                         struct object_id oid;
///                         if (get_oid_hex(line + 10, &oid))
///                                 die("not an object name '%s'", line + 10);
///                         register_shallow(the_repository, &oid);
///                         use_bitmap_index = 0;
///                         continue;
///                 }
///                 die(_("not a rev '%s'"), line);
///         }
///         if (handle_revision_arg(line, revs, flags, REVARG_CANNOT_BE_FILENAME))
///                 die(_("bad revision '%s'"), line);
/// }
/// ```
///
/// Three details the shape of the loop decides, each of them observable:
///
/// * only the newline is stripped, so `<oid> <path>` — what `rev-list --objects`
///   prints — is a whole revision argument and dies as one. That is what makes
///   `git rev-list --objects --all | git pack-objects --thin --stdout` fail in
///   stock rather than quietly packing the ids.
/// * a line that is empty once the newline is gone **ends** the loop, so nothing
///   after a blank line is read at all.
/// * `--not` flips the sense of every argument after it for the rest of the
///   loop, exactly as a `^` prefix does for one.
///
/// Each argument lands in `pending` or, when it is `UNINTERESTING`, in `hidden`:
/// `^<rev>` and `--not` combine by XOR (`flags ^ local_flags`,
/// revision.c:2229), `<a>..<b>` hides `<a>`, and `<a>...<b>` hides their merge
/// bases (`handle_dotdot_1()`, revision.c:2083-2107). An unresolvable argument
/// is `fatal: bad revision '<arg>'` either way.
fn from_stdin_revs(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    stdin: &[u8],
    pending: &mut Vec<ObjectId>,
    paths: &mut Vec<Vec<u8>>,
    hidden: &mut Vec<ObjectId>,
) -> Result<(), String> {
    // `get_object_list()` brackets this loop with
    // `cfg->warn_on_object_refname_ambiguity = 0`, so a full-length hex on
    // stdin never draws the ambiguity warning the same name on argv would.
    let _quiet_ambiguity = crate::objname::AmbiguityWarnings::off();
    let hex_len = repo.object_hash().len_in_hex();
    // git's `flags ^= UNINTERESTING`.
    let mut uninteresting = false;
    for line in stdin.split(|b| *b == b'\n') {
        let spec = String::from_utf8_lossy(line);
        let spec = spec.as_ref();
        if spec.is_empty() {
            break;
        }
        if spec.starts_with('-') {
            if spec == "--not" {
                uninteresting = !uninteresting;
                continue;
            }
            if let Some(rest) = spec.strip_prefix("--shallow ") {
                // `get_oid_hex()` reads exactly `hexsz` characters and ignores
                // whatever follows them, so a trailing tail is not an error.
                let hex = rest.get(..hex_len).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
                if hex.is_none() {
                    return Err(format!("not an object name '{rest}'"));
                }
                // The shallow boundary itself needs the boundary-aware walk this
                // port does not have; registering it would change no traversal.
                continue;
            }
            return Err(format!("not a rev '{spec}'"));
        }
        // What a failed read decides is the object table's to say.
        let flags = super::revarg::Flags { not: uninteresting, cant_be_filename: true, committish: false };
        match operands.revision_arg(spec, flags) {
            Err(died) => return Err(died.0),
            Ok(super::revarg::Answer::Unresolved) => return Err(format!("bad revision '{spec}'")),
            Ok(super::revarg::Answer::Pended(pends)) => {
                for pend in pends {
                    if pend.uninteresting {
                        hidden.push(pend.id);
                    } else {
                        pending.push(pend.id);
                        paths.push(super::rev_list::operand_path(repo, &pend.name));
                    }
                }
                continue;
            }
            Ok(super::revarg::Answer::Sound) => {}
        }
        let (base, marked) = crate::objname::uninteresting_mark(spec);
        if !stdin_rev_resolves(repo, base) {
            return Err(format!("bad revision '{spec}'"));
        }
        let resolve = |name: &str| repo.rev_parse_single(name).ok().map(|id| id.detach());
        let mut file = |id: Option<ObjectId>, hide: bool| {
            if let Some(id) = id {
                if hide {
                    hidden.push(id)
                } else {
                    pending.push(id);
                    paths.push(Vec::new());
                }
            }
        };
        if let Some(range) = crate::objname::split_range(base) {
            let hide_ends = uninteresting ^ marked;
            let (a, b) = (resolve(range.a), resolve(range.b));
            if range.symmetric {
                if let (Some(a), Some(b)) = (a, b) {
                    if let Ok(bases) = repo.merge_bases_many(a, &[b]) {
                        for base in bases {
                            file(Some(base.detach()), !hide_ends);
                        }
                    }
                }
                file(a, hide_ends);
            } else {
                file(a, !hide_ends);
            }
            file(b, hide_ends);
            continue;
        }
        if uninteresting ^ marked {
            file(resolve(base), true);
            continue;
        }
        // The ambiguity bracket above only reaches `get_oid_basic()`'s full-hex
        // branch. The plain-name warning under it carries no such gate, so stock
        // `printf dup | git pack-objects --revs --stdout` prints it.
        crate::objname::warn_ambiguous_refname(repo, base);
        if let Ok(id) = repo.rev_parse_single(base) {
            pending.push(id.detach());
            // `add_pending_object_with_path(revs, object, arg, oc.mode, oc.path)`
            // (revision.c:2247): the path a `<rev>:<path>` operand read the
            // object out of is the base its tree is walked under.
            paths.push(super::rev_list::operand_path(repo, base));
        }
    }
    Ok(())
}

/// Whether `handle_revision_arg()` would accept `spec`, which is the only thing
/// [`from_stdin_revs`] needs from it: a range is accepted when both endpoints
/// resolve (`handle_dotdot_1()`), and a `^!` / `^@` / `^-<n>` operand when the
/// name in front of the mark does (`add_parents_only()`), neither of which a
/// bare `rev_parse_single()` spells.
fn stdin_rev_resolves(repo: &gix::Repository, spec: &str) -> bool {
    if let Some(range) = crate::objname::split_range(spec) {
        return repo.rev_parse_single(range.a).is_ok() && repo.rev_parse_single(range.b).is_ok();
    }
    repo.rev_parse_single(crate::objname::parents_only_base(spec)).is_ok()
}

/// The rev-list half of [`collect_counts`]: tips, their ancestry, and the trees
/// and blobs hanging off every commit reached.
fn rev_list_objects(
    repo: &gix::Repository,
    st: &State,
    stdin: &[u8],
    edges: &mut Vec<ObjectId>,
    inventory: &PackInventory,
    names: Option<&mut std::collections::HashMap<ObjectId, Vec<u8>>>,
) -> Result<Vec<ObjectId>, String> {
    let sparse = pack_sparse(repo, st.sparse);
    let mut operands = super::revarg::Operands::new(repo);
    // `revs->pending`, in the order git fills it. `cmd_pack_objects()` builds the
    // rev-list argv as `--all`, `--reflog`, `--indexed-objects`, then the stdin
    // specs, and `setup_revisions()` adds each option's objects as it reaches it,
    // so this order is the order the traversal will see them in. Tips stay
    // unpeeled: an annotated tag's own object belongs in the pack, and
    // `handle_commit()` is what peels it.
    let mut pending: Vec<ObjectId> = Vec::new();
    // Each pending entry's `path` (`struct object_array_entry`), the base
    // `traverse_non_commits()` walks a tree under; empty for every entry but an
    // index or cache-tree one and a `<rev>:<path>` operand.
    let mut paths: Vec<Vec<u8>> = Vec::new();
    let mut from_stdin: Vec<ObjectId> = Vec::new();
    // The `UNINTERESTING` half: what the walk must not reach.
    let mut hidden: Vec<ObjectId> = Vec::new();

    pend_rev_list_options(
        repo,
        st.all,
        st.reflog,
        st.indexed_objects,
        super::prune::PrunedReflogWarning::Print,
        &mut pending,
        &mut paths,
    )?;

    // ```c
    // if (stdin_packs) {
    //         read_stdin_packs(stdin_packs, rev_list_unpacked);
    // } else if (cruft) {
    //         read_cruft_objects();
    // } else if (!use_internal_rev_list) {
    //         read_object_list_from_stdin();
    // } else {
    //         [...] get_object_list(&revs, &rp);
    // }
    // ```
    //
    // (builtin/pack-objects.c:5388-5404.) What stdin *is* turns on
    // `use_internal_rev_list` alone — not on `--revs`, which is only one of the
    // options that sets it. `--all` on its own makes stdin a list of revisions
    // too, and `--thin` does as well (:5233-5234).
    if st.internal_rev_list_at_stdin() {
        from_stdin_revs(repo, &mut operands, stdin, &mut pending, &mut paths, &mut hidden)?;
    } else {
        from_stdin = read_object_list_from_stdin(
            stdin,
            repo.object_hash().len_in_hex(),
            edges,
            names.unwrap_or(&mut std::collections::HashMap::new()),
        )?;
    }

    // An id read off stdin becomes a pack entry *as it stands*: with no internal
    // rev list there is no traversal, so `add_object_entry()` adds that one
    // object and nothing under it — naming a commit packs the commit, not its
    // tree. git checks nothing at that point either, so an id that resolves to
    // no object stays in the list and becomes `unable to read <oid>` when the
    // write reaches it. Both are why these bypass the traversal, which expands
    // trees and can only report objects it could read.
    let mut out = from_stdin;
    // `revs->unpacked`: `--unpacked` reaches the rev list unless `--stdin-packs`
    // took it over (builtin/pack-objects.c:5343-5346), and this is not that path.
    // The filter runs inside the traversal (`list_objects_filter__filter_object()`,
    // list-objects-filter.c:799-822), so a bare object list is never filtered.
    let mut walked = traverse_revs(
        repo,
        &mut operands,
        &pending,
        &paths,
        &hidden,
        sparse,
        st.unpacked.then_some(inventory),
        st.filter.as_ref(),
        missing_action(st),
        &HashSet::new(),
        st.exclude_promisor_best_effort.then_some(inventory),
    )?;
    if st.delta_islands {
        // `--topo-order` joins the rev list under islands
        // (builtin/pack-objects.c:5440-5441): the same objects, shown in the
        // topological walk's order.
        let wanted: HashSet<ObjectId> = walked.into_iter().collect();
        walked = traverse_commit_list_topo(repo, pending.clone())
            .into_iter()
            .filter(|id| wanted.contains(id))
            .collect();
    }
    out.extend(walked);
    // `--thin` pushes `--objects-edge` (`--objects-edge-aggressive` under
    // `--shallow`) onto the internal rev list (builtin/pack-objects.c:5323-5327),
    // and `get_object_list()` runs `mark_edges_uninteresting(revs, show_edge,
    // sparse)` before the traversal (:4975), whose `show_edge()` makes each
    // edge commit a preferred base (:4494-4497). Without `--thin` the walk asks
    // for no edge at all.
    if st.thin && st.internal_rev_list_at_stdin() {
        *edges = walk_edges(repo, &pending, &hidden, st.shallow);
    }
    Ok(out)
}

/// The commits `mark_edges_uninteresting()` hands to `show_edge()`, in the order
/// it hands them over.
///
/// ```c
/// for (list = revs->commits; list; list = list->next) {
///         struct commit *commit = list->item;
///         if (commit->object.flags & UNINTERESTING) {
///                 mark_tree_uninteresting(revs->repo, ...);
///                 if (revs->edge_hint_aggressive && !(commit->object.flags & SHOWN)) {
///                         commit->object.flags |= SHOWN;
///                         show_edge(commit);
///                 }
///                 continue;
///         }
///         mark_edge_parents_uninteresting(commit, revs, show_edge);
/// }
/// ```
///
/// (list-objects.c:308-320; the `sparse` branch at :289-306 reaches the same
/// parents in the same order through `add_edge_parents()`, :255-281.) The walk
/// has a `^rev`, so `handle_commit()` set `revs->limited` and `limit_list()`
/// left only the interesting commits in `revs->commits`: the first arm is dead
/// and each edge is an UNINTERESTING parent of a commit the walk shows, taken
/// in parent order and reported once (`SHOWN`). `mark_parents_uninteresting()`
/// has painted the whole ancestry of every excluded commit, so "uninteresting"
/// is that closure, not the excluded tips alone.
///
/// The aggressive pass (:323-336) adds every excluded command-line operand that
/// is itself a commit; an annotated tag naming one contributes nothing.
fn walk_edges(repo: &gix::Repository, pending: &[ObjectId], hidden: &[ObjectId], aggressive: bool) -> Vec<ObjectId> {
    if hidden.is_empty() {
        return Vec::new();
    }
    // `handle_commit()` peels an excluded tag and marks its commit, so the
    // closure starts from the peeled ids.
    let peeled: Vec<ObjectId> = hidden
        .iter()
        .filter_map(|id| repo.find_object(*id).ok()?.peel_to_commit().ok().map(|c| c.id))
        .collect();
    let Ok(uninteresting) = super::log::ancestor_closure(repo, &peeled) else {
        return Vec::new();
    };
    let mut edges: Vec<ObjectId> = Vec::new();
    let mut shown: HashSet<ObjectId> = HashSet::new();
    for id in traversal_commits(repo, pending.to_vec()) {
        if uninteresting.contains(&id) {
            continue;
        }
        let Some((_, parents)) = commit_tree_and_parents(repo, id) else { continue };
        for parent in parents {
            if uninteresting.contains(&parent) && shown.insert(parent) {
                edges.push(parent);
            }
        }
    }
    if aggressive {
        for id in hidden {
            let is_commit = repo
                .find_object(*id)
                .is_ok_and(|object| object.kind == gix::object::Kind::Commit);
            if is_commit && shown.insert(*id) {
                edges.push(*id);
            }
        }
    }
    edges
}

/// `list-objects.c::traverse_commit_list()`: the order git shows objects in, and
/// so the order `add_object_entry()` fills `to_pack.objects` in.
///
/// Two phases, and the split between them is what makes the order what it is.
///
/// 1. **Commits.** `prepare_revision_walk()` peels every pending object: a tag
///    is re-added to `pending` under its own id and then followed, a commit is
///    appended to `revs->commits`, and a tree or blob stays in `pending`. That
///    list is then stably sorted by committer date, newest first — stably, so
///    equal dates keep pending order. `do_traverse()` pops it front to back,
///    showing each commit, appending its tree to `pending`, and inserting each
///    unseen parent with `commit_list_insert_by_date()`, which walks past every
///    entry whose date is `>=` its own and so lands *after* equal dates.
/// 2. **Everything else.** `traverse_trees_and_blobs()` walks `pending` in
///    order: a tag is shown, a blob is shown, and a tree is shown and then
///    descended into, entry by entry in tree order, recursing into subtrees as
///    they are met. Nothing is shown twice, so a tree whose contents an earlier
///    tree already covered contributes only itself.
///
/// A pending id naming nothing is dropped rather than fatal: `--reflog` routinely
/// names commits that have since been pruned, and git's `parse_object()` gives it
/// a NULL it skips.
pub(crate) fn traverse_commit_list(repo: &gix::Repository, pending: Vec<ObjectId>) -> Vec<ObjectId> {
    traverse(repo, pending, false)
}

/// [`traverse_commit_list`] with `--topo-order` on the walk, which
/// `cmd_pack_objects()` pushes onto its internal rev list whenever delta islands
/// are on (builtin/pack-objects.c:5440-5441): `show_commit()` propagates island
/// marks from each commit to its parents, so no commit may be shown before a
/// child that marks it.
///
/// Without a commit-graph `--topo-order` makes the walk `limited`
/// (revision.c:3195-3196), so `prepare_revision_walk()` runs `limit_list()` —
/// which takes the commits in the very date order phase 1 below produces — and
/// then `sort_in_topological_order(&revs->commits, REV_SORT_IN_GRAPH_ORDER)`
/// (revision.c:4053-4057); with one it is `init_topo_walk()` (:4058-4059),
/// which is not reproduced here. `do_traverse()` then pends each commit's tree as it
/// shows the commit, so the trees follow the topological order too.
pub(crate) fn traverse_commit_list_topo(repo: &gix::Repository, pending: Vec<ObjectId>) -> Vec<ObjectId> {
    traverse(repo, pending, true)
}

fn traverse(repo: &gix::Repository, pending: Vec<ObjectId>, topo: bool) -> Vec<ObjectId> {
    walk_named(repo, pending, topo, &WalkLimits::default()).into_iter().map(|shown| shown.id).collect()
}

/// One object `traverse_commit_list()` shows, with the arguments its callbacks
/// get.
pub(super) struct Shown {
    pub(super) id: ObjectId,
    pub(super) kind: gix::object::Kind,
    /// `show_object()`'s `name`; `None` for a commit, whose callback has none.
    pub(super) name: Option<Vec<u8>>,
}

/// What a `rev_info` a pack list set up keeps the walk from doing.
pub(super) struct WalkLimits<'a> {
    /// `revs.no_kept_objects`: `commit_early_ignore()` passes the commit over,
    /// its tree included, but its parents are still walked (revision.c:4233).
    pub(super) ignore_commit: &'a dyn Fn(&ObjectId) -> bool,
    /// `revs.include_check` and `include_check_obj`, answered "no": a commit's
    /// parents are not queued (revision.c:1133-1135) and a tree is not entered
    /// (list-objects.c:166-168).
    pub(super) stop_at: &'a dyn Fn(&ObjectId) -> bool,
    /// The objects `prepare_revision_walk()` marks `UNINTERESTING | SEEN` once
    /// the pending commits are in the list (revision.c:4043-4045, :3726-3734).
    /// None is shown or entered; a commit among them that was pending passes
    /// the mark on to its ancestors, and any other ends the walk there.
    pub(super) uninteresting: &'a dyn Fn(&ObjectId) -> bool,
}

impl Default for WalkLimits<'_> {
    fn default() -> Self {
        WalkLimits { ignore_commit: &|_| false, stop_at: &|_| false, uninteresting: &|_| false }
    }
}

/// [`traverse_commit_list`] under `limits`, each object with the name it is
/// shown under.
pub(super) fn walk_named(
    repo: &gix::Repository,
    pending: Vec<ObjectId>,
    topo: bool,
    limits: &WalkLimits<'_>,
) -> Vec<Shown> {
    let CommitWalk { commits, objects, .. } = walk_commits(repo, pending, topo, limits);
    let mut out: Vec<Shown> =
        commits.into_iter().map(|id| Shown { id, kind: gix::object::Kind::Commit, name: None }).collect();
    // Phase 2: `traverse_non_commits()` (list-objects.c:344-375). `objects`
    // grows only in phase 1, so the walk is over a fixed list.
    let mut seen: HashSet<ObjectId> = HashSet::new();
    for (id, name) in objects {
        show_non_commit(repo, id, name, &mut seen, limits, &mut out);
    }
    out
}

/// The commits [`traverse_commit_list`] shows, in the order it shows them, from
/// `pending` taken in the order given: its phase 1 without the trees and blobs.
/// `find_commits_for_midx_bitmap()` (midx-write.c:836-878) runs this walk with a
/// callback that only looks at commits.
pub(crate) fn traversal_commits(repo: &gix::Repository, pending: Vec<ObjectId>) -> Vec<ObjectId> {
    walk_commits(repo, pending, false, &WalkLimits::default()).commits
}

/// What phase 1 of [`traverse_commit_list`] leaves behind.
struct CommitWalk {
    /// The commits, in the order `show_commit()` sees them.
    commits: Vec<ObjectId>,
    /// `pending` after `prepare_revision_walk()` and the commit loop: the tags,
    /// trees and blobs named directly, then each shown commit's tree. Each has
    /// the name it is pending under, which only a tag's is not empty.
    objects: Vec<(ObjectId, Vec<u8>)>,
    /// What the walk reached and could not read as a commit.
    unread: Vec<ObjectId>,
}

/// Phase 1 of [`traverse_commit_list`]: `prepare_revision_walk()` and the commit
/// loop of `do_traverse()`.
fn walk_commits(repo: &gix::Repository, pending: Vec<ObjectId>, topo: bool, limits: &WalkLimits<'_>) -> CommitWalk {
    use gix::object::Kind;

    // `SEEN` as `handle_commit()` and `process_parents()` set it, on commits. A
    // tag, tree or blob gets it only once shown, by `traverse_non_commits()`.
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut out: Vec<ObjectId> = Vec::new();
    // `revs->commits`: (id, committer date), kept in git's date order.
    let mut queue: Vec<(ObjectId, i64)> = Vec::new();
    // What `prepare_revision_walk()` leaves in `pending`, plus the trees the
    // commit loop appends to it.
    let mut objects: Vec<(ObjectId, Vec<u8>)> = Vec::new();
    let mut unread: Vec<ObjectId> = Vec::new();

    // Phase 1a: `handle_commit()` per pending object.
    for id in pending {
        let mut id = id;
        // Bounded like git's own peel, so a cyclic tag chain cannot spin.
        for _ in 0..16 {
            let Ok(object) = repo.find_object(id) else {
                unread.push(id);
                break;
            };
            match object.kind {
                Kind::Tag => {
                    // `add_pending_object(revs, object, tag->tag)`: the tag
                    // object itself joins `pending` before its target is followed.
                    let tag = object.into_tag();
                    let Ok((name, target)) = tag.decode().map(|t| (t.name.to_vec(), t.target())) else {
                        objects.push((id, Vec::new()));
                        break;
                    };
                    objects.push((id, name));
                    id = target;
                }
                Kind::Commit => {
                    if seen.insert(id) {
                        let date = commit_date(repo, id);
                        queue.push((id, date));
                    }
                    break;
                }
                Kind::Tree | Kind::Blob => {
                    objects.push((id, Vec::new()));
                    break;
                }
            }
        }
    }

    // `commit_list_sort_by_date()` — a stable merge sort, newest first.
    queue.sort_by(|a, b| b.1.cmp(&a.1));

    // Phase 1b: `do_traverse()`'s commit loop. Under `topo` it is
    // `limit_list()`'s instead, which shows nothing: the trees are pended once
    // the list is sorted.
    let mut parents_of: std::collections::HashMap<ObjectId, Vec<ObjectId>> = std::collections::HashMap::new();
    let mut trees: std::collections::HashMap<ObjectId, ObjectId> = std::collections::HashMap::new();
    // The commits an uninteresting child marked, `mark_parents_uninteresting()`.
    let mut marked: HashSet<ObjectId> = HashSet::new();
    let mut at = 0usize;
    while at < queue.len() {
        let (id, _) = queue[at];
        let uninteresting = (limits.uninteresting)(&id) || marked.contains(&id);
        at += 1;
        let Ok(object) = repo.find_object(id) else {
            unread.push(id);
            continue;
        };
        // `parse_commit_buffer()` reads the tree and the parents whatever the
        // idents behind them hold (commit.c:516-598).
        let Ok(info) = gix::objs::commit::walk::WalkInfo::from_bytes(&object.data, object.id.kind()) else {
            unread.push(id);
            continue;
        };
        let (tree, parents) = (info.tree, grafted_parents(repo, id, info.parents.into_vec()));
        if topo {
            parents_of.insert(id, parents.clone());
            trees.insert(id, tree);
            out.push(id);
        } else if !uninteresting && !(limits.ignore_commit)(&id) {
            // `add_pending_tree()` runs *before* `show_commit()`, but the tree
            // joins `pending` while the commit joins the output, so the two
            // never interleave.
            objects.push((tree, Vec::new()));
            out.push(id);
        }
        if (limits.stop_at)(&id) {
            continue;
        }
        for parent in parents {
            if uninteresting {
                mark_uninteresting_from(repo, parent, &seen, limits, &mut marked);
            }
            if (limits.uninteresting)(&parent) || !seen.insert(parent) {
                continue;
            }
            let date = commit_date(repo, parent);
            // `commit_list_insert_by_date()`: before the first entry with a
            // strictly smaller date, i.e. after every entry of equal date. Only
            // the unpopped tail is a list in git, so the search starts there.
            let pos = queue[at..]
                .iter()
                .position(|(_, d)| *d < date)
                .map_or(queue.len(), |i| at + i);
            queue.insert(pos, (parent, date));
        }
    }
    if topo {
        out = super::rev_list::topo_sort(&out, &parents_of, None);
        for id in &out {
            if let Some(&tree) = trees.get(id) {
                objects.push((tree, Vec::new()));
            }
        }
    }
    CommitWalk { commits: out, objects, unread }
}

/// `process_parents()` on a parent of an uninteresting commit
/// (revision.c:1149-1162): mark it, then through `mark_parents_uninteresting()`
/// its parents and, as far as the commits are parsed, which those in `seen`
/// are, theirs.
fn mark_uninteresting_from(
    repo: &gix::Repository,
    parent: ObjectId,
    seen: &HashSet<ObjectId>,
    limits: &WalkLimits<'_>,
    marked: &mut HashSet<ObjectId>,
) {
    let parents_of = |id: ObjectId| -> Vec<ObjectId> {
        repo.find_object(id)
            .ok()
            .and_then(|object| gix::objs::commit::walk::WalkInfo::from_bytes(&object.data, object.id.kind()).ok())
            .map_or_else(Vec::new, |info| info.parents.into_vec())
    };
    marked.insert(parent);
    let mut pending = parents_of(parent);
    while let Some(id) = pending.pop() {
        if !(limits.uninteresting)(&id) && marked.insert(id) && seen.contains(&id) {
            pending.extend(parents_of(id));
        }
    }
}

/// One entry of `revs->pending` as `traverse_non_commits()` shows it, under
/// `name`: a tag or blob by itself, a tree with its contents. An object already
/// shown, or that cannot be read, is passed over.
fn show_non_commit(
    repo: &gix::Repository,
    id: ObjectId,
    name: Vec<u8>,
    seen: &mut HashSet<ObjectId>,
    limits: &WalkLimits<'_>,
    out: &mut Vec<Shown>,
) {
    if seen.contains(&id) || (limits.uninteresting)(&id) {
        return;
    }
    let Ok(object) = repo.find_object(id) else { return };
    let kind = object.kind;
    drop(object);
    if kind == gix::object::Kind::Tree {
        process_tree(repo, id, &mut name.clone(), seen, limits, out);
    } else {
        seen.insert(id);
        out.push(Shown { id, kind, name: Some(name) });
    }
}

/// `process_tree()` (list-objects.c:149-219): show the tree `id` under `path`
/// and descend into it in entry order, recursing into each subtree as it is met.
/// A gitlink names a commit in another repository and is not followed, exactly
/// as `process_tree_contents()` skips it. `path` is restored on return.
fn process_tree(
    repo: &gix::Repository,
    id: ObjectId,
    path: &mut Vec<u8>,
    seen: &mut HashSet<ObjectId>,
    limits: &WalkLimits<'_>,
    out: &mut Vec<Shown>,
) {
    use gix::object::Kind;
    if seen.contains(&id) || (limits.uninteresting)(&id) || (limits.stop_at)(&id) {
        return;
    }
    let Ok(object) = repo.find_object(id) else { return };
    let is_tree = object.kind == Kind::Tree;
    drop(object);
    seen.insert(id);
    out.push(Shown { id, kind: Kind::Tree, name: Some(path.clone()) });
    let entries = is_tree.then(|| tree_entries(repo, id)).flatten().unwrap_or_default();
    let baselen = path.len();
    for (child, filename, child_is_tree) in entries {
        if baselen != 0 {
            path.push(b'/');
        }
        path.extend_from_slice(&filename);
        if child_is_tree {
            process_tree(repo, child, path, seen, limits, out);
        } else if !(limits.uninteresting)(&child) && seen.insert(child) {
        // ```c
        // else {
        //         struct blob *b = lookup_blob(ctx->revs->repo, &entry.oid);
        //         ...
        //         process_blob(ctx, b, base, entry.path);
        // }
        // ```
        //
        // (`process_tree_contents()`, list-objects.c:136-145, and `process_blob()`
        // at :51-93.) Neither `lookup_blob()` nor `process_blob()` reads the
        // object: the blob is *listed* on the strength of the tree entry that
        // names it, and only whoever consumes the list finds out whether it is
        // here. That is what puts a partial clone's filtered-out blobs in front
        // of `pack-objects`, where [`prefetch_to_pack`] either obtains them or
        // refuses to build the pack — where dropping them here made
        // `upload-pack` answer a clone with a pack that silently lacked three
        // blobs.
            out.push(Shown { id: child, kind: Kind::Blob, name: Some(path.clone()) });
        }
        path.truncate(baselen);
    }
}

/// The committer date the date-ordered commit list is built on. A commit that
/// will not decode sorts as if it were epoch-old, which is where git's own
/// `parse_commit()` failure leaves it.
fn commit_date(repo: &gix::Repository, id: ObjectId) -> i64 {
    repo.find_object(id)
        .ok()
        .and_then(|o| o.try_into_commit().ok())
        .map_or(0, |c| walk_date(&c))
}

/// `commit->date` as `parse_commit_date()` reads it (commit.c:128-194): 0 when
/// the author or committer line cannot be read, never a failed parse.
fn walk_date(commit: &gix::Commit<'_>) -> i64 {
    gix::objs::commit::walk::WalkInfo::from_bytes(&commit.data, commit.id().kind()).map_or(0, |info| info.date)
}

/// The objects the `pack-objects` child of `repack --filter=<spec>` shows: its
/// `--all --reflog --indexed-objects` walk with the filter run inside it
/// (builtin/repack.c:350-352, builtin/pack-objects.c:4904-4999), `--unpacked`
/// when the repack is incremental, and `marked` (a promisor pack's objects,
/// under `--exclude-promisor-objects`) never walked. `Err` is the text of
/// the child's `die()`.
pub(crate) fn filtered_walk(
    repo: &gix::Repository,
    filter: &FilterOptions,
    unpacked: bool,
    marked: &HashSet<ObjectId>,
) -> Result<HashSet<ObjectId>, String> {
    let mut pending = Vec::new();
    let mut paths = Vec::new();
    // The child's reflog walk is the one that warns; the caller's own pass
    // over the same reflogs already did.
    pend_rev_list_options(
        repo,
        true,
        true,
        true,
        super::prune::PrunedReflogWarning::Silent,
        &mut pending,
        &mut paths,
    )?;
    let inventory = unpacked.then(|| PackInventory::load(repo, &PackScan::default()));
    let shown = traverse_revs(
        repo,
        &mut super::revarg::Operands::new(repo),
        &pending,
        &paths,
        &[],
        true,
        inventory.as_ref(),
        Some(filter),
        MissingAction::Error,
        marked,
        None,
    )?;
    Ok(shown.into_iter().collect())
}

/// The pending entries `cmd_pack_objects()`'s `--all`, `--reflog` and
/// `--indexed-objects` put in its rev-list argv, in that fixed order
/// (builtin/pack-objects.c:5331-5342), each with its `path`.
fn pend_rev_list_options(
    repo: &gix::Repository,
    all: bool,
    reflog: bool,
    indexed_objects: bool,
    reflog_warning: super::prune::PrunedReflogWarning,
    pending: &mut Vec<ObjectId>,
    paths: &mut Vec<Vec<u8>>,
) -> Result<(), String> {
    if all {
        if let Ok(platform) = repo.references() {
            if let Ok(all) = platform.all() {
                for reference in all {
                    let Ok(mut reference) = reference else { continue };
                    if let Ok(id) = reference.follow_to_object() {
                        // ```c
                        // if (!repo_has_object_file(repo, oid)) {
                        //         error(_("%s does not point to a valid object!"), refname);
                        //         return 0;
                        // }
                        // ```
                        //
                        // (`ref_resolves_to_object()`, refs.c) and then, because the ref was
                        // still pended, `die("bad object %s", name)` from `get_reference()`
                        // (revision.c). A pack built from a ref list that quietly dropped
                        // one would be missing whatever only that ref reaches.
                        if repo.find_object(id).is_err() {
                            let name = reference.name().as_bstr().to_string();
                            eprintln!("error: {name} does not point to a valid object!");
                            return Err(format!("bad object {name}"));
                        }
                        pending.push(id.detach());
                        paths.push(Vec::new());
                    }
                }
            }
        }
        // A symbolic HEAD repeats a ref already collected; a detached one is
        // only reachable here.
        if let Ok(head) = repo.head() {
            if let Some(id) = head.id() {
                pending.push(id.detach());
                paths.push(Vec::new());
            }
        }
    }

    if reflog {
        pending.extend(
            super::prune::add_reflogs_to_pending(repo, false, reflog_warning)
                .map_err(|e| e.to_string())?,
        );
        paths.resize(pending.len(), Vec::new());
    }

    if indexed_objects {
        if let Ok(index) = repo.index_or_empty() {
            for entry in index.entries() {
                // git's `add_index_objects_to_pending()` skips gitlinks, whose
                // ids name commits in another repository; a blob is pended
                // under its index path (revision.c:1822-1824).
                if entry.mode != gix::index::entry::Mode::COMMIT {
                    pending.push(entry.id);
                    paths.push(entry.path(&index).to_vec());
                }
            }
            if let Some(tree) = index.tree() {
                push_cache_tree(tree, &mut Vec::new(), pending, paths);
            }
        }
    }
    Ok(())
}

/// `add_cache_tree()` (revision.c:1749-1769): add every valid cache-tree id,
/// recursively, each under its directory's path. A section with no entry count
/// is invalid and its id meaningless, which git skips via `entry_count >= 0`.
fn push_cache_tree(
    tree: &gix::index::extension::Tree,
    path: &mut Vec<u8>,
    out: &mut Vec<ObjectId>,
    paths: &mut Vec<Vec<u8>>,
) {
    let baselen = path.len();
    if tree.num_entries.is_some() {
        out.push(tree.id);
        paths.push(path.clone());
    }
    for child in &tree.children {
        if baselen != 0 {
            path.push(b'/');
        }
        path.extend_from_slice(&child.name);
        push_cache_tree(child, path, out, paths);
        path.truncate(baselen);
    }
}

/// The order `strmap_for_each_entry()` visits `keys`, inserted in the given
/// order into a fresh `STRMAP_INIT` (git 2.55.0 hashmap.c, strmap.c).
///
/// `strhash()` is 32-bit FNV-1 (hashmap.c:10-16). The table starts at
/// `HASHMAP_INITIAL_SIZE` 64 buckets and quadruples once the count passes 80%
/// of the size (hashmap.c:70-92, `hashmap_add()` :232-250); an entry goes to
/// bucket `hash & (tablesize - 1)` at the *head* of its chain, and `rehash()`
/// (:115-133) re-inserts old buckets in index order, head-first again.
/// `hashmap_iter_next()` (:295-309) walks buckets in index order, each chain
/// from its head.
pub(super) fn strmap_iteration_order(keys: &[Vec<u8>]) -> Vec<&[u8]> {
    fn strhash(key: &[u8]) -> u32 {
        key.iter().fold(0x811c_9dc5_u32, |hash, &c| hash.wrapping_mul(0x0100_0193) ^ u32::from(c))
    }
    fn head_insert(table: &mut [Vec<usize>], hash: u32, entry: usize) {
        let bucket = (hash as usize) & (table.len() - 1);
        table[bucket].insert(0, entry);
    }
    let hashes: Vec<u32> = keys.iter().map(|k| strhash(k)).collect();
    let mut table: Vec<Vec<usize>> = vec![Vec::new(); 64];
    for (n, &hash) in hashes.iter().enumerate() {
        head_insert(&mut table, hash, n);
        if n + 1 > table.len() * 80 / 100 {
            let grown = table.len() << 2;
            let old = std::mem::replace(&mut table, vec![Vec::new(); grown]);
            for entry in old.into_iter().flatten() {
                head_insert(&mut table, hashes[entry], entry);
            }
        }
    }
    table.into_iter().flatten().map(|n| keys[n].as_slice()).collect()
}

/// `compute_default_attr_source()` (git 2.55.0 attr.c:1201-1228) as the first
/// `git_check_attr()` reaches it: `--attr-source`/`GIT_ATTR_SOURCE` naming
/// nothing `repo_get_oid_treeish()` resolves is `die(_("bad --attr-source or
/// GIT_ATTR_SOURCE"))`. `attr.tree` sets `ignore_bad_attr_tree`, so only the
/// environment can make this fatal.
///
/// `pack-objects` makes that first check from `no_try_delta()`
/// (builtin/pack-objects.c:1514-1523) as soon as it adds an object to the
/// packing list, so an empty set never dies. Returns the `fatal:` body.
pub(crate) fn bad_default_attr_source(repo: &gix::Repository) -> Option<&'static str> {
    let spec = std::env::var("GIT_ATTR_SOURCE").ok()?;
    crate::objname::resolve(repo, &spec)
        .is_none()
        .then_some("bad --attr-source or GIT_ATTR_SOURCE")
}

/// git's `k`/`m`/`g` magnitude grammar, as `blob:limit=` uses it.
pub(super) fn magnitude(v: &str) -> Option<u64> {
    let (body, scale) = match v.chars().last() {
        Some('k' | 'K') => (&v[..v.len() - 1], 1024),
        Some('m' | 'M') => (&v[..v.len() - 1], 1024 * 1024),
        Some('g' | 'G') => (&v[..v.len() - 1], 1024 * 1024 * 1024),
        _ => (v, 1),
    };
    body.parse::<u64>().ok()?.checked_mul(scale)
}

/// Remove repeats while keeping first-seen order, which is the order objects are
/// written to the pack.
fn dedup(ids: &mut Vec<ObjectId>) {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.retain(|id| seen.insert(*id));
}

/// git's on-disk identifier for a hash function, as the `.rev` header carries it.
pub(super) fn hash_id(kind: gix::hash::Kind) -> u32 {
    match kind {
        gix::hash::Kind::Sha1 => 1,
        _ => 2,
    }
}

/// Append the hash of everything written so far, which is how every one of
/// git's pack artifacts terminates.
pub(super) fn append_checksum(bytes: &mut Vec<u8>, kind: gix::hash::Kind) -> Result<()> {
    let mut hasher = gix::hash::hasher(kind);
    hasher.update(&bytes[..]);
    bytes.extend_from_slice(hasher.try_finalize()?.as_slice());
    Ok(())
}

/// `odb_mkstemp(&tmpname, "pack/tmp_<kind>_XXXXXX")` — the temporary an artifact
/// is built under before it is renamed into place. `<kind>` is the destination's
/// extension, exactly as git names them: `tmp_pack_`, `tmp_idx_`, `tmp_rev_`,
/// `tmp_mtimes_`.
///
/// The suffix only has to be unique within this run; `mkstemp`'s six random
/// characters and this pid/slot pair are equally arbitrary to every reader.
fn temp_artifact_path(pack_dir: &std::path::Path, dest: &str, slot: usize) -> std::path::PathBuf {
    let kind = std::path::Path::new(dest)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("pack");
    pack_dir.join(format!("tmp_{kind}_{}{slot}", std::process::id()))
}

/// Write one pack artifact to its temporary, reporting a failure the way git
/// does: a path it cannot create is diagnosed twice, once for the write and once
/// for the rename that never happened. `dest` names the file in the diagnostic
/// even though `tmp` is what is being written, because that is the name git's
/// message carries.
fn write_artifact(
    tmp: &std::path::Path,
    dest: &str,
    bytes: &[u8],
    fsync: &crate::config::FsyncPolicy,
    component: crate::config::FsyncComponent,
) -> Option<ExitCode> {
    let path = tmp;
    let _ = std::fs::remove_file(path);
    match std::fs::write(path, bytes) {
        // git leaves `.pack`, `.idx`, `.rev` and `.mtimes` world-readable but
        // immutable. A filesystem that refuses the mode is not fatal — git does
        // not check either.
        Ok(()) => {
            use std::os::unix::fs::PermissionsExt;
            // Harden before the mode change, while the file is still writable:
            // `core.fsync=pack` covers the pack itself and `pack-metadata` its
            // `.idx`/`.rev`/`.mtimes` companions, which is the split git uses.
            fsync.harden_path(component, path);
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444));
            None
        }
        Err(err) => {
            eprintln!("error: unable to write file {dest}: {}", errno_text(&err));
            eprintln!("fatal: unable to rename temporary file to '{dest}'");
            Some(ExitCode::from(128))
        }
    }
}

/// `strerror(errno)` on its own, which is what git's `%s` of `strerror` prints.
/// Rust appends its own ` (os error <n>)` to the same text; that suffix is the
/// only difference, so removing it leaves git's string exactly.
fn errno_text(err: &std::io::Error) -> String {
    let rendered = err.to_string();
    match rendered.find(" (os error ") {
        Some(at) => rendered[..at].to_string(),
        None => rendered,
    }
}

/// Walk `args` exactly the way git's parse-options walks them, emitting git's
/// diagnostics verbatim on the first entry it rejects.
fn parse(args: &[String]) -> Parsed {
    let mut st = State::default();
    // git's `cmd_pack_objects` starts with progress on and clears it when stderr
    // is not a terminal, so a run on a terminal reports without being asked and a
    // piped one stays silent. `-q` and `--progress` then override, last one wins.
    st.progress = u8::from(crate::progress::enabled(false));
    let mut end_of_opts = false;
    let mut i = 0;

    while i < args.len() {
        let a = args[i].as_str();

        if end_of_opts || !a.starts_with('-') || a == "-" {
            st.positionals.push(a.to_string());
            i += 1;
            continue;
        }

        if a == "--" {
            end_of_opts = true;
            i += 1;
            continue;
        }

        if let Some(body) = a.strip_prefix("--") {
            // `if (internal_help && !strcmp(arg + 2, "help-all"))`
            // (parse-options.c:1124): checked before any table lookup, at
            // whatever position the option loop has reached, and rendered
            // `USAGE_FULL` — which for `pack-objects` means the block with the
            // hidden `--write-bitmap-index-quiet` left in.
            if body == "help-all" {
                return Parsed::Exit(super::show_usage(USAGE_ALL));
            }
            match long_opt(body, args, &mut i, &mut st) {
                Some(code) => return Parsed::Exit(code),
                None => continue,
            }
        }

        // Clustered short switches; `pack-objects` declares only `-q` (plus the
        // implicit `-h`).
        match short_opts(&a[1..], &mut i, &mut st) {
            Some(code) => return Parsed::Exit(code),
            None => continue,
        }
    }

    // `if (progress && all_progress_implied) progress = 2;` (:5352-5353).
    if st.progress != 0 && st.all_progress_implied {
        st.progress = 2;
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

    let (idx, negated) = match resolve_long(body) {
        Resolved::Unique(idx, negated) => (idx, negated),
        Resolved::Ambiguous(first, second) => {
            // `PARSE_OPT_HELP_ERROR`: the message and the block, both on stderr —
            // and it echoes the argument as typed, `=<value>` and all.
            return Some(super::ambiguous_option(body, &first, &second, USAGE));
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
        set_long(def.long, None, false, st);
        *i += 1;
        return None;
    }

    let value = match def.kind {
        Kind::Bool => None,
        // `PARSE_OPT_OPTARG` only ever reads a value glued on with `=`.
        Kind::OptStr => Some(inline.unwrap_or("")),
        _ => match inline {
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

    if let Some(v) = value {
        if let Some(code) = check_value(def, &shown, v) {
            return Some(code);
        }
    }

    set_long(def.long, value, true, st);
    *i += 1;
    None
}

/// Validate a value against the option's parse-options type and, for the four
/// options git validates in a callback, against that callback's own grammar.
///
/// The type diagnostics exit 129; the callback ones are `die()`s and exit 128.
/// Both fire during the parse walk, so they are reported in argv order and
/// before the no-output usage check.
fn check_value(def: &OptDef, shown: &str, v: &str) -> Option<ExitCode> {
    // The shared parse-options grammar: base 0 and a `k`/`m`/`g` suffix, with
    // git's bound for the option's target — `int` for `OPT_INTEGER`, `size_t`
    // for the byte counts, which is why the latter's range clause reads `[0,-1]`.
    let name = crate::optint::long_opt(shown);
    match def.kind {
        Kind::Int => {
            if let Err(e) = crate::optint::integer(&name, v) {
                eprintln!("error: {e}");
                return Some(ExitCode::from(129));
            }
        }
        Kind::Magnitude => {
            if let Err(e) = crate::optint::unsigned(&name, v) {
                eprintln!("error: {e}");
                return Some(ExitCode::from(129));
            }
        }
        _ => {}
    }

    match def.long {
        "index-version" => check_index_version(v),
        "missing" if !MISSING_ACTIONS.contains(&v) => {
            Some(fatal(&format!("invalid value for '--missing': '{v}'")))
        }
        "stdin-packs" if !STDIN_PACKS_MODES.contains(&v) => {
            Some(fatal(&format!("invalid value for 'stdin-packs': '{v}'")))
        }
        "filter" => check_filter_spec(v),
        _ => None,
    }
}

/// git's `--filter` callback (`OPT_PARSE_LIST_OBJECTS_FILTER` →
/// `gently_parse_list_objects_filter`), which validates the spec while parsing
/// and `die()`s (exit 128) on the first rejection, in argv order — before the
/// no-output usage check ever runs. `None` when git accepts the spec.
///
/// Ported from git 2.55.0 `list-objects-filter-options.c`, with pack-objects'
/// `allow_auto_filter = false`. Only validation is ported here; the accepted
/// spec is folded into `State::filter` and run by [`traverse_revs`].
fn check_filter_spec(spec: &str) -> Option<ExitCode> {
    gently_parse_filter(spec.as_bytes()).err().map(|m| fatal(&m))
}

/// `gently_parse_list_objects_filter` with pack-objects' `allow_auto_filter = 0`,
/// reduced to its verdict: `Err(msg)` carries the exact text git puts after
/// `fatal: `. The grammar itself lives in [`super::list_objects_filter`].
pub(super) fn gently_parse_filter(arg: &[u8]) -> Result<(), String> {
    super::list_objects_filter::gently_parse_list_objects_filter(arg, false).map(drop)
}

/// git's `parse_index_version()` callback, which is `strtoul`-shaped rather than
/// parse-options-shaped: the number is read greedily, an optional `,<offset>`
/// tail follows, and anything left over is an error. Both diagnostics quote the
/// argument as written, which is why `--index-version=-1` reports "unsupported"
/// (the unsigned read wraps past 2) rather than "bad".
fn check_index_version(v: &str) -> Option<ExitCode> {
    let (version, rest) = strtoul(v, 10);
    if version > 2 {
        return Some(fatal(&format!("unsupported index version {v}")));
    }

    // The `,<offset>` tail is only read when a digit could follow the comma; a
    // bare trailing comma is left in `rest` and reported as a bad version.
    let (off32_limit, rest) = match rest.strip_prefix(',').filter(|t| !t.is_empty()) {
        Some(tail) => strtoul(tail, 0),
        None => (0, rest),
    };
    if !rest.is_empty() || off32_limit & 0x8000_0000 != 0 {
        return Some(fatal(&format!("bad index version '{v}'")));
    }
    None
}

/// C's `strtoul(s, &end, base)` for base 10 or 0 (`0x` hex, leading-`0` octal, else decimal): an
/// optional sign, then digits, wrapping on overflow and on a negative sign. Returns the value
/// and the unconsumed remainder (which is all of `s` when there are no digits).
fn strtoul(s: &str, base: u32) -> (u64, &str) {
    let original = s;
    // `strtoul` skips leading `isspace` bytes before the sign.
    let s = s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, digits_at) = match s.as_bytes().first() {
        Some(b'-') => (true, 1),
        Some(b'+') => (false, 1),
        _ => (false, 0),
    };
    let unsigned = &s[digits_at..];
    let (radix, prefix) = if base == 0 && (unsigned.starts_with("0x") || unsigned.starts_with("0X")) {
        (16, 2)
    } else if base == 0 && unsigned.starts_with('0') {
        (8, 0)
    } else {
        (10, 0)
    };
    let digits: String = unsigned[prefix..].chars().take_while(|c| c.is_digit(radix)).collect();
    if digits.is_empty() && prefix == 2 {
        // `0x` without a hex digit converts just the `0`.
        return (0, &unsigned[1..]);
    }
    if digits.is_empty() {
        // No conversion: `endptr` is the start of the string, whitespace included.
        return (0, original);
    }

    let mut value: u64 = 0;
    for c in digits.chars() {
        value = value
            .wrapping_mul(u64::from(radix))
            .wrapping_add(u64::from(c.to_digit(radix).unwrap_or(0)));
    }
    if negative {
        value = 0u64.wrapping_sub(value);
    }
    (value, &unsigned[prefix + digits.len()..])
}

/// Record the effect of long option `long`; `on` is false for the `--no-` form.
///
/// Only the flags the post-parse checks consult are tracked.
fn set_long(long: &str, value: Option<&str>, on: bool, st: &mut State) {
    match long {
        "stdout" => st.stdout = on,
        "include-tag" => st.include_tag = on,
        "honor-pack-keep" => st.honor_pack_keep = on,
        // `OPT_STRING_LIST`: each value appends, `--no-keep-pack` empties the list.
        "keep-pack" => match (on, value) {
            (true, Some(name)) => st.keep_packs.push(name.to_string()),
            _ => st.keep_packs.clear(),
        },
        "thin" => st.thin = on,
        "shallow" => st.shallow = on,
        // git's `--cruft-expiration` callback sets the `cruft` flag itself, so
        // the expiration alone is enough to reach every `--cruft` diagnostic,
        // and `--no-cruft-expiration` clears it again.
        "cruft" => st.cruft = on,
        "cruft-expiration" => {
            st.cruft = on;
            st.cruft_expiration = value.filter(|_| on).map(str::to_string);
        }
        "stdin-packs" => {
            st.stdin_packs = on;
            st.stdin_packs_follow = on && value == Some("follow");
        }
        "unpacked" => st.unpacked = on,
        "incremental" => st.incremental = on,
        "local" => st.local = on,
        "non-empty" => st.non_empty = on,
        // Both write into git's single `write_bitmap_index`; the hidden one
        // stores `WRITE_BITMAP_QUIET` rather than `WRITE_BITMAP_TRUE`, and every
        // `if (write_bitmap_index)` in pack-objects.c treats the two alike. The
        // one place they differ (pack-objects.c:1416, :1883) only decides whether
        // a `warning()` is printed when bitmaps have to be turned back off, and
        // this port emits neither warning.
        "write-bitmap-index" | "write-bitmap-index-quiet" => st.write_bitmap_index = on,
        "delta-islands" => st.delta_islands = on,
        // The three `OPT_BOOL`s whose "unset" state the post-parse defaults read
        // apart from their false state, so each is recorded as a tri-state.
        "sparse" => st.sparse = Some(on),
        "path-walk" => st.path_walk = Some(on),
        "use-bitmap-index" => st.use_bitmap_index = Some(on),
        // `option_parse_quiet()` (:4938-4950): `-q` clears the level, `--no-quiet`
        // sets 1 only when it is 0, so `--all-progress --no-quiet` stays at 2.
        "quiet" if on => st.progress = 0,
        "quiet" => st.progress = st.progress.max(1),
        // `OPT_SET_INT` stores its value, or 0 when negated.
        "progress" => st.progress = if on { 1 } else { 0 },
        "all-progress" => st.progress = if on { 2 } else { 0 },
        "all-progress-implied" => st.all_progress_implied = on,
        "exclude-promisor-objects" => st.exclude_promisor = on,
        "exclude-promisor-objects-best-effort" => st.exclude_promisor_best_effort = on,
        // The value was checked against [`MISSING_ACTIONS`] already.
        "missing" => {
            st.missing = match value.unwrap_or("") {
                "allow-any" => MissingAction::AllowAny,
                "allow-promisor" => MissingAction::AllowPromisor,
                _ => MissingAction::Error,
            }
        }
        "keep-unreachable" => {
            st.keep_unreachable = on;
            st.internal_rev_list |= on;
        }
        "unpack-unreachable" => {
            st.unpack_unreachable = on;
            // The table hands a bare `--unpack-unreachable` over as an empty value.
            st.unpack_unreachable_expiration = value.filter(|v| on && !v.is_empty()).map(str::to_string);
            st.internal_rev_list |= on;
        }
        "all" => {
            st.all = on;
            st.internal_rev_list |= on;
        }
        "reflog" => {
            st.reflog = on;
            st.internal_rev_list |= on;
        }
        "indexed-objects" => {
            st.indexed_objects = on;
            st.internal_rev_list |= on;
        }
        "revs" => {
            st.revs = on;
            st.internal_rev_list |= on;
        }
        "pack-loose-unreachable" => st.internal_rev_list |= on,
        // `opt_parse_list_objects_filter()` (list-objects-filter-options.c:314-324):
        // `--no-filter` is `list_objects_filter_set_no_filter()`, anything else
        // `parse_list_objects_filter()`, which [`check_filter_spec`] has already
        // run on this spec, so the fold cannot fail here.
        "filter" => match on {
            true => {
                let _ = parse_list_objects_filter(&mut st.filter, value.unwrap_or("").as_bytes(), false);
            }
            false => st.filter = None,
        },
        "compression" => st.compression = on.then(|| to_number(value.unwrap_or("0"))).flatten(),
        "name-hash-version" => {
            st.name_hash_version = on.then(|| to_number(value.unwrap_or("0"))).flatten();
        }
        "max-pack-size" => st.max_pack_size = on.then(|| to_number(value.unwrap_or("0"))).flatten(),
        // `--no-window`/`--no-depth`/`--no-threads` are `OPT_INTEGER` negations,
        // which parse-options resolves to zero rather than to "unset".
        "window" => st.window = Some(if on { to_number(value.unwrap_or("0")).unwrap_or(0) } else { 0 }),
        "depth" => st.depth = Some(if on { to_number(value.unwrap_or("0")).unwrap_or(0) } else { 0 }),
        "window-memory" => {
            st.window_memory = on
                .then(|| to_number(value.unwrap_or("0")))
                .flatten()
                .and_then(|n| u64::try_from(n).ok());
        }
        "threads" => st.threads = Some(if on { to_number(value.unwrap_or("0")).unwrap_or(0) } else { 0 }),
        "delta-base-offset" => st.delta_base_offset = Some(on),
        "reuse-delta" => st.reuse_delta = Some(on),
        "reuse-object" => st.reuse_object = Some(on),
        // Already validated by `check_index_version`, so the `strtoul` prefix is
        // the version and the rest is the `,<offset>` tail.
        "index-version" => {
            if let Some(v) = value {
                let (version, rest) = strtoul(v, 10);
                st.index_version = Some(version);
                // `if (*c == ',' && c[1]) popts->off32_limit = strtoul(c+1, &c, 0);`,
                // stored in a `uint32_t`.
                if let Some(tail) = rest.strip_prefix(',').filter(|t| !t.is_empty()) {
                    st.off32_limit = Some(strtoul(tail, 0).0 as u32);
                }
            }
        }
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

/// Resolve `body` — everything after `--`, **including** any `=<value>` — through
/// the shared `parse_long_opt()` port, and translate the entry it picked back
/// into an index into [`OPTS`].
///
/// The `=<value>` must be passed through rather than split off first: git's
/// `starts_with("no-", arg)` test (parse-options.c:569) reads the *whole*
/// argument, so `--n` names every negatable option while `--n=x` names only the
/// two whose spelling starts with `n`. Splitting first collapsed those into one
/// answer and made `git pack-objects --n=x` report a pair stock git does not
/// (`--name-hash-version or --no-name-hash-version` where stock says
/// `--non-empty or --name-hash-version`).
fn resolve_long(body: &str) -> Resolved {
    match super::resolve_long(LONG_OPTS, body) {
        super::Resolved::One(opt, negated) => {
            let idx = LONG_OPTS
                .iter()
                .position(|o| std::ptr::eq(o, opt))
                .expect("the entry came from LONG_OPTS");
            Resolved::Unique(idx, negated)
        }
        super::Resolved::Ambiguous(first, second) => Resolved::Ambiguous(first, second),
        super::Resolved::Unknown => Resolved::Unknown,
    }
}

/// Handle one clustered short-switch entry (`cluster` excludes the leading `-`).
/// `-q` is the only declared switch; `-h` is parse-options' built-in.
fn short_opts(cluster: &str, i: &mut usize, st: &mut State) -> Option<ExitCode> {
    for c in cluster.chars() {
        match c {
            'h' => {
                return Some(super::show_usage(USAGE));
            }
            // `-q` and `--progress` write the same flag, so the last one wins.
            'q' => st.progress = 0,
            other => {
                eprint!("error: unknown switch `{other}'\n{USAGE}");
                return Some(ExitCode::from(129));
            }
        }
    }
    *i += 1;
    None
}

/// The integer value of a string already accepted by [`check_value`], read with
/// the same shared grammar so `--window=0x10` is the sixteen git makes of it.
/// This is the number git's diagnostics print.
fn to_number(v: &str) -> Option<i64> {
    crate::optint::integer_prec(&crate::optint::long_opt(""), v, 8).ok()
}

/// Everything stock git checks after parsing and before it does any work, in
/// git's own order (each ordering below is pinned by an observed invocation).
///
/// The first check prints the bare usage block on stderr and exits 129; the rest
/// are `die()`s and exit 128.
fn preflight(st: &State, settings: Option<&crate::repo_settings::RepoSettings>) -> Option<ExitCode> {
    // `pack_to_stdout != !base_name`, plus git's rejection of a second
    // positional. Beats every `fatal:` below: `--compression=99` on its own
    // reports usage, not a bad compression level.
    if st.stdout == (st.positionals.len() == 1) || st.positionals.len() > 1 {
        eprint!("{USAGE}");
        return Some(ExitCode::from(129));
    }

    // `builtin/pack-objects.c:5216-5228`, which sits between the usage check
    // above (:5185) and the `bad pack compression level` die below (:5284):
    //
    // ```c
    // if (path_walk) {
    //         const char *option = NULL;
    //         if (!path_walk_filter_compatible(&filter_options))
    //                 option = "--filter";
    //         else if (use_delta_islands)
    //                 option = "--delta-islands";
    //         if (option) {
    //                 warning(_("cannot use %s with %s"), option, "--path-walk");
    //                 path_walk = 0;
    //         }
    // }
    // ```
    //
    // The walk itself is one of this module's stated gaps, so turning it back
    // off changes nothing here — but the warning does not depend on the walk,
    // and it is reachable from `pack.usePathWalk` alone, which is what makes
    // that key honoured rather than merely validated. `--filter` wins over
    // `--delta-islands` when both would fire, and the filter's own
    // `error: tree:<n> filter not supported by the path-walk API` is printed
    // first, from inside the compatibility check.
    if resolve_path_walk(st, settings) {
        let incompatible = match st.filter.as_ref() {
            Some(filter) => match path_walk_filter_compatible(filter) {
                Err(depth) => {
                    eprintln!("error: tree:{depth} filter not supported by the path-walk API");
                    Some("--filter")
                }
                Ok(()) => st.delta_islands.then_some("--delta-islands"),
            },
            None => st.delta_islands.then_some("--delta-islands"),
        };
        if let Some(option) = incompatible {
            eprintln!("warning: cannot use {option} with --path-walk");
        }
    }

    // Beats `--thin`: `pack-objects base --thin --compression=99` reports the
    // compression level.
    if let Some(level) = st.compression {
        if !(-1..=9).contains(&level) {
            return Some(fatal(&format!("bad pack compression level {level}")));
        }
    }

    // Beats `--thin` and everything after it, and loses to the compression
    // level: `--stdout --max-pack-size=1m --compression=99` reports the
    // compression level, while `--stdout --max-pack-size=1m --thin` and
    // `--stdout --max-pack-size=1m --cruft --revs` both report this. A zero size
    // is git's "unset", so it does not trip the check.
    if st.max_pack_size.is_some_and(|n| n != 0) && st.stdout {
        return Some(fatal("--max-pack-size cannot be used to build a pack for transfer"));
    }

    // Beats the conflicts below: `pack-objects base --thin --cruft --revs`
    // reports the thin pack.
    if st.thin && !st.stdout {
        return Some(fatal("--thin cannot be used to build an indexable pack"));
    }

    // Beats the rev-list checks: adding `--cruft --revs` to this pair still
    // reports the pair.
    if st.keep_unreachable && st.unpack_unreachable {
        return Some(fatal(
            "options '--keep-unreachable' and '--unpack-unreachable' cannot be used together",
        ));
    }

    // ```c
    // die_for_incompatible_opt2(stdin_packs, "--stdin-packs",
    //                           filter_options.choice, "--filter");
    // ```
    //
    // (builtin/pack-objects.c:5398-5399.) A `--no-filter` after the last
    // `--filter` leaves no choice, and so no conflict.
    if st.stdin_packs && st.filter.is_some() {
        return Some(fatal("options '--stdin-packs' and '--filter' cannot be used together"));
    }

    // `--unpacked` is deliberately absent from this condition: it is the one
    // rev-list-implying option documented as compatible with `--stdin-packs`,
    // and `--stdout --stdin-packs --unpacked` is accepted.
    if st.stdin_packs && st.rev_list_at_stdin_packs_check() {
        return Some(fatal("cannot use internal rev list with --stdin-packs"));
    }

    if st.stdin_packs && st.cruft {
        return Some(fatal(
            "options '--stdin-packs' and '--cruft' cannot be used together",
        ));
    }

    // Here `--unpacked` does count: `--stdout --cruft --unpacked` is rejected.
    // So does `--exclude-promisor-objects`, which has turned the internal rev
    // list on by the time this check runs even though it had not yet when the
    // `--stdin-packs` one above did.
    if st.cruft && (st.rev_list_at_cruft_check() || st.unpacked) {
        return Some(fatal("cannot use internal rev list with --cruft"));
    }

    // Last: `--stdout --name-hash-version=9 --cruft --revs` reports the cruft
    // conflict. A negative value selects git's default and is accepted.
    let version = st.settled_name_hash_version();
    if !(1..=2).contains(&version) {
        return Some(fatal(&format!("invalid --name-hash-version option: {version}")));
    }
    if version != 1 && st.writes_bitmap() {
        eprintln!("warning: currently, --write-bitmap-index requires --name-hash-version=1");
    }

    None
}

/// git's `die()` shape: `fatal: <msg>` on stderr, exit 128.
fn fatal(msg: &str) -> ExitCode {
    eprintln!("fatal: {msg}");
    ExitCode::from(128)
}

#[cfg(test)]
mod tests {
    use super::{Kind, Resolved, LONG_OPTS, OPTS, USAGE, USAGE_ALL};

    /// The two usage blocks differ by exactly the one `PARSE_OPT_HIDDEN` entry.
    ///
    /// They are separate literals because each has to be byte-identical to what
    /// stock git prints (4170 and 4265 bytes for 2.55.0), and a copy-paste edit
    /// to one of them is invisible until a differential run. Deriving the
    /// relationship here is the check: `--help-all` is `-h` plus two lines, in
    /// the position the table puts them, and nothing else.
    #[test]
    fn help_all_is_the_h_block_plus_the_hidden_entry() {
        const HIDDEN: &str = concat!(
            "    --[no-]write-bitmap-index-quiet\n",
            "                          write a bitmap index if possible\n",
        );
        let at = USAGE
            .find("    --[no-]filter <args>")
            .expect("the entry after the hidden one");
        let (head, tail) = USAGE.split_at(at);
        assert_eq!(USAGE_ALL, format!("{head}{HIDDEN}{tail}"));
        assert_eq!(USAGE.len(), 4170);
        assert_eq!(USAGE_ALL.len(), 4265);
    }

    /// Resolution runs off the shared `parse_long_opt()` port, and the entry it
    /// returns has to map back onto the [`OPTS`] row that says what the value
    /// does. The projection keeps the two index-parallel by construction; this
    /// pins that the mapping is actually round-tripping.
    #[test]
    fn every_name_resolves_to_its_own_row() {
        assert_eq!(LONG_OPTS.len(), OPTS.len());
        for (want, def) in OPTS.iter().enumerate() {
            match super::resolve_long(def.long) {
                Resolved::Unique(got, false) => assert_eq!(
                    got, want,
                    "--{} resolved to --{}",
                    def.long, OPTS[got].long
                ),
                _ => panic!("--{} did not resolve to itself", def.long),
            }
        }
    }

    /// The `PARSE_OPT_NONEG` entries of this table have no `--no-` spelling.
    ///
    /// Each `--no-` below was run against stock 2.55.0 and answered
    /// ``error: unknown option `no-<name>'`` at exit 129. `--no-all` is the
    /// deliberate exception: `--all` is `OPT_SET_INT_F(... PARSE_OPT_NONEG)` and
    /// contributes nothing, but `--all-progress` and `--all-progress-implied`
    /// are both negatable and both start with `all`, so stock answers
    /// ``ambiguous option: no-all (could be --no-all-progress or
    /// --no-all-progress-implied)``. A NONEG entry removes its own negation, not
    /// the negations of the names that happen to extend it.
    #[test]
    fn noneg_entries_have_no_negation() {
        for name in [
            "index-version",
            "max-pack-size",
            "window-memory",
            "unpacked",
            "reflog",
            "indexed-objects",
            "missing",
        ] {
            assert!(
                matches!(super::resolve_long(name), Resolved::Unique(..)),
                "--{name} should resolve"
            );
            assert!(
                matches!(super::resolve_long(&format!("no-{name}")), Resolved::Unknown),
                "--no-{name} must not resolve (the entry is PARSE_OPT_NONEG)"
            );
        }
        assert!(matches!(super::resolve_long("all"), Resolved::Unique(..)));
        match super::resolve_long("no-all") {
            Resolved::Ambiguous(a, b) => assert_eq!(
                (a.as_str(), b.as_str()),
                ("no-all-progress", "no-all-progress-implied")
            ),
            _ => panic!("--no-all names the two negatable options that extend `all'"),
        }
        // …and a negatable entry still negates, so the loop cannot pass by
        // resolving nothing at all.
        assert!(matches!(super::resolve_long("no-thin"), Resolved::Unique(..)));
    }

    /// `starts_with("no-", arg)` (parse-options.c:569) reads the argument
    /// *including* any `=<value>`, which is what separates these two answers.
    /// Both were taken from stock 2.55.0.
    #[test]
    fn an_attached_value_changes_which_names_are_ambiguous() {
        match super::resolve_long("n") {
            Resolved::Ambiguous(a, b) => {
                assert_eq!((a.as_str(), b.as_str()), ("name-hash-version", "no-name-hash-version"))
            }
            _ => panic!("--n names every negatable option at once"),
        }
        match super::resolve_long("n=x") {
            Resolved::Ambiguous(a, b) => {
                assert_eq!((a.as_str(), b.as_str()), ("non-empty", "name-hash-version"))
            }
            _ => panic!("--n=x names only the two spelled with a leading n"),
        }
    }

    /// The hidden entry is a real table row, so it shadows nothing and makes the
    /// visible `--write-bitmap-index` no longer reachable by abbreviation.
    #[test]
    fn the_hidden_entry_makes_write_bit_ambiguous() {
        match super::resolve_long("write-bit") {
            Resolved::Ambiguous(a, b) => assert_eq!(
                (a.as_str(), b.as_str()),
                ("write-bitmap-index", "write-bitmap-index-quiet")
            ),
            _ => panic!("--write-bit must be ambiguous"),
        }
        assert!(matches!(
            super::resolve_long("write-bitmap-index"),
            Resolved::Unique(..)
        ));
        let quiet = OPTS
            .iter()
            .find(|d| d.long == "write-bitmap-index-quiet")
            .expect("hidden entry present");
        assert!(quiet.kind == Kind::Bool, "the hidden entry takes no value");
    }
}
