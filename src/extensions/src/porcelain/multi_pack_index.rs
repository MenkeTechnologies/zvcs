//! `git multi-pack-index` — write, verify, expire and compact a multi-pack-index (MIDX).
//!
//! Covered: `write`, `verify`, `expire` and `repack` in their default (v1,
//! non-incremental) form and `write --bitmap`, `compact`'s argument handling and
//! chain lookup, the global `--object-dir=<dir>` / `--object-dir <dir>` /
//! `--no-object-dir` and `--progress` / `--no-progress` options, and the `-h`
//! usage blocks for the top level and for `write`, `verify`, `expire`,
//! `repack` and `compact`, along with git's exit code 129.
//!
//! `write` is a port of `write_midx_internal()` (midx-write.c): the packs an
//! existing MIDX names come first and keep their objects without their `.idx`
//! being opened, a damaged MIDX is diagnosed and ignored, and the file is left
//! alone when it already covers the packs found.
//! `gix_pack::multi_index::write_from_sources` emits it, with the preferred
//! pack's copy of a duplicate first, then the newest pack's, then the lowest
//! pack number's, as `midx_oid_compare()` orders them.
//!
//! `expire` is a port of `expire_midx_packs()`: tally how many MIDX entries
//! name each pack, drop every pack with a zero tally unless it is
//! `.keep`-protected or a cruft pack (`.mtimes`), and rewrite the MIDX without
//! them, leaving it untouched when nothing was dropped.
//!
//! `compact <from> <to>` collapses a range of MIDX chain layers. Its argument
//! handling and endpoint lookup are ported exactly (wrong argument count →
//! usage block and 129; an endpoint that names no layer → `fatal: could not
//! find MIDX: <arg>` and 128, `from` checked before `to`; identical endpoints →
//! `fatal: MIDX compaction endpoints must be unique` and 128). The lookup set is
//! the `multi-pack-index.d/multi-pack-index-chain` layer list when a chain
//! exists, and otherwise the flat MIDX's own trailing checksum, matching git's
//! treatment of a flat MIDX as a one-layer chain. Only the compaction itself is
//! unported — see below.
//!
//! Every sub-command honours `--` as its operand terminator exactly as git's
//! parse-options does: the first `--` ends option parsing and every following
//! token — including another `--` or a `--flag`-shaped word — is a literal
//! operand (an endpoint for `compact`, a rejected extra for the others). A
//! top-level `--` before any sub-command leaves git's `OPT_SUBCOMMAND` parser
//! with nothing to dispatch, so it reports `need a subcommand`.
//!
//! `repack` is ported, argument handling and execution alike. `-h`, the two
//! common options, the `--batch-size=<n>` `OPT_MAGNITUDE` grammar with git's
//! three distinct value diagnostics, the `--` terminator and the
//! leftover-operand usage block all match git byte-for-byte; the body follows
//! `midx_repack()` (midx.c:2006). It exits 0 with no output and no state change
//! when the object store has no MIDX, and whenever the fill step picks fewer
//! than two packs — `fill_included_packs_all()` over every present, non-`.keep`,
//! non-cruft pack when `--batch-size` is absent, and
//! `fill_included_packs_batch()` oldest-first under the size budget when it is
//! given. Otherwise every MIDX entry belonging to a picked pack is written into
//! one new pack by a `pack-objects` child, and the MIDX is rewritten over the
//! enlarged pack set. The old packs stay: `midx_repack()` unlinks nothing, which
//! is what leaves `expire` a job.
//!
//! `write --stdin-packs` reads a set of `.idx` basenames from stdin (git's
//! `read_packs_from_stdin()`) and indexes only the packs it names, ignoring any
//! existing MIDX; an empty resulting set is `error: no pack files to index.`
//! and exit 255.
//!
//! `write --refs-snapshot=<path>` (and its separate-argument form) is an
//! `OPT_FILENAME`, `:(optional)` and all. git only consults the snapshot when it
//! writes a multi-pack bitmap, so without `--bitmap` — or when an up-to-date MIDX
//! already has its bitmap — the file is never opened. With it, the snapshot's
//! `[+]<oid>` lines replace the ref walk that chooses which commits get an entry,
//! the `+` marking the ones the selection prefers (see [`read_refs_snapshot`]),
//! and a file that cannot be opened or holds a bad line dies as git's does,
//! leaving no MIDX behind. The snapshot does not touch the preferred pack:
//! `find_commits_for_midx_bitmap()` is its only reader (midx-write.c:1706).
//!
//! `write --preferred-pack=<name>` decides which copy of a duplicate object the
//! MIDX names and, with `--bitmap`, the pseudo-pack order the `RIDX` chunk and
//! the bitmap's bits are laid out in. A name that is not among the packs being
//! indexed is warned about, `unknown preferred pack: '<name>'`, and ignored.
//!
//! git's two `write` cross-flag validations run before any artifact is produced
//! and are reproduced as usage errors (exit 129): `--no-write-chain-file`
//! without `--incremental` (`cannot use --no-write-chain-file without
//! --incremental`, checked first) and `--base` without `--no-write-chain-file`
//! (`cannot use --base without --no-write-chain-file`). `--write-chain-file`
//! without `--incremental` is a no-op that still writes a flat MIDX, and is
//! accepted as such.
//!
//! Not covered — these `bail!` rather than producing a diverging artifact:
//!
//!   * `write --incremental` (with or without `--base=` /
//!     `--no-write-chain-file`), and the actual collapsing step of `compact`
//!     once both endpoints resolve — these read and write MIDX chain layers
//!     under `<objdir>/pack/multi-pack-index.d/`. `gix_pack::multi_index::Version`
//!     has only `V1`, the writer always emits zero base files, and the reader
//!     discards the base-file count outright (`multi_index/init.rs:100`:
//!     `let (_num_base_files, data) = data.split_at(1); // TODO: handle base
//!     files once it's clear what this does`), so a layer cannot even be read
//!     back correctly, let alone merged.
//!
//! `verify` is a port of `midx.c`'s `verify_midx_file()` over its own port of
//! `load_multi_pack_index()` — the single file or the incremental chain, with
//! the loader's `error()`, `warning()` and `die()` lines: the trailing
//! checksum, every pack the midx names, the OID order and every object's
//! offset against its pack's `.idx`, each problem a `midx_report()` line in
//! the order libc's `qsort()` groups the objects by pack, with git's four
//! meters under `--progress` (on by default when stderr is a terminal).
//! `git fsck` runs it as a child for every source it scans.

use anyhow::{bail, Result};
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::odb::pack::multi_index;

/// Top-level usage block, byte-for-byte (730 bytes including the trailing blank
/// line). Printed on `-h` (stdout) and for a usage error (stderr).
const USAGE: &str = "\
usage: git multi-pack-index [<options>] write [--preferred-pack=<pack>]
         [--[no-]bitmap] [--[no-]incremental] [--[no-]stdin-packs]
         [--refs-snapshot=<path>] [--[no-]write-chain-file]
         [--base=<checksum>]
   or: git multi-pack-index [<options>] compact [--[no-]incremental]
         [--[no-]bitmap] [--base=<checksum>] [--[no-]write-chain-file]
         <from> <to>
   or: git multi-pack-index [<options>] verify
   or: git multi-pack-index [<options>] expire
   or: git multi-pack-index [<options>] repack [--batch-size=<size>]

    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting

";

/// `git multi-pack-index write -h` (988 bytes).
const WRITE_USAGE: &str = "\
usage: git multi-pack-index [<options>] write [--preferred-pack=<pack>]
         [--[no-]bitmap] [--[no-]incremental] [--[no-]stdin-packs]
         [--refs-snapshot=<path>] [--[no-]write-chain-file]
         [--base=<checksum>]

    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting
    --[no-]preferred-pack <preferred-pack>
                          pack for reuse when computing a multi-pack bitmap
    --[no-]bitmap         write multi-pack bitmap
    --[no-]base <checksum>
                          base MIDX for incremental writes
    --[no-]incremental    write a new incremental MIDX
    --[no-]write-chain-file
                          write the multi-pack-index chain file
    --[no-]stdin-packs    write multi-pack index containing only given indexes
    --[no-]refs-snapshot <file>
                          refs snapshot for selecting bitmap commits

";

/// `git multi-pack-index verify -h` (225 bytes).
const VERIFY_USAGE: &str = "\
usage: git multi-pack-index [<options>] verify

    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting

";

/// `git multi-pack-index expire -h`.
const EXPIRE_USAGE: &str = "\
usage: git multi-pack-index [<options>] expire

    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting

";

/// `git multi-pack-index compact -h` (622 bytes). Note the option order: git
/// lists `base` before `bitmap` here, the reverse of the `write` block.
const COMPACT_USAGE: &str = "\
usage: git multi-pack-index [<options>] compact [--[no-]incremental]
         [--[no-]bitmap] [--base=<checksum>] [--[no-]write-chain-file]
         <from> <to>

    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting
    --[no-]base <checksum>
                          base MIDX for incremental writes
    --[no-]bitmap         write multi-pack bitmap
    --[no-]incremental    write a new incremental MIDX
    --[no-]write-chain-file
                          write the multi-pack-index chain file

";

/// `git multi-pack-index repack -h`.
const REPACK_USAGE: &str = "\
usage: git multi-pack-index [<options>] repack [--batch-size=<size>]

    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting
    --batch-size <n>      during repack, collect pack-files of smaller size into a batch that is larger than this size

";

use super::{Arg, LongOpt};

/// `common_opts[]` (builtin/multi-pack-index.c:96-104), which
/// `add_common_options()` concatenates *ahead* of each sub-command's own table —
/// hence the leading position in every table below, and in every usage block.
const COMMON_OBJECT_DIR: LongOpt = LongOpt { name: "object-dir", neg: true, arg: Arg::Required };
const COMMON_PROGRESS: LongOpt = LongOpt { name: "progress", neg: true, arg: Arg::None };

/// The top-level table is `parse_options_concat(builtin_multi_pack_index_options,
/// common_opts)`, and `parse_long_opt()` skips `OPTION_SUBCOMMAND` entries
/// outright (parse-options.c:542-543) — so the five sub-command names are not
/// abbreviatable long options and only the two common ones resolve here.
pub(super) const MPI_OPTS: &[LongOpt] = &[COMMON_OBJECT_DIR, COMMON_PROGRESS];

/// `builtin_multi_pack_index_write_options[]` (builtin/multi-pack-index.c:151-169)
/// behind the two common entries.
pub(super) const WRITE_OPTS: &[LongOpt] = &[
    COMMON_OBJECT_DIR,
    COMMON_PROGRESS,
    LongOpt { name: "preferred-pack", neg: true, arg: Arg::Required },
    LongOpt { name: "bitmap", neg: true, arg: Arg::None },
    LongOpt { name: "base", neg: true, arg: Arg::Required },
    LongOpt { name: "incremental", neg: true, arg: Arg::None },
    LongOpt { name: "write-chain-file", neg: true, arg: Arg::None },
    LongOpt { name: "stdin-packs", neg: true, arg: Arg::None },
    LongOpt { name: "refs-snapshot", neg: true, arg: Arg::Required },
];

/// `builtin_multi_pack_index_compact_options[]` (builtin/multi-pack-index.c:244-255).
/// Note the order: `base` precedes `bitmap` here, the reverse of `write`, and the
/// order decides which two names an `ambiguous option:` sentence reports.
pub(super) const COMPACT_OPTS: &[LongOpt] = &[
    COMMON_OBJECT_DIR,
    COMMON_PROGRESS,
    LongOpt { name: "base", neg: true, arg: Arg::Required },
    LongOpt { name: "bitmap", neg: true, arg: Arg::None },
    LongOpt { name: "incremental", neg: true, arg: Arg::None },
    LongOpt { name: "write-chain-file", neg: true, arg: Arg::None },
];

/// `builtin_multi_pack_index_verify_options[]` and
/// `..._expire_options[]` are both just `OPT_END()`, so each is the commons alone.
pub(super) const VERIFY_OPTS: &[LongOpt] = &[COMMON_OBJECT_DIR, COMMON_PROGRESS];

/// `builtin_multi_pack_index_repack_options[]` (builtin/multi-pack-index.c:377-381):
/// one `OPT_UNSIGNED`, which carries `PARSE_OPT_NONEG` (parse-options.h:287-296)
/// and so has no `--no-batch-size` — which is why `-h` renders it as
/// `--batch-size <n>` while every other entry here is `--[no-]…`.
pub(super) const REPACK_OPTS: &[LongOpt] = &[
    COMMON_OBJECT_DIR,
    COMMON_PROGRESS,
    LongOpt { name: "batch-size", neg: false, arg: Arg::Required },
];

/// `git multi-pack-index` — write, verify, expire and compact the multi-pack-index.
///
/// Supported forms (stdout, exit code and resulting MIDX file matching stock git):
///   * `git multi-pack-index write`      → `<objdir>/pack/multi-pack-index`
///   * `git multi-pack-index verify`     → silent, exit 0 (exit 1 on damage, with
///     `verify_midx_file()`'s reports and meters)
///   * `git multi-pack-index expire`     → silent, exit 0; drops packs the MIDX
///     no longer resolves any object to and rewrites the MIDX if it dropped any
///   * `git multi-pack-index compact <from> <to>` → endpoint resolution and its
///     two `fatal:` exits; the collapsing step itself is unported
///   * `git multi-pack-index repack [--batch-size=<n>]` → silent, exit 0; folds
///     the packs the fill step picks into one new pack and rewrites the MIDX,
///     leaving the old packs for `expire`
///   * `--object-dir=<dir>` / `--object-dir <dir>` / `--no-object-dir` on any
///   * `--progress` / `--no-progress` (`verify` draws git's meters; every other
///     sub-command accepts and discards them)
///   * `-h` at the top level and on every sub-command
///
/// `write` also honours `--bitmap`, `--stdin-packs`, `--preferred-pack=` and
/// `--refs-snapshot=` (see the module docs), and reproduces git's two cross-flag
/// usage errors. `write --incremental`, and a `--preferred-pack` without
/// `--bitmap` that would break a cross-pack duplicate tie, `bail!` — see the module docs
/// for the specific missing substrate.
pub fn multi_pack_index(args: &[String]) -> Result<ExitCode> {
    // Dispatch includes the verb at index 0.
    let args = match args.first().map(String::as_str) {
        Some("multi-pack-index") => &args[1..],
        _ => args,
    };

    let mut object_dir: Option<PathBuf> = None;
    // `opts.flags`' `MIDX_PROGRESS`, which the top level and every sub-command parse into
    // the same bit (builtin/multi-pack-index.c).
    let mut progress: Option<bool> = None;
    let mut subcommand: Option<&str> = None;
    let mut rest: Vec<&str> = Vec::new();

    // git's parse-options runs with PARSE_OPT_STOP_AT_NON_OPTION, so the first
    // bare word is the sub-command and everything after it belongs to that
    // sub-command's own parser (which re-accepts the two common options).
    let mut it = args.iter().map(String::as_str);
    while let Some(orig) = it.next() {
        if subcommand.is_some() {
            rest.push(orig);
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates and never takes
        // an `=<value>`, so it is matched before the prefix resolution below
        // rather than added to the option table. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if orig == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }
        // An unambiguous prefix names the option it abbreviates. Sub-command
        // names are not in this space (`parse_long_opt()` skips them), so a bare
        // word still falls through to the dispatch below unchanged.
        let resolved = match super::canonical_long(orig, MPI_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(orig, &first, &second, USAGE))
            }
        };
        let a = resolved.as_ref();
        match a {
            "--progress" => progress = Some(true),
            "--no-progress" => progress = Some(false),
            _ => {}
        }
        match take_common(a, &mut it, &mut object_dir)? {
            Common::Consumed => continue,
            Common::MissingValue(name) => {
                return Ok(value_error(&format!("option `{name}' requires a value")))
            }
            Common::NotCommon => {}
        }
        if a == "-h" {
            return Ok(super::show_usage(USAGE));
        }
        // A bare `--` terminates option parsing. Any subcommand would have been
        // matched above (`subcommand.is_some()` takes the earlier branch), so at
        // the top level `--` leaves git's `OPT_SUBCOMMAND` parser with no
        // subcommand and it falls through to `need a subcommand`.
        if a == "--" {
            break;
        }
        // git's `unknown option` names everything after the `--`, including any
        // `=<value>`: `--base=deadbeef` reports ``unknown option `base=deadbeef'``.
        if let Some(name) = a.strip_prefix("--") {
            return Ok(usage_error(Some(&format!("unknown option `{name}'")), USAGE));
        }
        if a.len() > 1 && a.starts_with('-') {
            let c = a.chars().nth(1).expect("checked length");
            return Ok(usage_error(Some(&format!("unknown switch `{c}'")), USAGE));
        }
        subcommand = Some(orig);
    }

    match subcommand {
        None => Ok(usage_error(Some("need a subcommand"), USAGE)),
        Some("write") => write(&rest, object_dir),
        Some("verify") => verify(&rest, object_dir, progress),
        Some("expire") => expire(&rest, object_dir),
        Some("compact") => compact(&rest, object_dir),
        Some("repack") => repack(&rest, object_dir, progress),
        Some(other) => Ok(usage_error(
            Some(&format!("unknown subcommand: `{other}'")),
            USAGE,
        )),
    }
}

/// `write`: index every pack in the object directory into a fresh MIDX.
fn write(rest: &[&str], object_dir: Option<PathBuf>) -> Result<ExitCode> {
    write_with(rest, object_dir, None)
}

/// The `multi-pack-index write` child `repack --write-midx` runs, handed the
/// `--stdin-packs` list `repack_fill_midx_stdin_packs()` would have written
/// down the child's stdin (repack-midx.c:304-324). `rest` is the child's argv
/// after `write`.
pub(crate) fn write_child(rest: &[&str], stdin_packs: &[String]) -> Result<ExitCode> {
    write_with(rest, None, Some(stdin_packs.iter().cloned().collect()))
}

/// [`write`], taking the `--stdin-packs` names from `stdin_input` when the
/// caller already holds them rather than from the process's stdin.
fn write_with(
    rest: &[&str],
    mut object_dir: Option<PathBuf>,
    stdin_input: Option<std::collections::HashSet<String>>,
) -> Result<ExitCode> {
    let mut after_dd = false;
    // git's write option array is all last-wins booleans plus three string
    // options; only the flags that reach the flat-write path or a validation
    // `error()` need to be remembered.
    let mut bitmap = false;
    let mut incremental = false;
    let mut no_chain = false;
    let mut base = false;
    let mut stdin_packs = false;
    let mut preferred: Option<String> = None;
    let mut refs_snapshot: Option<String> = None;
    let mut it = rest.iter().copied();
    while let Some(orig) = it.next() {
        if after_dd {
            // Everything past `--` is an operand and `write` takes none, so git
            // prints the bare usage block with no `error:` line.
            return Ok(usage_error(None, WRITE_USAGE));
        }
        if orig == "--" {
            after_dd = true;
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates, never takes an
        // `=<value>`, and is not reached past `--`. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if orig == "--help-all" {
            return Ok(super::show_usage(WRITE_USAGE));
        }
        let resolved = match super::canonical_long(orig, WRITE_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(orig, &first, &second, WRITE_USAGE))
            }
        };
        let a = resolved.as_ref();
        match take_common(a, &mut it, &mut object_dir)? {
            Common::Consumed => continue,
            Common::MissingValue(name) => {
                return Ok(value_error(&format!("option `{name}' requires a value")))
            }
            Common::NotCommon => {}
        }
        match a {
            "-h" => {
                return Ok(super::show_usage(WRITE_USAGE));
            }
            "--bitmap" => bitmap = true,
            "--no-bitmap" => bitmap = false,
            "--incremental" => incremental = true,
            "--no-incremental" => incremental = false,
            "--write-chain-file" => no_chain = false,
            "--no-write-chain-file" => no_chain = true,
            "--stdin-packs" => stdin_packs = true,
            "--no-stdin-packs" => stdin_packs = false,
            // `OPTION_FILENAME` returns before touching the value on its negated
            // form (parse-options.c:214-224), so a preceding snapshot survives.
            "--no-refs-snapshot" => {}
            "--no-base" => base = false,
            "--no-preferred-pack" => preferred = None,
            // `--base`/`--refs-snapshot`/`--preferred-pack` are git `OPT_STRING`s:
            // a `=<value>` inline form and a separate-argument form, the latter
            // erroring `option `<name>' requires a value` (exit 129) when nothing
            // follows.
            "--base" => match it.next() {
                Some(_) => base = true,
                None => {
                    return Ok(value_error("option `base' requires a value"))
                }
            },
            _ if a.starts_with("--base=") => base = true,
            // `OPT_FILENAME(0, "refs-snapshot", ...)` (builtin/multi-pack-index.c:168-169):
            // `:(optional)` and the empty name are `get_value()`'s.
            "--refs-snapshot" => match it.next() {
                Some(v) => {
                    crate::parseopt::opt_filename(&mut refs_snapshot, v, crate::parseopt::discovered_prefix)?;
                }
                None => {
                    return Ok(value_error("option `refs-snapshot' requires a value"));
                }
            },
            _ if a.starts_with("--refs-snapshot=") => {
                crate::parseopt::opt_filename(
                    &mut refs_snapshot,
                    &a["--refs-snapshot=".len()..],
                    crate::parseopt::discovered_prefix,
                )?;
            }
            "--preferred-pack" => match it.next() {
                Some(v) => preferred = Some(v.to_string()),
                None => {
                    return Ok(value_error("option `preferred-pack' requires a value"))
                }
            },
            _ if a.starts_with("--preferred-pack=") => {
                preferred = Some(a["--preferred-pack=".len()..].to_string())
            }
            _ if a.starts_with("--") => {
                return Ok(usage_error(
                    Some(&format!("unknown option `{}'", &a[2..])),
                    WRITE_USAGE,
                ));
            }
            _ => return Ok(usage_error(None, WRITE_USAGE)),
        }
    }

    // `cmd_multi_pack_index_write` runs two `usage_with_options()` validations
    // (exit 129) before it writes anything, in this order.
    if no_chain && !incremental {
        return Ok(usage_error(
            Some("cannot use --no-write-chain-file without --incremental"),
            WRITE_USAGE,
        ));
    }
    if base && !no_chain {
        return Ok(usage_error(
            Some("cannot use --base without --no-write-chain-file"),
            WRITE_USAGE,
        ));
    }

    // `--incremental` needs a MIDX chain writer, which gix-pack has not, so it
    // still bails honestly. A valid `--base` only ever reaches here alongside
    // `--incremental` (it errors out above otherwise), so this bail covers it.
    // `--bitmap` is deferred until the pack set is known: `write_midx_internal()`
    // fails on an empty pack set before it reaches any bitmap work, so a
    // repository with no packs must answer `no pack files to index.` first.
    if incremental {
        crate::git_fatal!(
            "multi-pack-index write --incremental is not portable here — gix-pack writes a single flat v1 MIDX with zero base files (multi_index/init.rs discards the base-file count), so a chain layer under multi-pack-index.d/ cannot be written"
        );
    }

    let (repo, pack_dir) = object_store(object_dir)?;
    reject_chain(&pack_dir)?;

    write_midx_internal(
        &repo,
        &pack_dir,
        WriteMidx {
            to_include: stdin_packs.then(|| stdin_input.unwrap_or_else(read_stdin_pack_names)),
            preferred: preferred.as_deref(),
            bitmap,
            refs_snapshot: refs_snapshot.as_deref(),
            to_drop: None,
        },
    )
}

/// `struct write_midx_opts`, for a flat, non-compacting write.
#[derive(Default)]
struct WriteMidx<'a> {
    /// `packs_to_include`, as `.idx` names.
    to_include: Option<std::collections::HashSet<String>>,
    preferred: Option<&'a str>,
    bitmap: bool,
    refs_snapshot: Option<&'a str>,
    /// `packs_to_drop`, as `.idx` names.
    to_drop: Option<Vec<PathBuf>>,
}

/// One pack of `ctx.info`.
struct PackInfo {
    /// The `.idx` name.
    name: String,
    index: PathBuf,
    /// `p->mtime`.
    mtime: u64,
    /// `p->num_objects`, which `open_pack_index()` fills: `None` until then, and
    /// when it fails.
    num_objects: Option<u32>,
}

impl PackInfo {
    /// `add_packed_git()` (packfile.c): the pack has to be there, its index need not be.
    fn add(pack_dir: &Path, name: String) -> Option<Self> {
        let index = pack_dir.join(&name);
        let meta = fs::metadata(index.with_extension("pack")).ok().filter(fs::Metadata::is_file)?;
        Some(PackInfo { name, index, mtime: mtime_seconds(&meta), num_objects: None })
    }

    /// `open_pack_index()`, `label` being git's spelling of the pack directory.
    fn open_index(&mut self, label: &str, hash: gix::hash::Kind) -> bool {
        if self.num_objects.is_none() {
            self.num_objects = open_pack_index(&self.index, label, hash).map(|idx| idx.num_objects());
        }
        self.num_objects.is_some()
    }
}

/// `st_mtime`.
fn mtime_seconds(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// `open_pack_index()` (packfile.c:265-283) on the index at `path`, after the
/// `error()` of `check_packed_git_idx()` when it will not load.
fn open_pack_index(path: &Path, label: &str, hash: gix::hash::Kind) -> Option<gix::odb::pack::index::File> {
    match gix::odb::pack::index::File::at(path, hash) {
        Ok(index) => Some(index),
        Err(_) => {
            let shown = Path::new(label).join(path.file_name().unwrap_or_default());
            super::index_pack::report_bad_idx_size(if shown.exists() { &shown } else { path }, hash);
            None
        }
    }
}

/// `get_multi_pack_index()`, or `load_multi_pack_index()` on its own: the flat
/// MIDX in `pack_dir` after what loading it printed, with whether its checksum
/// holds (`midx_checksum_valid()`). A `die()` on the way comes back as `Err`.
struct ExistingMidx {
    valid: bool,
    version: u8,
    pack_names: Vec<String>,
}

fn load_existing(repo: &gix::Repository, pack_dir: &Path) -> Result<Option<ExistingMidx>> {
    let label = format!("{}/pack/multi-pack-index", source_label(repo, pack_dir));
    let mut log = MidxLog::default();
    let mut layers = load_midx_layers(pack_dir, &label, repo.object_hash(), &mut log)?;
    for line in &log.lines {
        eprintln!("{line}");
    }
    if let Some(message) = log.died {
        return Err(crate::fatal::die(message));
    }
    Ok(layers.pop().map(|m| {
        let (body, trailer) = m.data.split_at(m.data.len() - m.hash_len);
        let mut hasher = gix::hash::hasher(repo.object_hash());
        hasher.update(body);
        ExistingMidx {
            valid: hasher.try_finalize().is_ok_and(|id| id.as_slice() == trailer),
            version: m.data[4],
            pack_names: m.pack_names,
        }
    }))
}

/// Open the MIDX [`load_existing()`] vouched for with the reader that has its entries.
fn open_valid(pack_dir: &Path) -> Result<multi_index::File> {
    Ok(multi_index::File::at(pack_dir.join("multi-pack-index"), None)?)
}

/// `write_midx_internal()` (midx-write.c:1254-1849) for a flat MIDX. Its
/// `result` of -1 is exit 255.
fn write_midx_internal(repo: &gix::Repository, pack_dir: &Path, opts: WriteMidx<'_>) -> Result<ExitCode> {
    let failed = Ok(ExitCode::from(255));
    let hash = repo.object_hash();
    let label = format!("{}/pack", source_label(repo, pack_dir));

    // An existing MIDX is where the write starts from unless the packs are
    // given: its packs are carried forward and its entries copied (:1311-1330).
    let mut existing = match &opts.to_include {
        None => load_existing(repo, pack_dir)?,
        Some(_) => None,
    };
    if existing.as_ref().is_some_and(|m| !m.valid) {
        eprintln!("warning: ignoring existing multi-pack-index; checksum mismatch");
        existing = None;
    }

    // `fill_packs_from_midx()` (:972-990).
    let mut info: Vec<PackInfo> = Vec::new();
    for (id, name) in existing.iter().flat_map(|m| &m.pack_names).enumerate() {
        match PackInfo::add(pack_dir, name.clone()) {
            Some(pack) => info.push(pack),
            // Expiration has just removed these, with the packs still open.
            None if opts.to_drop.as_ref().is_some_and(|drop| drop.iter().any(|d| d.as_os_str() == name.as_str())) => {
                info.push(PackInfo { name: name.clone(), index: pack_dir.join(name), mtime: 0, num_objects: None });
            }
            None => {
                eprintln!("error: could not load pack {id}");
                return failed;
            }
        }
    }
    let start_pack = info.len();
    // `for_each_file_in_pack_dir(..., add_pack_to_midx, ...)` (:162-193), in
    // `readdir()` order.
    for entry in fs::read_dir(pack_dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        if !name.ends_with(".idx")
            || info[..start_pack].iter().any(|p| p.name == name)
            || opts.to_include.as_ref().is_some_and(|wanted| !wanted.contains(&name))
        {
            continue;
        }
        let Some(mut pack) = PackInfo::add(pack_dir, name) else {
            eprintln!("warning: failed to add packfile '{label}/{}'", entry.file_name().to_string_lossy());
            continue;
        };
        if !pack.open_index(&label, hash) {
            eprintln!("warning: failed to open pack-index '{label}/{}'", pack.name);
            continue;
        }
        info.push(pack);
    }

    // "If there is no MIDX then either it doesn't exist, or we're doing a
    // geometric repack. Try to load it from the source" (:1403-1436). One that
    // covers exactly these packs is left alone, `RIDX` and `BTMP` chunks
    // included; only its bitmap goes when none is wanted.
    if opts.to_drop.is_none() {
        let reloaded = match &existing {
            Some(_) => None,
            None => load_existing(repo, pack_dir)?,
        };
        if let Some(midx) = existing.as_ref().or(reloaded.as_ref()) {
            if !midx_needs_update(midx, &info) {
                if !opts.bitmap {
                    clear_midx_bitmaps(pack_dir, None);
                    return Ok(ExitCode::SUCCESS);
                }
                if midx_bitmap_present(pack_dir) {
                    return Ok(ExitCode::SUCCESS);
                }
            }
        }
    }

    // (:1443-1503.) Without a name only a bitmap has a preferred pack: the
    // oldest, `ctx.info` order deciding between packs of one age.
    let preferred = match opts.preferred {
        Some(name) => {
            let found = info.iter().position(|p| {
                p.name == name || p.name.strip_suffix("idx").is_some_and(|base| name.strip_suffix("pack") == Some(base))
            });
            if found.is_none() {
                eprintln!("warning: unknown preferred pack: '{name}'");
            }
            found
        }
        None if opts.bitmap && !info.is_empty() => {
            let mut oldest = 0;
            info[0].open_index(&label, hash);
            for i in 1..info.len() {
                if info[oldest].num_objects.unwrap_or(0) == 0 || info[i].mtime < info[oldest].mtime {
                    oldest = i;
                    info[i].open_index(&label, hash);
                }
            }
            info[oldest].num_objects.is_some_and(|n| n > 0).then_some(oldest)
        }
        None => None,
    };
    if let Some(at) = preferred {
        let pack = &mut info[at];
        if !pack.open_index(&label, hash) {
            crate::git_fatal!("failed to open preferred pack {}", pack.name);
        }
        if pack.num_objects == Some(0) {
            let base = pack.name.strip_suffix(".idx").unwrap_or(&pack.name);
            eprintln!("error: cannot select preferred pack {label}/{base}.pack with no objects");
            return failed;
        }
    }

    // `packs_to_drop` against the packs there are (:1536-1563).
    let dropped = opts.to_drop.unwrap_or_default();
    let mut missing = false;
    for name in &dropped {
        if !info.iter().any(|p| name.as_os_str() == p.name.as_str()) {
            eprintln!("error: did not see pack-file {} to drop", name.display());
            missing = true;
        }
    }
    if missing {
        return failed;
    }
    if info.len() == dropped.len() {
        eprintln!("error: no pack files to index.");
        return failed;
    }

    let file = existing.as_ref().map(|_| open_valid(pack_dir)).transpose()?;
    let sources = multi_index::write::Sources {
        existing: file.as_ref().map(|file| (file, pack_dir)),
        dropped: &dropped,
        index_paths: info[start_pack..].iter().map(|p| p.index.clone()).collect(),
        preferred_index_name: preferred.map(|at| info[at].name.clone().into()),
    };
    let staged = StagedMidx::write(pack_dir, hash, sources, opts.bitmap)?;
    // "refusing to write multi-pack .bitmap without any objects" (:1619-1623).
    let bitmap = opts.bitmap && !staged.written.entries.is_empty();
    if opts.bitmap && !bitmap {
        eprintln!("warning: refusing to write multi-pack .bitmap without any objects");
    }

    // git holds the MIDX in its lock file until the bitmap is on disk
    // (:1697-1727, :1820-1825), so a bitmap that cannot be built, or a `die()`
    // on the way, leaves no new MIDX behind.
    let built = match bitmap {
        true => write_midx_bitmap(repo, pack_dir, &staged.checksum, &staged.written, opts.refs_snapshot),
        false => Ok(true),
    };
    match built {
        Ok(true) => {
            staged.commit(pack_dir)?;
            Ok(ExitCode::SUCCESS)
        }
        Ok(false) => {
            staged.roll_back();
            eprintln!("error: could not write multi-pack bitmap");
            failed
        }
        Err(e) => {
            staged.roll_back();
            Err(e)
        }
    }
}

/// `midx_needs_update()` (midx-write.c:1147-1229) for a flat, non-compacting
/// write: an existing MIDX may be left alone when its checksum verifies, its
/// version is the one about to be written, and it covers exactly the packs being
/// indexed.
fn midx_needs_update(midx: &ExistingMidx, info: &[PackInfo]) -> bool {
    !midx.valid
        || midx.version != MIDX_VERSION_V1
        || midx.pack_names.len() != info.len()
        || midx.pack_names.iter().any(|name| !info.iter().any(|p| p.name == *name))
}

/// Whether a multi-pack `.bitmap` sits beside the MIDX; git's
/// `prepare_midx_bitmap_git()` plus `bitmap_is_midx()`.
fn midx_bitmap_present(pack_dir: &Path) -> bool {
    dir_names(pack_dir)
        .iter()
        .any(|name| name.starts_with("multi-pack-index-") && name.ends_with(".bitmap"))
}

/// `clear_midx_files_ext(source, "bitmap"/"rev", keep)`: drop every multi-pack
/// bitmap and reverse index except the one `keep` names.
fn clear_midx_bitmaps(pack_dir: &Path, keep: Option<&str>) {
    for name in dir_names(pack_dir) {
        if !name.starts_with("multi-pack-index-") {
            continue;
        }
        if !(name.ends_with(".bitmap") || name.ends_with(".rev")) {
            continue;
        }
        if keep.is_some_and(|prefix| name.starts_with(prefix)) {
            continue;
        }
        fs::remove_file(pack_dir.join(name)).ok();
    }
}

/// `write_midx_bitmap()` (midx-write.c:881-952, v2.55.0): the multi-pack
/// `.bitmap`, written beside the MIDX it belongs to and named after the MIDX's
/// own checksum.
///
/// # The two coordinate systems, which are the whole difference from a pack
///
/// A single-pack `.bitmap` addresses its bits by pack position and its entry
/// headers by index position. A multi-pack one addresses its bits by the MIDX's
/// *pseudo-pack* order — `midx_pack_order_cmp()`, which the `RIDX` chunk records
/// — and its entry headers by the MIDX's lexicographic order, which is how the
/// `OIDL` chunk stores the objects. git spells this out by building one `index`
/// array in pack order for `bitmap_writer_build_type_index()` and then
/// permuting it into lexicographic order for `bitmap_writer_finish()`
/// (midx-write.c:908-938); the two arrays are handed separately to
/// [`super::pack_objects::build_bitmap`] here.
///
/// The checksum stored in the header is the MIDX hash rather than a pack hash
/// (`bitmap_writer_set_checksum(&writer, midx_hash)`), and the name hashes are
/// all zero: `prepare_midx_packing_data()` allocates each object with
/// `packlist_alloc()` and never sets `->hash`, so the hash cache a MIDX bitmap
/// carries is a table of zeroes — confirmed on stock 2.55.0, whose 586-byte
/// bitmap over 31 objects ends in 124 zero bytes before its trailer.
///
/// Answers whether the bitmap was written; `false` is git's
/// `bitmap_writer_build()` failure, which fails the whole command.
fn write_midx_bitmap(
    repo: &gix::Repository,
    pack_dir: &Path,
    checksum: &gix::hash::oid,
    written: &multi_index::write::Outcome,
    refs_snapshot: Option<&str>,
) -> Result<bool> {
    // `pdata->objects`, which `prepare_midx_packing_data()` fills by walking
    // `ctx->pack_order` — so position `i` in it is MIDX pack order.
    let pack_order: Vec<gix::ObjectId> = written
        .pack_order
        .iter()
        .map(|at| written.entries[*at as usize].id)
        .collect();
    let index_position: std::collections::HashMap<gix::ObjectId, u32> = written
        .entries
        .iter()
        .enumerate()
        .map(|(at, entry)| (entry.id, at as u32))
        .collect();

    // `find_commits_for_midx_bitmap()`: every commit reachable from the pending
    // set that the MIDX also holds, which is `traverse_commit_list()` filtered by
    // `oid_pos()` against the MIDX entries (midx-write.c:790-800, 838-878). The
    // pending set is the `--refs-snapshot` file's when one was given, and
    // otherwise the one `add_ref_to_pending()` builds over every ref. It runs
    // before `write_midx_bitmap()` reads a single object type
    // (midx-write.c:1706-1716), so a snapshot that dies does so first.
    let mut options = super::pack_objects::BitmapOptions::from_repo(repo);
    options.write = true;
    let mut tips: Vec<gix::ObjectId> = Vec::new();
    let preferred_tips = match refs_snapshot {
        Some(path) => {
            // `NEEDS_BITMAP` comes from the snapshot's `+` marks alone:
            // `bitmap_is_preferred_refname()` is only asked by
            // `add_ref_to_pending()`, which this branch never calls.
            let mut preferred = std::collections::HashSet::new();
            for (id, plus) in read_refs_snapshot(repo, path)? {
                tips.push(id);
                if plus {
                    preferred.insert(id);
                }
            }
            preferred
        }
        None => {
            if let Ok(platform) = repo.references() {
                if let Ok(all) = platform.all() {
                    for reference in all.flatten() {
                        let mut reference = reference;
                        // `reference_get_peeled_oid()` then `object->type !=
                        // OBJ_COMMIT`: a tag is followed to the commit, and
                        // anything that is not one is dropped.
                        let Ok(id) = reference.peel_to_id_in_place() else {
                            continue;
                        };
                        let id = id.detach();
                        if repo.find_commit(id).is_ok() {
                            tips.push(id);
                        }
                    }
                }
            }
            super::pack_objects::preferred_tip_commits(repo, &options.preferred_tips)
        }
    };
    // `traverse_commit_list(&revs, bitmap_show_commit, NULL, &cb)`: the pending
    // set in the order it was added — the snapshot's line order, or the ref
    // order — through `prepare_revision_walk()`'s date queue, whose ties keep
    // that order (midx-write.c:848-874). `bitmap_show_commit()` pushes each
    // commit the MIDX holds, in the order shown, and that order is what the
    // `QSORT`s in `bitmap_writer_select_commits()` and `compute_xor_offsets()`
    // start from, so it decides where commits sharing a date are written.
    let mut commits: Vec<(gix::ObjectId, i64, bool, bool)> = Vec::new();
    for id in super::pack_objects::traversal_commits(repo, tips) {
        if !index_position.contains_key(&id) {
            continue;
        }
        let Ok(commit) = repo.find_commit(id) else {
            continue;
        };
        let date = commit.time().map(|time| time.seconds).unwrap_or(0);
        let merge = commit.parent_ids().count() > 1;
        commits.push((id, date, merge, preferred_tips.contains(&id)));
    }

    // `bitmap_writer_build_type_index()` reads each object's type out of the
    // `object_entry`, which for a MIDX carries none — `packlist_alloc()` leaves
    // it `OBJ_NONE`, so git falls through to `odb_read_object_info()` for every
    // one of them. The same lookup, once per object, in the same order.
    let mut kinds: Vec<gix::object::Kind> = Vec::with_capacity(pack_order.len());
    for id in &pack_order {
        let Ok(header) = repo.find_header(*id) else {
            return Ok(false);
        };
        kinds.push(header.kind());
    }
    let name_hashes = vec![0u32; written.entries.len()];

    let Some(bytes) = super::pack_objects::build_bitmap(
        repo,
        checksum,
        &pack_order,
        &kinds,
        &name_hashes,
        &index_position,
        &commits,
        &options,
    ) else {
        return Ok(false);
    };

    // `get_midx_filename_ext(source, &bitmap_name, midx_hash, MIDX_EXT_BITMAP)`:
    // `multi-pack-index-<midx checksum>.bitmap`, beside the MIDX.
    //
    // Written through a temporary and renamed, as `bitmap_writer_finish()` does
    // (`hashfd` on a `mks_tempfile` then `finalize_object_file()`): the file it
    // replaces is mode `0444`, so writing in place fails with `EACCES` the
    // second time the same bitmap is produced.
    let path = pack_dir.join(format!("multi-pack-index-{checksum}.bitmap"));
    let tmp = pack_dir.join(format!("multi-pack-index-{checksum}.bitmap.tmp"));
    fs::write(&tmp, &bytes)?;
    // `finalize_object_file()` leaves every pack sidecar read-only.
    let mut perms = fs::metadata(&tmp)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o444);
    }
    #[cfg(not(unix))]
    perms.set_readonly(true);
    fs::set_permissions(&tmp, perms)?;
    if let Err(e) = fs::rename(&tmp, &path) {
        fs::remove_file(&tmp).ok();
        return Err(e.into());
    }
    Ok(true)
}

/// `read_refs_snapshot()` (midx-write.c:803-833) followed by the tag peeling
/// `prepare_revision_walk()` gives each pending object in `handle_commit()`
/// (revision.c:382-445): the commits the bitmap walk starts from, each paired
/// with whether its line carried the `+` that sets `NEEDS_BITMAP`.
///
/// ```c
/// if (buf.len && *buf.buf == '+') {
///         preferred = 1;
///         hex = &buf.buf[1];
/// }
/// if (parse_oid_hex_algop(hex, &oid, &end, revs->repo->hash_algo) < 0)
///         die(_("could not parse line: %s"), buf.buf);
/// if (*end)
///         die(_("malformed line: %s"), buf.buf);
/// object = parse_object_or_die(revs->repo, &oid, NULL);
/// ```
///
/// Lines come from `strbuf_getline()`, which drops the `\n` and a `\r` before
/// it, and the whole line — `+` included — is what the two `die()`s quote. A
/// tag is followed to what it tags with its flags (`object->flags |= flags`),
/// so `+<tag>` marks the commit; a tree or blob, directly or behind a tag, is
/// pending but never a commit and so starts no walk.
///
/// `path` is the stored `OPT_FILENAME` value. git opens `fix_filename()`'s
/// spelling from the top of the work tree; zvcs has not `chdir`ed there, so the
/// typed name opens the same file, and the prefixed spelling is only what
/// `xfopen()`'s `die_errno()` (wrapper.c:435-451) names.
fn read_refs_snapshot(repo: &gix::Repository, path: &str) -> Result<Vec<(gix::ObjectId, bool)>> {
    let prefix = crate::setup::startup_prefix(repo);
    let depth = prefix
        .as_deref()
        .map_or(0, |p| p.split('/').filter(|c| !c.is_empty()).count());
    // `prefix_filename_except_for_dash()` (abspath.c:286-291) leaves `-` as the
    // file of that name at the top, not standard input.
    let (open_path, shown) = if path == "-" {
        (format!("{}-", "../".repeat(depth)), path.to_owned())
    } else {
        (path.to_owned(), crate::setup::prefix_filename(prefix.as_deref(), path))
    };
    // git's `fopen()` refuses a directory with EISDIR (`FREAD_READS_DIRECTORIES`).
    let bytes = match fs::metadata(&open_path) {
        Ok(meta) if meta.is_dir() => Err(io::Error::from_raw_os_error(libc::EISDIR)),
        _ => fs::read(&open_path),
    }
    .map_err(|e| {
        crate::fatal::die(format!(
            "could not open '{shown}' for reading: {}",
            crate::external::strerror(&e)
        ))
    })?;

    let hex_len = repo.object_hash().len_in_hex();
    let mut tips = Vec::new();
    let mut rest: &[u8] = &bytes;
    while !rest.is_empty() {
        let (line, tail) = match rest.iter().position(|&b| b == b'\n') {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => (rest, &[][..]),
        };
        rest = tail;
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let shown = String::from_utf8_lossy(line);
        let (plus, hex) = match line.strip_prefix(b"+") {
            Some(hex) => (true, hex),
            None => (false, line),
        };
        // `parse_oid_hex_algop()`: exactly one object name's worth of hex
        // digits, either case, and then nothing but the end of the line.
        let Some(digits) = hex.get(..hex_len).filter(|d| d.iter().all(u8::is_ascii_hexdigit)) else {
            return Err(crate::fatal::die(format!("could not parse line: {shown}")));
        };
        if hex.len() != hex_len {
            return Err(crate::fatal::die(format!("malformed line: {shown}")));
        }
        let id = gix::ObjectId::from_hex(&digits.to_ascii_lowercase())
            .map_err(|_| crate::fatal::die(format!("could not parse line: {shown}")))?;
        // `parse_object_or_die(repo, &oid, NULL)` names the object by its hex.
        let Ok(mut object) = repo.find_object(id) else {
            return Err(crate::fatal::die(format!("unable to parse object: {id}")));
        };
        loop {
            match object.kind {
                gix::object::Kind::Commit => {
                    tips.push((object.id, plus));
                    break;
                }
                gix::object::Kind::Tag => {
                    let Ok(target) = object.to_tag_ref_iter().target_id() else {
                        return Err(crate::fatal::die(format!("unable to parse object: {}", object.id)));
                    };
                    let Ok(next) = repo.find_object(target) else {
                        return Err(crate::fatal::die(format!("bad object {target}")));
                    };
                    object = next;
                }
                gix::object::Kind::Tree | gix::object::Kind::Blob => break,
            }
        }
    }
    Ok(tips)
}

/// Read the `--stdin-packs` name set from stdin: one `.idx` basename per line,
/// with git's `strbuf_getline` newline handling (a trailing `\r` is stripped and
/// a final line without a newline still counts). Names are matched verbatim
/// against pack-directory basenames — no trimming, no path components.
fn read_stdin_pack_names() -> std::collections::HashSet<String> {
    use std::io::Read;
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf).ok();
    let mut names = std::collections::HashSet::new();
    let mut rest = buf.as_str();
    while !rest.is_empty() {
        let (line, tail) = match rest.split_once('\n') {
            Some((l, t)) => (l, t),
            None => (rest, ""),
        };
        names.insert(line.strip_suffix('\r').unwrap_or(line).to_string());
        rest = tail;
    }
    names
}

/// The `.idx` names an already-written `<pack_dir>/multi-pack-index` lists, or
/// `None` when there is no readable MIDX there.
///
/// This is git's `existing->midx_packs`, which `midx_has_unknown_packs()`
/// (`repack-midx.c`) walks to decide whether the MIDX about to be written may
/// safely drop the cruft packs. Callers must read it *before* the repack removes
/// superseded packs, since `drop_stale_midx()` may delete the file on the way.
pub(crate) fn midx_pack_names(pack_dir: &Path) -> Option<Vec<String>> {
    let file = multi_index::File::at(pack_dir.join("multi-pack-index"), None).ok()?;
    Some(file.index_names().iter().map(|n| n.to_string_lossy().into_owned()).collect())
}

/// A MIDX written into `multi-pack-index.lock` and not yet in place.
///
/// git's `struct lock_file`: `write_midx_internal()` holds the lock across the
/// bitmap build and only calls `commit_lock_file()` at the very end
/// (midx-write.c:1653, 1820-1825), so a failure between the two leaves the
/// object directory as it was rather than half-updated.
struct StagedMidx {
    lock: PathBuf,
    checksum: gix::ObjectId,
    written: multi_index::write::Outcome,
}

impl StagedMidx {
    /// `repo_hold_lock_file_for_update(..., LOCK_DIE_ON_ERROR)` and the chunks
    /// written into the lock file (midx-write.c:1650-1690).
    fn write(
        pack_dir: &Path,
        hash: gix::hash::Kind,
        sources: multi_index::write::Sources<'_>,
        reverse_index: bool,
    ) -> Result<Self> {
        let midx = pack_dir.join("multi-pack-index");
        let lock = pack_dir.join("multi-pack-index.lock");
        let file = match fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(file) => file,
            Err(e) => {
                return Err(crate::fatal::die(super::maintenance_schedule::unable_to_lock_message(&midx, &e)));
            }
        };
        let mut out = BufWriter::new(file);
        let written = multi_index::write_from_sources(
            sources,
            &mut out,
            &mut gix::progress::Discard,
            &AtomicBool::new(false),
            hash,
            reverse_index,
        )
        .map_err(anyhow::Error::from)
        .and_then(|written| {
            out.flush()?;
            Ok(written)
        });
        match written {
            Ok(written) => Ok(StagedMidx { lock, checksum: written.multi_index_checksum, written }),
            Err(e) => {
                fs::remove_file(&lock).ok();
                Err(e)
            }
        }
    }

    /// `commit_lock_file()` followed by `clear_midx_files()`
    /// (midx-write.c:1821-1824): the MIDX takes its place, and every
    /// `multi-pack-index-<hash>.{bitmap,rev}` whose hash is not the one just
    /// written goes with the MIDX it belonged to. A bitmap written for *this*
    /// hash is kept, which is what `keep_hashes` is for.
    fn commit(self, pack_dir: &Path) -> Result<()> {
        fs::rename(&self.lock, pack_dir.join("multi-pack-index"))?;
        clear_midx_bitmaps(pack_dir, Some(&format!("multi-pack-index-{}", self.checksum)));
        Ok(())
    }

    /// The `goto cleanup` that never reaches `commit_lock_file()`: the lock is
    /// rolled back and the MIDX that was in place — if any — stays.
    fn roll_back(self) {
        fs::remove_file(&self.lock).ok();
    }
}

/// `verify`: check the MIDX against the pack indices it references.
fn verify(rest: &[&str], mut object_dir: Option<PathBuf>, mut progress: Option<bool>) -> Result<ExitCode> {
    let mut after_dd = false;
    let mut it = rest.iter().copied();
    while let Some(orig) = it.next() {
        if after_dd {
            // Operands after `--`; `verify` takes none, so git prints the bare
            // usage block (this is also what `verify extra` produces).
            return Ok(usage_error(None, VERIFY_USAGE));
        }
        if orig == "--" {
            after_dd = true;
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates, never takes an
        // `=<value>`, and is not reached past `--`. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if orig == "--help-all" {
            return Ok(super::show_usage(VERIFY_USAGE));
        }
        let resolved = match super::canonical_long(orig, VERIFY_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(orig, &first, &second, VERIFY_USAGE))
            }
        };
        let a = resolved.as_ref();
        match a {
            "--progress" => progress = Some(true),
            "--no-progress" => progress = Some(false),
            _ => {}
        }
        match take_common(a, &mut it, &mut object_dir)? {
            Common::Consumed => continue,
            Common::MissingValue(name) => {
                return Ok(value_error(&format!("option `{name}' requires a value")))
            }
            Common::NotCommon => {}
        }
        match a {
            "-h" => {
                return Ok(super::show_usage(VERIFY_USAGE));
            }
            _ if a.starts_with("--") => {
                return Ok(usage_error(
                    Some(&format!("unknown option `{}'", &a[2..])),
                    VERIFY_USAGE,
                ));
            }
            // `git multi-pack-index verify extra` prints the usage block with no
            // `error:` line at all.
            _ => return Ok(usage_error(None, VERIFY_USAGE)),
        }
    }

    let (repo, pack_dir) = object_store(object_dir)?;
    // `cmd_multi_pack_index()` sets `MIDX_PROGRESS` when stderr is a terminal, before either
    // parser runs.
    let progress = progress.unwrap_or_else(|| std::io::IsTerminal::is_terminal(&std::io::stderr()));
    let label = source_label(&repo, &pack_dir);
    verify_midx_file(&pack_dir, &format!("{label}/pack"), repo.object_hash(), progress)
}

/// How git spells the object directory `<pack_dir>/..` in a message: the path
/// `odb_find_source()` matched, which for a repository with a worktree is the
/// `.git/objects` setup reaches from the top of it.
pub(crate) fn source_label(repo: &gix::Repository, pack_dir: &Path) -> String {
    let objdir = pack_dir.parent().unwrap_or(pack_dir);
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let objdir = real(objdir);
    repo.workdir()
        .map(real)
        .and_then(|work| objdir.strip_prefix(work).ok().map(Path::to_path_buf))
        .unwrap_or(objdir)
        .display()
        .to_string()
}

/// `expire`: drop every pack the MIDX no longer names an object in.
///
/// A port of `midx.c`'s `expire_midx_packs()`. Note the ordering that a state
/// comparison is sensitive to: the pack files are unlinked first, and the MIDX
/// is rewritten only if at least one pack was actually dropped — an expire that
/// finds nothing to do leaves the existing MIDX byte-for-byte untouched.
fn expire(rest: &[&str], mut object_dir: Option<PathBuf>) -> Result<ExitCode> {
    let mut after_dd = false;
    let mut it = rest.iter().copied();
    while let Some(orig) = it.next() {
        if after_dd {
            // Operands after `--`; `expire` takes none.
            return Ok(usage_error(None, EXPIRE_USAGE));
        }
        if orig == "--" {
            after_dd = true;
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates, never takes an
        // `=<value>`, and is not reached past `--`. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if orig == "--help-all" {
            return Ok(super::show_usage(EXPIRE_USAGE));
        }
        // `builtin_multi_pack_index_expire_options[]` is `OPT_END()` alone, so
        // `expire`'s table is the two commons — the same as `verify`'s.
        let resolved = match super::canonical_long(orig, VERIFY_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(orig, &first, &second, EXPIRE_USAGE))
            }
        };
        let a = resolved.as_ref();
        match take_common(a, &mut it, &mut object_dir)? {
            Common::Consumed => continue,
            Common::MissingValue(name) => {
                return Ok(value_error(&format!("option `{name}' requires a value")))
            }
            Common::NotCommon => {}
        }
        match a {
            "-h" => {
                return Ok(super::show_usage(EXPIRE_USAGE));
            }
            _ if a.starts_with("--") => {
                return Ok(usage_error(
                    Some(&format!("unknown option `{}'", &a[2..])),
                    EXPIRE_USAGE,
                ));
            }
            _ => return Ok(usage_error(None, EXPIRE_USAGE)),
        }
    }

    let (repo, pack_dir) = object_store(object_dir)?;
    reject_chain(&pack_dir)?;

    // `expire_midx_packs()` (midx-write.c:1902-1970).
    let Some(midx) = load_existing(&repo, &pack_dir)? else {
        return Ok(ExitCode::SUCCESS);
    };
    let file = multi_index::File::at(pack_dir.join("multi-pack-index"), None)?;

    // `count[pack_int_id]++` over every entry: a pack no entry resolves to is a
    // pack whose objects are all reachable through some other pack in the MIDX.
    let mut counts = vec![0u32; midx.pack_names.len()];
    for entry in 0..file.num_objects() {
        let (pack, _offset) = file.pack_id_and_pack_offset_at_index(entry);
        match counts.get_mut(pack as usize) {
            Some(count) => *count += 1,
            // `nth_midxed_pack_int_id()` is unchecked there; packs must not be
            // deleted on the strength of a tally that could not be completed.
            None => crate::git_fatal!(
                "multi-pack-index entry {entry} names pack {pack}, but only {} packs are recorded",
                counts.len()
            ),
        }
    }

    let mut dropped: Vec<PathBuf> = Vec::new();
    for (name, _) in midx.pack_names.iter().zip(&counts).filter(|(_, count)| **count == 0) {
        let index = pack_dir.join(name);
        if PackInfo::add(&pack_dir, name.clone()).is_none()
            || index.with_extension("keep").exists()
            || index.with_extension("mtimes").exists()
        {
            continue;
        }
        for ext in ["idx", "pack", "rev", "bitmap", "promisor"] {
            fs::remove_file(index.with_extension(ext)).ok();
        }
        dropped.push(PathBuf::from(name));
    }
    drop(file);
    if dropped.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    write_midx_internal(&repo, &pack_dir, WriteMidx { to_drop: Some(dropped), ..WriteMidx::default() })
}

/// `compact <from> <to>`: collapse the MIDX chain layers between two endpoints.
///
/// Argument handling and endpoint resolution are ported; the collapsing step
/// itself is not — see the module docs for the missing `gix-pack` substrate.
fn compact(rest: &[&str], mut object_dir: Option<PathBuf>) -> Result<ExitCode> {
    let mut positional: Vec<&str> = Vec::new();
    // `MIDX_WRITE_INCREMENTAL` and `MIDX_WRITE_NO_CHAIN`: `OPT_BIT` and `OPT_NEGBIT` over one
    // flag word, so the last spelling of each wins.
    let mut incremental = false;
    let mut no_chain = false;
    let mut after_dd = false;
    let mut it = rest.iter().copied();
    while let Some(orig) = it.next() {
        if after_dd {
            // Past `--` every token is a literal endpoint, even another `--` or a
            // `--flag`-looking word (`compact -- --base=z a` looks up `--base=z`).
            positional.push(orig);
            continue;
        }
        if orig == "--" {
            after_dd = true;
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates, never takes an
        // `=<value>`, and is not reached past `--`. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if orig == "--help-all" {
            return Ok(super::show_usage(COMPACT_USAGE));
        }
        let resolved = match super::canonical_long(orig, COMPACT_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(orig, &first, &second, COMPACT_USAGE))
            }
        };
        let a = resolved.as_ref();
        match take_common(a, &mut it, &mut object_dir)? {
            Common::Consumed => continue,
            Common::MissingValue(name) => {
                return Ok(value_error(&format!("option `{name}' requires a value")))
            }
            Common::NotCommon => {}
        }
        match a {
            "-h" => {
                return Ok(super::show_usage(COMPACT_USAGE));
            }
            // Accepted by git's compact option array; each only steers the write
            // of the compacted layer, which is unported and bails below anyway.
            "--bitmap" | "--no-bitmap" | "--no-base" => {}
            "--incremental" => incremental = true,
            "--no-incremental" => incremental = false,
            "--write-chain-file" => no_chain = false,
            "--no-write-chain-file" => no_chain = true,
            "--base" => match it.next() {
                Some(_) => {}
                None => {
                    return Ok(value_error("option `base' requires a value"))
                }
            },
            _ if a.starts_with("--base=") => {}
            _ if a.starts_with("--") => {
                return Ok(usage_error(
                    Some(&format!("unknown option `{}'", &a[2..])),
                    COMPACT_USAGE,
                ));
            }
            _ => positional.push(orig),
        }
    }

    // `<from> <to>` are both required and there is no third form; anything else
    // is a bare usage block on stderr with no `error:` line.
    if positional.len() != 2 {
        return Ok(usage_error(None, COMPACT_USAGE));
    }
    let (from, to) = (positional[0], positional[1]);

    // `cmd_multi_pack_index_compact()` (builtin/multi-pack-index.c): checked before the
    // object directory is looked at.
    if no_chain && !incremental {
        return Ok(usage_error(
            Some("cannot use --no-write-chain-file without --incremental"),
            COMPACT_USAGE,
        ));
    }

    let (_repo, pack_dir) = object_store(object_dir)?;
    let layers = midx_chain_layers(&pack_dir);

    // git resolves `from` first, then `to`, and only then compares them: with
    // both endpoints bogus and equal it still reports the lookup failure.
    for endpoint in [from, to] {
        if !layers.iter().any(|l| l == endpoint) {
            eprintln!("fatal: could not find MIDX: {endpoint}");
            return Ok(ExitCode::from(128));
        }
    }
    if from == to {
        eprintln!("fatal: MIDX compaction endpoints must be unique");
        return Ok(ExitCode::from(128));
    }

    anyhow::bail!("compacting MIDX chain layers {from}..{to} is unported — gix-pack reads and writes v1 MIDX with zero base files only (multi_index/init.rs discards the base-file count), so a chain layer cannot be read back, let alone merged")
}

/// `repack`: batch small packs into new ones and rewrite the MIDX.
///
/// A port of `midx_repack()` (midx.c:2006). Option parsing reproduces git's
/// error paths byte-for-byte: `-h`, the `--object-dir` / `--progress` commons,
/// the `--batch-size=<n>` `OPT_MAGNITUDE` value grammar (base-0 numeric parse
/// plus optional k/m/g suffix, with git's three distinct diagnostics for an
/// empty, malformed or out-of-range value), the `--` operand terminator and
/// git's leftover-operand usage block.
///
/// The body then follows the C: load the MIDX (no MIDX means exit 0 with nothing
/// done, `midx.c:2024`), pick the packs to fold together with
/// [`included_packs_batch`] or [`included_packs_all`], and — when fewer than two
/// were picked — return without writing anything, which is the `goto cleanup`
/// both fill functions steer into. Otherwise every MIDX entry belonging to a
/// picked pack is handed to the pack writer, in MIDX order, and the MIDX is
/// rewritten over the new pack set (`write_midx_internal`, `midx.c:2085`).
///
/// The old packs are deliberately left in place: `midx_repack()` never unlinks
/// one — that is `expire`'s job, which the `incremental-repack` maintenance task
/// runs immediately before this.
///
/// **The new pack's bytes differ from git's**, as everywhere else this port
/// writes a pack: `gix-pack` stores every object undeltified, so the pack is
/// larger than git's and, since a pack is named after its own checksum, carries
/// a different name. The object set it covers is the same.
fn repack(rest: &[&str], mut object_dir: Option<PathBuf>, mut progress: Option<bool>) -> Result<ExitCode> {
    // `midx_repack()`'s `batch_size` parameter: `builtin/multi-pack-index.c`
    // leaves it 0 when `--batch-size` is absent, and 0 selects
    // `fill_included_packs_all()` over `fill_included_packs_batch()`.
    let mut batch_size: u64 = 0;
    let mut after_dd = false;
    // `repack` collects non-option words without stopping, then rejects them all
    // once parsing succeeds; a bad option encountered first still wins, so this
    // only fires after the loop.
    let mut has_operand = false;
    let mut it = rest.iter().copied();
    while let Some(orig) = it.next() {
        if after_dd {
            has_operand = true;
            continue;
        }
        if orig == "--" {
            after_dd = true;
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates, never takes an
        // `=<value>`, and is not reached past `--`. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if orig == "--help-all" {
            return Ok(super::show_usage(REPACK_USAGE));
        }
        let resolved = match super::canonical_long(orig, REPACK_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(orig, &first, &second, REPACK_USAGE))
            }
        };
        let a = resolved.as_ref();
        match a {
            "--progress" => progress = Some(true),
            "--no-progress" => progress = Some(false),
            _ => {}
        }
        match take_common(a, &mut it, &mut object_dir)? {
            Common::Consumed => continue,
            Common::MissingValue(name) => {
                return Ok(value_error(&format!("option `{name}' requires a value")))
            }
            Common::NotCommon => {}
        }
        match a {
            "-h" => {
                return Ok(super::show_usage(REPACK_USAGE));
            }
            "--batch-size" => match it.next() {
                Some(v) => match classify_magnitude(v) {
                    MagValue::Ok(size) => batch_size = size,
                    other => {
                        return Ok(value_error(&magnitude_error(v, other)))
                    }
                },
                None => {
                    return Ok(value_error("option `batch-size' requires a value"))
                }
            },
            _ if a.starts_with("--batch-size=") => {
                let v = &a["--batch-size=".len()..];
                match classify_magnitude(v) {
                    MagValue::Ok(size) => batch_size = size,
                    other => {
                        return Ok(value_error(&magnitude_error(v, other)))
                    }
                }
            }
            _ if a.starts_with("--") => {
                return Ok(usage_error(
                    Some(&format!("unknown option `{}'", &a[2..])),
                    REPACK_USAGE,
                ));
            }
            _ if a.len() > 1 && a.starts_with('-') => {
                let c = a.chars().nth(1).expect("checked length");
                return Ok(usage_error(Some(&format!("unknown switch `{c}'")), REPACK_USAGE));
            }
            // A bare word is an operand; `repack` takes none.
            _ => has_operand = true,
        }
    }

    if has_operand {
        return Ok(usage_error(None, REPACK_USAGE));
    }

    // `midx_repack()` (midx-write.c:2089-2181). No MIDX is a silent success.
    let (repo, pack_dir) = object_store(object_dir)?;
    let Some(midx) = load_existing(&repo, &pack_dir)? else {
        return Ok(ExitCode::SUCCESS);
    };
    if !pack_dir.join("multi-pack-index").exists() {
        crate::git_fatal!("cannot repack an incremental multi-pack-index");
    }
    let file = multi_index::File::at(pack_dir.join("multi-pack-index"), None)?;
    let label = format!("{}/pack", source_label(&repo, &pack_dir));
    let packs = midx_pack_stats(&midx.pack_names, &pack_dir, &label, repo.object_hash());
    let config = repo.config_snapshot();
    let pack_kept_objects = config.boolean("repack.packKeptObjects").unwrap_or(false);
    let include = match batch_size {
        0 => packs.iter().map(|p| p.wanted(pack_kept_objects)).collect(),
        _ => included_packs_batch(&file, &packs, batch_size, pack_kept_objects),
    };
    if include.iter().filter(|on| **on).count() <= 1 {
        return Ok(ExitCode::SUCCESS);
    }

    // The ids go to the child in MIDX entry order, which is object-id order.
    let mut ids = String::new();
    for entry in 0..file.num_objects() {
        let (pack, _offset) = file.pack_id_and_pack_offset_at_index(entry);
        if include.get(pack as usize).copied().unwrap_or(false) {
            ids.push_str(&format!("{}\n", file.oid_at_index(entry)));
        }
    }
    drop(file);
    let mut child = std::process::Command::new(crate::hosted::git_exe()?);
    child.arg("pack-objects").arg(pack_dir.join("pack"));
    if config.boolean("repack.useDeltaBaseOffset").unwrap_or(true) {
        child.arg("--delta-base-offset");
    }
    if config.boolean("repack.useDeltaIslands").unwrap_or(false) {
        child.arg("--delta-islands");
    }
    // `MIDX_PROGRESS`, which `cmd_multi_pack_index()` sets for a terminal.
    let progress = progress.unwrap_or_else(|| std::io::IsTerminal::is_terminal(&std::io::stderr()));
    child.arg(if progress { "--progress" } else { "-q" });
    child.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
    let Ok(mut child) = child.spawn() else {
        eprintln!("error: could not start pack-objects");
        return Ok(ExitCode::from(1));
    };
    if let Some(mut stdin) = child.stdin.take() {
        // A child that died has said why; git ignores the failed write as well.
        let _ = stdin.write_all(ids.as_bytes());
    }
    if !child.wait()?.success() {
        eprintln!("error: could not finish pack-objects");
        return Ok(ExitCode::from(1));
    }

    // The old packs stay: `midx_repack()` unlinks nothing.
    write_midx_internal(&repo, &pack_dir, WriteMidx::default())
}

/// What `fill_included_packs_*` need to know about one pack a MIDX names: the
/// fields `struct packed_git` supplies them.
#[derive(Default)]
struct MidxPack {
    /// `prepare_midx_pack()`: the pack file the MIDX names is there.
    present: bool,
    /// `p->pack_size`.
    pack_size: u64,
    /// `p->num_objects`, 0 when `open_pack_index()` fails.
    num_objects: u64,
    /// `p->mtime`, the sort key of `compare_by_mtime()`.
    mtime: u64,
    /// `p->pack_keep`: a `.keep` file sits beside the pack.
    keep: bool,
    /// `p->is_cruft`: a `.mtimes` file sits beside the pack.
    cruft: bool,
}

impl MidxPack {
    /// `want_included_pack()` (midx-write.c:1992-2007).
    fn wanted(&self, pack_kept_objects: bool) -> bool {
        self.present && (pack_kept_objects || !self.keep) && !self.cruft && self.num_objects > 0
    }
}

/// Read the `struct packed_git` fields of every pack the MIDX names, in MIDX pack
/// order, which is the order both fill functions index `include_pack` by.
fn midx_pack_stats(names: &[String], pack_dir: &Path, label: &str, hash: gix::hash::Kind) -> Vec<MidxPack> {
    names
        .iter()
        .map(|name| {
            let index = pack_dir.join(name);
            let Some(meta) = fs::metadata(index.with_extension("pack")).ok().filter(fs::Metadata::is_file) else {
                return MidxPack::default();
            };
            MidxPack {
                present: true,
                pack_size: meta.len(),
                num_objects: open_pack_index(&index, label, hash).map_or(0, |idx| u64::from(idx.num_objects())),
                mtime: mtime_seconds(&meta),
                keep: index.with_extension("keep").exists(),
                cruft: index.with_extension("mtimes").exists(),
            }
        })
        .collect()
}

/// `fill_included_packs_batch()` (midx-write.c:2026-2087): walk the packs oldest
/// first and take those whose *referenced* share of their own bytes is under
/// `batch_size`, stopping once the taken bytes reach it.
///
/// "Referenced" is the count of MIDX entries that resolve to the pack, so a pack
/// the MIDX has mostly superseded is charged only for the part still in use.
fn included_packs_batch(
    file: &multi_index::File,
    packs: &[MidxPack],
    batch_size: u64,
    pack_kept_objects: bool,
) -> Vec<bool> {
    let mut referenced = vec![0u64; packs.len()];
    for entry in 0..file.num_objects() {
        let (pack, _offset) = file.pack_id_and_pack_offset_at_index(entry);
        if let Some(count) = referenced.get_mut(pack as usize) {
            *count += 1;
        }
    }

    // A pack whose file is missing keeps the zeroed mtime of `CALLOC_ARRAY()`.
    let mut order: Vec<usize> = (0..packs.len()).collect();
    super::pack_objects::platform_qsort(&mut order, &|a, b| packs[a].mtime.cmp(&packs[b].mtime));

    let mut include = vec![false; packs.len()];
    let mut total_size: u64 = 0;
    for i in order {
        if total_size >= batch_size {
            break;
        }
        let p = &packs[i];
        if !p.wanted(pack_kept_objects) {
            continue;
        }
        // "Use shifted integer arithmetic to calculate the expected pack size to
        // ~4 significant digits".
        let expected_size = ((referenced[i] << 14) / p.num_objects)
            .saturating_mul(p.pack_size)
            .saturating_add(1 << 13)
            >> 14;
        if expected_size >= batch_size {
            continue;
        }
        total_size = total_size.saturating_add(expected_size);
        include[i] = true;
    }
    include
}

/// Classify a `--batch-size` value the way git's `OPT_MAGNITUDE` does and return
/// the exact `error:` text git prints, or `None` when the value is accepted.
///
/// git parses it through `git_parse_ulong`: reject any `-` outright, run
/// `strtoumax(value, &end, 0)` (base 0 — `0x` hex, leading `0` octal, else
/// decimal, skipping leading whitespace and a single `+`), then require the
/// remainder to be an empty or a `k`/`m`/`g` suffix (case-insensitive). An empty
/// value, a malformed one and an out-of-`unsigned long`-range one each get a
/// distinct message; the range bound prints literally as `[0,-1]` in git 2.55.
fn batch_size_error(v: &str) -> Option<String> {
    match classify_magnitude(v) {
        MagValue::Ok(_) => None,
        other => Some(magnitude_error(v, other)),
    }
}

/// git's diagnostic for a `--batch-size` value [`classify_magnitude`] rejected.
///
/// Never called with [`MagValue::Ok`], which is not an error; that arm reports
/// the accepted-value message so a future caller cannot pass one silently.
fn magnitude_error(v: &str, value: MagValue) -> String {
    match value {
        MagValue::Ok(_) => format!("value {v} for option `batch-size' was accepted"),
        MagValue::Empty => "option `batch-size' expects a numerical value".to_string(),
        MagValue::Invalid => {
            "option `batch-size' expects a non-negative integer value with an optional k/m/g suffix"
                .to_string()
        }
        MagValue::Range => format!("value {v} for option `batch-size' not in range [0,-1]"),
    }
}

/// The four outcomes of a magnitude parse: the accepted value, or one of git's
/// three diagnostics.
enum MagValue {
    /// The parsed value, suffix applied.
    Ok(u64),
    /// The value was the empty string.
    Empty,
    /// Non-numeric, negative, or a bad unit suffix.
    Invalid,
    /// Numerically valid but larger than an `unsigned long` can hold.
    Range,
}

/// A faithful port of `git_parse_ulong` (base-0 numeric parse + k/m/g suffix),
/// classified into [`MagValue`]. The upper bound is `u64::MAX`, matching
/// `unsigned long` on git's 64-bit targets.
fn classify_magnitude(arg: &str) -> MagValue {
    if arg.is_empty() {
        return MagValue::Empty;
    }
    // `git_parse_unsigned` rejects a `-` anywhere before touching `strtoumax`,
    // which would otherwise accept negatives by wrapping.
    if arg.contains('-') {
        return MagValue::Invalid;
    }
    let b = arg.as_bytes();
    let mut i = 0;
    // strtoumax skips leading C-locale whitespace, then a single optional `+`.
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    if i < b.len() && b[i] == b'+' {
        i += 1;
    }
    // base 0: `0x`/`0X` -> hex, leading `0` -> octal, else decimal.
    let (radix, start): (u128, usize) =
        if i + 1 < b.len() && b[i] == b'0' && (b[i + 1] == b'x' || b[i + 1] == b'X') {
            (16, i + 2)
        } else if i < b.len() && b[i] == b'0' {
            (8, i)
        } else {
            (10, i)
        };
    let mut val: u128 = 0;
    let mut any = false;
    let mut too_big = false;
    let mut j = start;
    while j < b.len() {
        let digit = match b[j] {
            c @ b'0'..=b'9' => (c - b'0') as u128,
            c @ b'a'..=b'f' => (c - b'a' + 10) as u128,
            c @ b'A'..=b'F' => (c - b'A' + 10) as u128,
            _ => break,
        };
        if digit >= radix {
            break;
        }
        any = true;
        match val.checked_mul(radix).and_then(|v| v.checked_add(digit)) {
            Some(v) => val = v,
            None => too_big = true,
        }
        j += 1;
    }
    // git checks `strtoumax`'s ERANGE before it looks at the suffix.
    if too_big {
        return MagValue::Range;
    }
    if !any {
        return MagValue::Invalid;
    }
    let factor: u128 = match &arg[j..] {
        "" => 1,
        "k" | "K" => 1024,
        "m" | "M" => 1024 * 1024,
        "g" | "G" => 1024 * 1024 * 1024,
        _ => return MagValue::Invalid,
    };
    match val.checked_mul(factor) {
        Some(uval) if uval <= u64::MAX as u128 => MagValue::Ok(uval as u64),
        _ => MagValue::Range,
    }
}

/// Checksums of the MIDX layers `compact` can name, newest last.
///
/// A chain lists its layers in `multi-pack-index.d/multi-pack-index-chain`; a
/// flat MIDX is treated by git as a one-layer chain identified by its own
/// trailing checksum.
fn midx_chain_layers(pack_dir: &Path) -> Vec<String> {
    let chain = pack_dir
        .join("multi-pack-index.d")
        .join("multi-pack-index-chain");
    if let Ok(text) = fs::read_to_string(&chain) {
        return text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
    }
    let flat = pack_dir.join("multi-pack-index");
    match multi_index::File::at(&flat, None) {
        Ok(file) => vec![file.checksum().to_string()],
        Err(_) => Vec::new(),
    }
}

/// The repository and its `<objdir>/pack` directory, honouring `--object-dir`.
fn object_store(object_dir: Option<PathBuf>) -> Result<(gix::Repository, PathBuf)> {
    let repo = crate::setup::discover()?;
    let primary = repo.objects.store_ref().path().to_path_buf();
    let objdir = object_dir.unwrap_or_else(|| primary.clone());

    // `handle_object_dir_option()` (builtin/multi-pack-index.c:89-96): `odb_find_source()`
    // compares the real path of the directory with that of the repository's own object
    // directory and of each alternate.
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let wanted = real(&objdir);
    let mut sources = vec![primary];
    sources.extend(repo.objects.store_ref().alternate_db_paths().unwrap_or_default());
    if !sources.iter().any(|source| real(source) == wanted) {
        crate::git_fatal!(
            "object directory is not an alternate of the current repository: '{}'",
            objdir.display()
        );
    }
    let pack_dir = objdir.join("pack");
    Ok((repo, pack_dir))
}

/// Refuse to operate on a repository whose MIDX is a chain.
///
/// Tearing one down and replacing it with a flat MIDX is not modelled, and
/// leaving a fresh flat MIDX beside a live chain would put the repository in a
/// state git never produces.
fn reject_chain(pack_dir: &Path) -> Result<()> {
    let chain = pack_dir.join("multi-pack-index.d");
    if chain.exists() {
        anyhow::bail!("an incremental multi-pack-index chain is present at {chain:?}; rewriting it is unported");
    }
    Ok(())
}

/// Outcome of trying to interpret `a` as one of the two options every
/// sub-command shares with the top level.
#[allow(clippy::enum_variant_names)] // Consumed/MissingValue/NotCommon are the intended names
enum Common {
    /// Recognised and fully handled, including any separate value argument.
    Consumed,
    /// Recognised but the following value argument was missing; carries the
    /// option name for the error message.
    MissingValue(&'static str),
    /// Not one of the common options; the caller must handle it.
    NotCommon,
}

/// `--object-dir[=<dir>]`, `--no-object-dir`, `--progress` and `--no-progress`,
/// accepted identically at the top level and after any sub-command exactly as
/// git's per-sub-command option arrays repeat them.
fn take_common<'a>(
    a: &str,
    it: &mut impl Iterator<Item = &'a str>,
    object_dir: &mut Option<PathBuf>,
) -> Result<Common> {
    match a {
        // Progress is written to stderr by git and never influences stdout, so
        // discarding it keeps every compared byte identical.
        "--progress" | "--no-progress" => Ok(Common::Consumed),
        "--no-object-dir" => {
            *object_dir = None;
            Ok(Common::Consumed)
        }
        "--object-dir" => match it.next() {
            Some(v) => {
                *object_dir = Some(real_pathdup(v)?);
                Ok(Common::Consumed)
            }
            None => Ok(Common::MissingValue("object-dir")),
        },
        _ => match a.strip_prefix("--object-dir=") {
            Some(v) => {
                *object_dir = Some(real_pathdup(v)?);
                Ok(Common::Consumed)
            }
            None => Ok(Common::NotCommon),
        },
    }
}

/// `real_pathdup(arg, 1)` (abspath.c `strbuf_realpath()` with `REALPATH_DIE_ON_ERROR`), which
/// `parse_object_dir()` runs the moment the option is read: every component but the last has
/// to exist, the last may be missing, and the first that fails dies as
/// `Invalid path '<path up to it>': <strerror>`.
///
/// The argument is taken relative to the process's working directory, not to the prefix —
/// `OPT_CALLBACK` hands the raw string over.
fn real_pathdup(arg: &str) -> Result<PathBuf> {
    crate::pathspec::real_path_strict(arg).map_err(crate::fatal::die)
}

/// Remove `<pack_dir>/multi-pack-index` when it still names a pack that is gone.
///
/// git's `repack -d` deletes the MIDX together with the packs it superseded, so
/// the index never outlives them. A MIDX that does outlive them keeps answering
/// object lookups with `(pack, offset)` pairs pointing at a file that no longer
/// exists, and the object then reads as missing even though another pack holds
/// it. `write_midx()` only ever writes the flat form, so that is the only layout
/// checked here.
pub(crate) fn drop_stale_midx(pack_dir: &Path) {
    let midx = pack_dir.join("multi-pack-index");
    let Ok(file) = multi_index::File::at(&midx, None) else {
        return;
    };
    let stale = file.index_names().iter().any(|name| {
        let idx = pack_dir.join(name);
        !idx.is_file() || !idx.with_extension("pack").is_file()
    });
    if stale {
        let _ = fs::remove_file(&midx);
    }
}

/// Sorted UTF-8 entry names of `dir`; a missing or unreadable directory yields
/// nothing, which is how git treats an object store with no `pack` directory.
fn dir_names(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// git's parse-options failure shape: an optional `error: <msg>` line followed
/// by the relevant usage block, both on stderr, exit 129.
fn usage_error(msg: Option<&str>, usage: &str) -> ExitCode {
    match msg {
        Some(m) => eprint!("error: {m}\n{usage}"),
        None => eprint!("{usage}"),
    }
    ExitCode::from(129)
}

/// git's parse-options failure shape for a *value* error: the `error: <msg>`
/// line alone, with no usage block.
///
/// `parse_options()` (parse-options.c:1198-1201) exits 129 straight away for
/// `PARSE_OPT_ERROR` — the code `opterror()` and every value callback return —
/// and only reaches `usage_with_options()` for `PARSE_OPT_UNKNOWN`
/// (parse-options.c:1214-1223) and for the `need a subcommand` arm
/// (parse-options.c:1208-1211). So `option `<name>' requires a value` and the
/// `OPT_MAGNITUDE` value diagnostics print no usage, while `unknown option`,
/// `unknown switch`, `need a subcommand` and the command's own
/// `usage_with_options()` validations all do.
fn value_error(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::from(129)
}

// ===========================================================================
// `midx.c`: loading a multi-pack-index, and `verify_midx_file()`
// ===========================================================================

const MIDX_SIGNATURE: u32 = 0x4d49_4458;
const MIDX_VERSION_V1: u8 = 1;
const MIDX_VERSION_V2: u8 = 2;
const MIDX_HEADER_SIZE: usize = 12;
const MIDX_CHUNK_ALIGNMENT: u64 = 4;
const CHUNK_TOC_ENTRY_SIZE: usize = 12;
const MIDX_CHUNK_OFFSET_WIDTH: usize = 8;
const MIDX_LARGE_OFFSET_NEEDED: u32 = 0x8000_0000;
const MIDX_CHUNKID_PACKNAMES: u32 = 0x504e_414d;
const MIDX_CHUNKID_OIDFANOUT: u32 = 0x4f49_4446;
const MIDX_CHUNKID_OIDLOOKUP: u32 = 0x4f49_444c;
const MIDX_CHUNKID_OBJECTOFFSETS: u32 = 0x4f4f_4646;
const MIDX_CHUNKID_LARGEOFFSETS: u32 = 0x4c4f_4646;
/// `SPARSE_PROGRESS_INTERVAL` (midx.c:915-920).
const SPARSE_PROGRESS_INTERVAL: usize = 1 << 12;

/// What loading a multi-pack-index printed, in order — `error()` and `warning()` lines with
/// their prefixes — and the `die()` message that ended it, if one did.
#[derive(Default)]
pub(crate) struct MidxLog {
    pub(crate) lines: Vec<String>,
    pub(crate) died: Option<String>,
}

/// One loaded `struct multi_pack_index` layer: the file and where its chunks sit in it.
struct MidxLayer {
    data: Vec<u8>,
    hash_len: usize,
    num_objects: u32,
    num_packs: u32,
    pack_names: Vec<String>,
    fanout: usize,
    lookup: usize,
    offsets: usize,
    /// `chunk_large_offsets` and its length.
    large: Option<(usize, usize)>,
    num_objects_in_base: u32,
    num_packs_in_base: u32,
}

fn be32(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().expect("four bytes"))
}

fn be64(data: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(data[at..at + 8].try_into().expect("eight bytes"))
}

/// `oid_version()` (chunk-format.c:205-215).
fn oid_version(hash: gix::hash::Kind) -> u8 {
    match hash {
        gix::hash::Kind::Sha256 => 2,
        _ => 1,
    }
}

/// `read_table_of_contents()` (chunk-format.c:104-164): each chunk's id, start and size, or
/// `None` after the `error()` it printed. `Err` for a table that runs past the end of the
/// file, which git reads out of its mapping without a check.
fn read_table_of_contents(
    data: &[u8],
    toc_offset: usize,
    toc_length: usize,
    rawsz: usize,
    log: &mut MidxLog,
) -> Result<Option<Vec<(u32, usize, usize)>>> {
    if toc_offset + (toc_length + 1) * CHUNK_TOC_ENTRY_SIZE > data.len() {
        bail!("a multi-pack-index chunk table past the end of its file is not ported");
    }
    let mut chunks: Vec<(u32, usize, usize)> = Vec::new();
    let mut at = toc_offset;
    for _ in 0..toc_length {
        let chunk_id = be32(data, at);
        let chunk_offset = be64(data, at + 4);
        if chunk_id == 0 {
            log.lines.push("error: terminating chunk id appears earlier than expected".into());
            return Ok(None);
        }
        if chunk_offset % MIDX_CHUNK_ALIGNMENT != 0 {
            log.lines.push(format!("error: chunk id {chunk_id:x} not {MIDX_CHUNK_ALIGNMENT}-byte aligned"));
            return Ok(None);
        }
        at += CHUNK_TOC_ENTRY_SIZE;
        let next_chunk_offset = be64(data, at + 4);
        if next_chunk_offset < chunk_offset || next_chunk_offset > (data.len() - rawsz) as u64 {
            log.lines.push(format!("error: improper chunk offset(s) {chunk_offset:x} and {next_chunk_offset:x}"));
            return Ok(None);
        }
        if chunks.iter().any(|&(id, _, _)| id == chunk_id) {
            log.lines.push(format!("error: duplicate chunk ID {chunk_id:x} found"));
            return Ok(None);
        }
        chunks.push((chunk_id, chunk_offset as usize, (next_chunk_offset - chunk_offset) as usize));
    }
    let chunk_id = be32(data, at);
    if chunk_id != 0 {
        log.lines.push(format!("error: final chunk has non-zero id {chunk_id:x}"));
        return Ok(None);
    }
    Ok(Some(chunks))
}

/// `load_multi_pack_index_one()` (midx.c:108-230) for the file at `path`, which `label`
/// spells as git names it. `None` when it is absent or failed to load; a `die()` is left in
/// `log.died`, and nothing past it is attempted.
fn load_multi_pack_index_one(path: &Path, label: &str, hash: gix::hash::Kind, log: &mut MidxLog) -> Result<Option<MidxLayer>> {
    let Ok(data) = fs::read(path) else {
        return Ok(None);
    };
    let rawsz = hash.len_in_bytes();
    if data.len() < MIDX_HEADER_SIZE + rawsz {
        log.lines.push(format!("error: multi-pack-index file {label} is too small"));
        return Ok(None);
    }
    let signature = be32(&data, 0);
    if signature != MIDX_SIGNATURE {
        log.died = Some(format!(
            "multi-pack-index signature 0x{signature:08x} does not match signature 0x{MIDX_SIGNATURE:08x}"
        ));
        return Ok(None);
    }
    let version = data[4];
    if version != MIDX_VERSION_V1 && version != MIDX_VERSION_V2 {
        log.died = Some(format!("multi-pack-index version {version} not recognized"));
        return Ok(None);
    }
    let hash_version = data[5];
    if hash_version != oid_version(hash) {
        log.lines.push(format!(
            "error: multi-pack-index hash version {hash_version} does not match version {}",
            oid_version(hash)
        ));
        return Ok(None);
    }
    let num_chunks = data[6] as usize;
    let num_packs = be32(&data, 8);
    let Some(chunks) = read_table_of_contents(&data, MIDX_HEADER_SIZE, num_chunks, rawsz, log)? else {
        return Ok(None);
    };
    let chunk = |id: u32| chunks.iter().find(|&&(c, _, _)| c == id).map(|&(_, start, size)| (start, size));
    let die = |log: &mut MidxLog, msg: &str| {
        log.died = Some(msg.to_owned());
        Ok(None)
    };

    let Some((names_at, names_len)) = chunk(MIDX_CHUNKID_PACKNAMES) else {
        return die(log, "multi-pack-index required pack-name chunk missing or corrupted");
    };
    // `midx_read_oid_fanout()` (midx.c:51-73).
    let fanout_ok = match chunk(MIDX_CHUNKID_OIDFANOUT) {
        None => None,
        Some((_, size)) if size != 4 * 256 => {
            log.lines.push("error: multi-pack-index OID fanout is of the wrong size".into());
            None
        }
        Some((at, _)) => {
            let mut ok = Some(at);
            for i in 0..255 {
                let (a, b) = (be32(&data, at + 4 * i), be32(&data, at + 4 * (i + 1)));
                if a > b {
                    log.lines.push(format!(
                        "error: oid fanout out of order: fanout[{i}] = {a:x} > {b:x} = fanout[{}]",
                        i + 1
                    ));
                    ok = None;
                    break;
                }
            }
            ok
        }
    };
    let Some(fanout) = fanout_ok else {
        return die(log, "multi-pack-index required OID fanout chunk missing or corrupted");
    };
    let num_objects = be32(&data, fanout + 4 * 255);
    // `midx_read_oid_lookup()` (midx.c:75-87).
    let lookup = match chunk(MIDX_CHUNKID_OIDLOOKUP) {
        Some((at, size)) if size == rawsz * num_objects as usize => Some(at),
        Some(_) => {
            log.lines.push("error: multi-pack-index OID lookup chunk is the wrong size".into());
            None
        }
        None => None,
    };
    let Some(lookup) = lookup else {
        return die(log, "multi-pack-index required OID lookup chunk missing or corrupted");
    };
    // `midx_read_object_offsets()` (midx.c:89-100).
    let offsets = match chunk(MIDX_CHUNKID_OBJECTOFFSETS) {
        Some((at, size)) if size == num_objects as usize * MIDX_CHUNK_OFFSET_WIDTH => Some(at),
        Some(_) => {
            log.lines.push("error: multi-pack-index object offset chunk is the wrong size".into());
            None
        }
        None => None,
    };
    let Some(offsets) = offsets else {
        return die(log, "multi-pack-index required object offsets chunk missing or corrupted");
    };
    let large = chunk(MIDX_CHUNKID_LARGEOFFSETS);

    let names = &data[names_at..names_at + names_len];
    let mut pack_names: Vec<String> = Vec::with_capacity(num_packs as usize);
    let mut cur = 0usize;
    for i in 0..num_packs as usize {
        let Some(end) = names[cur..].iter().position(|&b| b == 0) else {
            return die(log, "multi-pack-index pack-name chunk is too short");
        };
        let name = String::from_utf8_lossy(&names[cur..cur + end]).into_owned();
        cur += end + 1;
        if version == MIDX_VERSION_V1 && i > 0 && name.as_bytes() <= pack_names[i - 1].as_bytes() {
            return die(
                log,
                &format!("multi-pack-index pack names out of order: '{}' before '{name}'", pack_names[i - 1]),
            );
        }
        pack_names.push(name);
    }
    Ok(Some(MidxLayer {
        data,
        hash_len: rawsz,
        num_objects,
        num_packs,
        pack_names,
        fanout,
        lookup,
        offsets,
        large,
        num_objects_in_base: 0,
        num_packs_in_base: 0,
    }))
}

/// `load_multi_pack_index_chain()` (midx.c:255-397) under `<pack>/multi-pack-index.d`: the
/// layers it loaded, base first, which stop short of the chain file where a line is not a
/// hash or a layer will not load.
fn load_multi_pack_index_chain(pack_dir: &Path, label: &str, hash: gix::hash::Kind, log: &mut MidxLog) -> Result<Vec<MidxLayer>> {
    let mut chain: Vec<MidxLayer> = Vec::new();
    let Ok(file) = fs::read(pack_dir.join("multi-pack-index.d/multi-pack-index-chain")) else {
        return Ok(chain);
    };
    let hexsz = hash.len_in_hex();
    // `open_multi_pack_index_chain()`: an empty file is a missing one.
    if file.len() < hexsz {
        if !file.is_empty() {
            log.lines.push("warning: multi-pack-index chain file too small".into());
        }
        return Ok(chain);
    }
    let count = file.len() / (hexsz + 1);
    let mut lines = file.split_inclusive(|&b| b == b'\n');
    for _ in 0..count {
        let Some(line) = lines.next() else { break };
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        // `get_oid_hex_algop()` reads the first `hexsz` digits and ignores the rest.
        let Some(layer) = line.get(..hexsz).and_then(|hex| gix::ObjectId::from_hex(hex).ok()) else {
            log.lines.push(format!(
                "warning: invalid multi-pack-index chain: line '{}' not a hash",
                String::from_utf8_lossy(line)
            ));
            break;
        };
        let name = format!("multi-pack-index-{layer}.midx");
        let path = pack_dir.join("multi-pack-index.d").join(&name);
        let layer_label = format!("{label}.d/{name}");
        let loaded = load_multi_pack_index_one(&path, &layer_label, hash, log)?;
        if log.died.is_some() {
            return Ok(chain);
        }
        let mut valid = false;
        if let Some(mut m) = loaded {
            // `add_midx_to_chain()` (midx.c:280-306).
            match chain.last() {
                Some(base) if base.num_packs.checked_add(base.num_packs_in_base).is_none() => log
                    .lines
                    .push(format!("warning: pack count in base MIDX too high: {}", base.num_packs_in_base)),
                Some(base) if base.num_objects.checked_add(base.num_objects_in_base).is_none() => log
                    .lines
                    .push(format!("warning: object count in base MIDX too high: {}", base.num_objects_in_base)),
                base => {
                    if let Some(base) = base {
                        m.num_packs_in_base = base.num_packs + base.num_packs_in_base;
                        m.num_objects_in_base = base.num_objects + base.num_objects_in_base;
                    }
                    chain.push(m);
                    valid = true;
                }
            }
        }
        if !valid {
            log.lines.push("warning: unable to find all multi-pack index files".into());
            break;
        }
    }
    Ok(chain)
}

/// `load_multi_pack_index()` (midx.c:399-413): `<pack>/multi-pack-index`, else the chain.
/// `label` spells `<pack>/multi-pack-index` as git names it. Empty when there is none.
pub(crate) fn load_multi_pack_index(pack_dir: &Path, label: &str, hash: gix::hash::Kind, log: &mut MidxLog) -> Result<usize> {
    Ok(load_midx_layers(pack_dir, label, hash, log)?.len())
}

fn load_midx_layers(pack_dir: &Path, label: &str, hash: gix::hash::Kind, log: &mut MidxLog) -> Result<Vec<MidxLayer>> {
    if let Some(m) = load_multi_pack_index_one(&pack_dir.join("multi-pack-index"), label, hash, log)? {
        return Ok(vec![m]);
    }
    if log.died.is_some() {
        return Ok(Vec::new());
    }
    load_multi_pack_index_chain(pack_dir, label, hash, log)
}

/// A `struct multi_pack_index` with its chain, tip last, and the pack each pack-int-id
/// `prepare_midx_pack()` loaded.
struct MidxChain<'a> {
    layers: Vec<MidxLayer>,
    pack_dir: &'a Path,
    /// `<objdir>/pack` as git spells it in a pack's name.
    pack_label: &'a str,
    /// `m->packs[]` over every layer: `None` not tried yet, `Some(None)` `MIDX_PACK_ERROR`.
    packs: Vec<Option<Option<LoadedPack>>>,
}

/// One `struct packed_git` a midx loaded.
struct LoadedPack {
    /// `p->pack_name`, `<objdir>/pack/pack-<hash>.pack` as git spells it.
    name: String,
    path: PathBuf,
    idx_path: PathBuf,
    /// `p->pack_size`, from `add_packed_git()`'s `stat()`.
    size: u64,
    /// `p->index_data`, once `open_pack_index()` loaded it.
    idx: Option<gix::odb::pack::index::File>,
    /// `p->pack_fd != -1`.
    open: bool,
}

impl MidxChain<'_> {
    fn tip(&self) -> &MidxLayer {
        self.layers.last().expect("a loaded midx")
    }

    /// `midx_for_object()` (midx.c:420-434): the layer holding position `pos`, and the
    /// position within it.
    fn for_object(&self, pos: u32) -> Result<(&MidxLayer, usize)> {
        let m = self
            .layers
            .iter()
            .rev()
            .find(|m| pos >= m.num_objects_in_base)
            .expect("the base layer starts at 0");
        if pos >= m.num_objects + m.num_objects_in_base {
            return Err(crate::fatal::die("invalid MIDX object position, MIDX is likely corrupt"));
        }
        Ok((m, (pos - m.num_objects_in_base) as usize))
    }

    /// `nth_midxed_object_oid()` (midx.c:542-555).
    fn oid(&self, pos: u32) -> Result<gix::ObjectId> {
        let (m, n) = self.for_object(pos)?;
        let at = m.lookup + m.hash_len * n;
        Ok(gix::ObjectId::from_bytes_or_panic(&m.data[at..at + m.hash_len]))
    }

    /// `nth_midxed_pack_int_id()` (midx.c:578-584).
    fn pack_int_id(&self, pos: u32) -> Result<u32> {
        let (m, n) = self.for_object(pos)?;
        Ok(m.num_packs_in_base + be32(&m.data, m.offsets + n * MIDX_CHUNK_OFFSET_WIDTH))
    }

    /// `nth_midxed_offset()` (midx.c:557-576).
    fn offset(&self, pos: u32) -> Result<u64> {
        let (m, n) = self.for_object(pos)?;
        let offset32 = be32(&m.data, m.offsets + n * MIDX_CHUNK_OFFSET_WIDTH + 4);
        match m.large {
            Some((at, len)) if offset32 & MIDX_LARGE_OFFSET_NEEDED != 0 => {
                let index = (offset32 ^ MIDX_LARGE_OFFSET_NEEDED) as usize;
                if index >= len / 8 {
                    return Err(crate::fatal::die("multi-pack-index large offset out of bounds"));
                }
                Ok(be64(&m.data, at + 8 * index))
            }
            _ => Ok(u64::from(offset32)),
        }
    }

    /// `bsearch_midx()` (midx.c:531-540): every layer from the tip down, each through
    /// `bsearch_hash()` (hash-lookup.c:107-134).
    fn bsearch(&self, oid: &gix::oid) -> Option<u32> {
        let hash = oid.as_bytes();
        for m in self.layers.iter().rev() {
            let fan = |i: usize| be32(&m.data, m.fanout + 4 * i);
            let mut hi = fan(hash[0] as usize);
            let mut lo = if hash[0] == 0 { 0 } else { fan(hash[0] as usize - 1) };
            while lo < hi {
                let mi = lo + (hi - lo) / 2;
                let at = m.lookup + mi as usize * m.hash_len;
                match m.data[at..at + m.hash_len].cmp(hash) {
                    std::cmp::Ordering::Equal => return Some(mi + m.num_objects_in_base),
                    std::cmp::Ordering::Greater => hi = mi,
                    std::cmp::Ordering::Less => lo = mi + 1,
                }
            }
        }
        None
    }

    /// `prepare_midx_pack()` (midx.c:456-485) through `add_packed_git()` (packfile.c:710-776):
    /// the pack loads when its name is an `.idx` and its `.pack` is a regular file.
    /// Returns whether it failed.
    fn prepare_pack(&mut self, pack_int_id: u32) -> Result<bool> {
        let total = self.tip().num_packs + self.tip().num_packs_in_base;
        let m = self
            .layers
            .iter()
            .rev()
            .find(|m| pack_int_id >= m.num_packs_in_base)
            .expect("the base layer starts at 0");
        if pack_int_id >= m.num_packs + m.num_packs_in_base {
            return Err(crate::fatal::die(format!("bad pack-int-id: {pack_int_id} ({total} total packs)")));
        }
        if let Some(state) = &self.packs[pack_int_id as usize] {
            return Ok(state.is_none());
        }
        let name = &m.pack_names[(pack_int_id - m.num_packs_in_base) as usize];
        let loaded = name.strip_suffix(".idx").and_then(|base| {
            let path = self.pack_dir.join(format!("{base}.pack"));
            let meta = fs::metadata(&path).ok().filter(|meta| meta.is_file())?;
            Some(LoadedPack {
                name: format!("{}/{base}.pack", self.pack_label),
                idx_path: self.pack_dir.join(name),
                path,
                size: meta.len(),
                idx: None,
                open: false,
            })
        });
        let failed = loaded.is_none();
        self.packs[pack_int_id as usize] = Some(loaded);
        Ok(failed)
    }

    fn pack(&mut self, pack_int_id: u32) -> Option<&mut LoadedPack> {
        self.packs.get_mut(pack_int_id as usize)?.as_mut()?.as_mut()
    }
}

impl LoadedPack {
    /// `open_pack_index()` (packfile.c:265-283): load the `.idx` once, after
    /// `check_packed_git_idx()`'s `error()` when it will not load.
    fn open_index(&mut self, hash: gix::hash::Kind) -> bool {
        if self.idx.is_some() {
            return true;
        }
        match gix::odb::pack::index::File::at(&self.idx_path, hash) {
            Ok(idx) => {
                self.idx = Some(idx);
                true
            }
            Err(_) => {
                super::index_pack::report_bad_idx_size(&self.idx_path, hash);
                false
            }
        }
    }

    /// `is_pack_valid()` (packfile.c:1785-1794), which is `open_packed_git_1()`
    /// (packfile.c:529-596) on a pack whose descriptor is closed.
    fn is_valid(&mut self, hash: gix::hash::Kind) -> bool {
        if self.open {
            return true;
        }
        if !self.open_index(hash) {
            eprintln!("error: packfile {} index unavailable", self.name);
            return false;
        }
        let Ok(data) = fs::read(&self.path) else {
            return false;
        };
        let name = &self.name;
        if data.len() as u64 != self.size {
            eprintln!("error: packfile {name} size changed");
            return false;
        }
        if data.len() < 12 {
            eprintln!("error: file {name} is far too short to be a packfile");
            return false;
        }
        if &data[..4] != b"PACK" {
            eprintln!("error: file {name} is not a GIT packfile");
            return false;
        }
        let version = be32(&data, 4);
        if version != 2 && version != 3 {
            eprintln!("error: packfile {name} is version {version} and not supported (try upgrading GIT to a newer version)");
            return false;
        }
        let idx = self.idx.as_ref().expect("opened above");
        let entries = be32(&data, 8);
        if entries != idx.num_objects() {
            eprintln!(
                "error: packfile {name} claims to have {entries} objects while index indicates {} objects",
                idx.num_objects()
            );
            return false;
        }
        let hashsz = hash.len_in_bytes();
        if data.len() < hashsz {
            eprintln!("error: packfile {name} signature is unavailable");
            return false;
        }
        if data[data.len() - hashsz..] != *idx.pack_checksum().as_bytes() {
            eprintln!("error: packfile {name} does not match index");
            return false;
        }
        self.open = true;
        true
    }
}

/// A `start_sparse_progress()` meter: `stop_progress()` first displays the total when the
/// last value displayed was not it (`finish_if_sparse()`, progress.c:325-330).
struct SparseMeter {
    meter: crate::progress::Meter,
    total: usize,
    last: Option<usize>,
}

impl SparseMeter {
    fn new(title: &'static str, total: usize, on: bool) -> Self {
        Self { meter: crate::progress::Meter::counted(title, total, on), total, last: None }
    }

    fn display(&mut self, n: usize) {
        self.last = Some(n);
        self.meter.set(n);
    }

    /// `midx_display_sparse_progress()` (midx.c:917-922).
    fn display_sparse(&mut self, n: usize) {
        if n & (SPARSE_PROGRESS_INTERVAL - 1) == 0 {
            self.display(n);
        }
    }

    fn stop(mut self) {
        if self.last != Some(self.total) {
            self.display(self.total);
        }
        self.meter.stop("done");
    }
}

/// `verify_midx_file()` (midx.c:925-1080) for the source whose pack directory is
/// `pack_dir`, `pack_label` spelling it as git does. Every report goes to stderr through
/// `midx_report()`, without a prefix; the answer is the exit code.
fn verify_midx_file(pack_dir: &Path, pack_label: &str, hash: gix::hash::Kind, progress: bool) -> Result<ExitCode> {
    let midx_label = format!("{pack_label}/multi-pack-index");
    let mut log = MidxLog::default();
    let layers = load_midx_layers(pack_dir, &midx_label, hash, &mut log)?;
    for line in &log.lines {
        eprintln!("{line}");
    }
    if let Some(msg) = log.died {
        return Err(crate::fatal::die(msg));
    }
    if layers.is_empty() {
        if fs::metadata(pack_dir.join("multi-pack-index")).is_ok() {
            eprintln!("error: multi-pack-index file exists, but failed to parse");
            return Ok(ExitCode::from(1));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let total_packs = {
        let tip = layers.last().expect("non-empty");
        (tip.num_packs + tip.num_packs_in_base) as usize
    };
    let mut m = MidxChain {
        layers,
        pack_dir,
        pack_label,
        packs: (0..total_packs).map(|_| None).collect(),
    };
    let mut error = false;
    let mut report = |line: String| {
        error = true;
        eprintln!("{line}");
    };

    // `midx_checksum_valid()`: `hashfile_checksum_valid()` over the tip's file.
    {
        let data = &m.tip().data;
        let rawsz = hash.len_in_bytes();
        let mut hasher = gix::hash::hasher(hash);
        hasher.update(&data[..data.len() - rawsz]);
        let valid = hasher.try_finalize().is_ok_and(|sum| sum.as_bytes() == &data[data.len() - rawsz..]);
        if !valid {
            report("incorrect checksum".into());
        }
    }

    let mut meter = crate::progress::Meter::delayed("Looking for referenced packfiles", total_packs, progress)?;
    for i in 0..total_packs {
        if m.prepare_pack(i as u32)? {
            report(format!("failed to load pack in position {i}"));
        }
        meter.set(i + 1);
    }
    meter.stop("done");

    let num_objects = m.tip().num_objects as usize;
    let in_base = m.tip().num_objects_in_base as usize;
    if num_objects == 0 {
        report("the midx contains no oid".into());
        return Ok(ExitCode::from(1));
    }

    let mut meter = SparseMeter::new("Verifying OID order in multi-pack-index", num_objects - 1, progress);
    // `for (curr = m; curr; curr = curr->base_midx)` re-checks the tip once per layer: the
    // body never reads `curr`.
    for _ in 0..m.layers.len() {
        for i in 0..num_objects - 1 {
            let oid1 = m.oid((in_base + i) as u32)?;
            let oid2 = m.oid((in_base + i + 1) as u32)?;
            if oid1 >= oid2 {
                report(format!("oid lookup out of order: oid[{i}] = {oid1} >= {oid2} = oid[{}]", i + 1));
            }
            meter.display_sparse(i + 1);
        }
    }
    meter.stop();

    // Every object's pack-int-id, the tip's grouped by pack with libc's `qsort()` and
    // `compare_pair_pos_vs_id()` (midx.c:899-912), whose `b - a` on two `uint32_t` is
    // returned as an `int`.
    #[repr(C)]
    struct Pair {
        pos: u32,
        pack_int_id: u32,
    }
    extern "C" fn compare_pair_pos_vs_id(a: *const libc::c_void, b: *const libc::c_void) -> libc::c_int {
        // SAFETY: `qsort()` hands two elements of the `Pair` slice it was given.
        let (a, b) = unsafe { (&*a.cast::<Pair>(), &*b.cast::<Pair>()) };
        b.pack_int_id.wrapping_sub(a.pack_int_id) as libc::c_int
    }
    let mut pairs: Vec<Pair> = Vec::with_capacity(num_objects + in_base);
    for i in 0..num_objects + in_base {
        pairs.push(Pair { pos: i as u32, pack_int_id: m.pack_int_id(i as u32)? });
    }
    let mut meter = SparseMeter::new("Sorting objects by packfile", num_objects, progress);
    meter.display(0);
    if num_objects > 1 {
        // SAFETY: the first `num_objects` elements of `pairs` are live, initialised `Pair`s,
        // and the comparator only reads two of them.
        unsafe {
            libc::qsort(
                pairs.as_mut_ptr().cast::<libc::c_void>(),
                num_objects,
                std::mem::size_of::<Pair>(),
                Some(compare_pair_pos_vs_id),
            );
        }
    }
    meter.stop();

    let mut meter = SparseMeter::new("Verifying object offsets", num_objects, progress);
    for i in 0..num_objects + in_base {
        // Leaving a pack closes its descriptor and its index, so a later object of the
        // same pack opens and checks both again.
        if i > 0 && pairs[i - 1].pack_int_id != pairs[i].pack_int_id {
            if let Some(p) = m.pack(pairs[i - 1].pack_int_id) {
                p.open = false;
                p.idx = None;
            }
        }
        let oid = m.oid(pairs[i].pos)?;
        // `midx_fill_entry()` (midx.c:592-631).
        let hit = match m.bsearch(&oid) {
            None => None,
            Some(pos) => {
                let pack_int_id = m.pack_int_id(pos)?;
                if m.prepare_pack(pack_int_id)? {
                    None
                } else {
                    let valid = m.pack(pack_int_id).expect("prepared").is_valid(hash);
                    match valid {
                        true => Some((pack_int_id, m.offset(pos)?)),
                        false => None,
                    }
                }
            }
        };
        let Some((pack_int_id, m_offset)) = hit else {
            report(format!("failed to load pack entry for oid[{}] = {oid}", pairs[i].pos));
            continue;
        };
        let p = m.pack(pack_int_id).expect("prepared");
        if !p.open_index(hash) {
            let name = p.name.clone();
            report(format!("failed to load pack-index for packfile {name}"));
            break;
        }
        // `find_pack_entry_one()`: 0 when the index does not hold the object.
        let idx = p.idx.as_ref().expect("opened above");
        let p_offset = idx.lookup(oid).map_or(0, |entry| idx.pack_offset_at_index(entry));
        if m_offset != p_offset {
            report(format!(
                "incorrect object offset for oid[{}] = {oid}: {m_offset:x} != {p_offset:x}",
                pairs[i].pos
            ));
        }
        meter.display_sparse(i + 1);
    }
    meter.stop();

    Ok(ExitCode::from(u8::from(error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two shared option lines and the trailing blank line are what git's
    /// `usage_with_options()` appends to every block; an edit that drops either
    /// would go unnoticed until a differential run.
    #[test]
    fn usage_blocks_share_the_common_option_lines() {
        const COMMON: &str = "\
    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting
";
        for block in [
            USAGE,
            WRITE_USAGE,
            VERIFY_USAGE,
            EXPIRE_USAGE,
            REPACK_USAGE,
            COMPACT_USAGE,
        ] {
            assert!(block.contains(COMMON), "block missing common options:\n{block}");
            assert!(block.ends_with("\n\n"), "block must end with a blank line:\n{block}");
        }
    }

    /// Byte lengths measured from stock git 2.55 with
    /// `git multi-pack-index [<sub>] -h | wc -c`. A drift here means the usage
    /// text was edited and no longer reproduces git's stdout.
    #[test]
    fn usage_blocks_match_git_byte_lengths() {
        assert_eq!(USAGE.len(), 730);
        assert_eq!(WRITE_USAGE.len(), 988);
        assert_eq!(VERIFY_USAGE.len(), 225);
        assert_eq!(EXPIRE_USAGE.len(), 225);
        assert_eq!(REPACK_USAGE.len(), 366);
        assert_eq!(COMPACT_USAGE.len(), 622);
    }

    /// `compact`'s option list is its own: git lists `base` before `bitmap`
    /// there and omits the three `write`-only options entirely. Copying the
    /// `write` block over it would still pass the common-options check above.
    #[test]
    fn compact_usage_lists_its_own_options_in_gits_order() {
        let base = COMPACT_USAGE.find("--[no-]base").expect("base option listed");
        let bitmap = COMPACT_USAGE.find("--[no-]bitmap ").expect("bitmap option listed");
        assert!(base < bitmap, "compact lists base before bitmap");
        for absent in ["--[no-]stdin-packs", "--[no-]preferred-pack", "--[no-]refs-snapshot"] {
            assert!(
                !COMPACT_USAGE.contains(absent),
                "compact must not list {absent}"
            );
        }
        assert!(COMPACT_USAGE.contains("<from> <to>"), "compact takes two endpoints");
    }

    /// `--batch-size` is git's `OPT_MAGNITUDE`; every arm here is the verbatim
    /// classification stock git 2.55 gives (`git multi-pack-index repack
    /// --batch-size=<v>`), so a regression in the base-0 parse, the suffix set or
    /// the `unsigned long` bound would surface as a message/exit-code diff.
    #[test]
    fn batch_size_matches_opt_magnitude() {
        // The value each spelling parses to, which `repack` now passes on to
        // `fill_included_packs_batch()` as its size budget: base 0 means a
        // leading `0` is octal and `0x` is hex, and `k`/`m`/`g` are binary.
        let ok: [(&str, u64); 13] = [
            ("0", 0),
            ("1", 1),
            ("010", 8),
            ("0x10", 16),
            ("0X1F", 31),
            ("+1", 1),
            (" 1", 1),
            ("  10", 10),
            ("1k", 1024),
            ("1K", 1024),
            ("9g", 9 * 1024 * 1024 * 1024),
            ("9G", 9 * 1024 * 1024 * 1024),
            ("18446744073709551615", u64::MAX),
        ];
        for (v, want) in ok {
            match classify_magnitude(v) {
                MagValue::Ok(got) => assert_eq!(got, want, "value for {v:?}"),
                _ => panic!("expected Ok for {v:?}"),
            }
            assert_eq!(batch_size_error(v), None, "{v:?} should be accepted");
        }
        assert!(matches!(classify_magnitude(""), MagValue::Empty));
        assert_eq!(
            batch_size_error("").as_deref(),
            Some("option `batch-size' expects a numerical value")
        );
        for v in ["abc", "-1", "-0", "1.5", ".5", "1kb", "1g1", "7 ", "0o17", "0b101"] {
            assert!(matches!(classify_magnitude(v), MagValue::Invalid), "expected Invalid for {v:?}");
            assert_eq!(
                batch_size_error(v).as_deref(),
                Some("option `batch-size' expects a non-negative integer value with an optional k/m/g suffix"),
                "{v:?}"
            );
        }
        for v in ["18446744073709551616", "20000000000000000000", "0xffffffffffffffffff"] {
            assert!(matches!(classify_magnitude(v), MagValue::Range), "expected Range for {v:?}");
            assert_eq!(
                batch_size_error(v),
                Some(format!("value {v} for option `batch-size' not in range [0,-1]"))
            );
        }
    }

    /// A flat MIDX is a one-layer chain for `compact`'s purposes, so an object
    /// store with neither a chain file nor a MIDX offers no endpoints at all —
    /// which is what turns `compact a b` into `could not find MIDX: a`.
    #[test]
    fn no_midx_means_no_compaction_endpoints() {
        let dir = std::env::temp_dir().join(format!("zvcs-midx-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch dir");
        assert!(midx_chain_layers(&dir).is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    /// `midx_pack_order()` without a preferred pack: every entry carries the
    /// demotion bit, so the order is `(pack, offset)` and nothing else — and
    /// each pack's `BTMP` row names where its first object landed and how many
    /// it contributed.
    #[test]
    fn midx_pack_order_sorts_by_pack_then_offset() {
        // Deliberately out of order, and with a *lower* offset in the later
        // pack, so an implementation that sorted on offset alone would differ.
        let placement = [(1u32, 5u64), (0, 90), (1, 1), (0, 20)];
        let (order, per_pack) = multi_index::write::pack_order(&placement, None, 2);
        assert_eq!(order, vec![3, 1, 2, 0]);
        assert_eq!(per_pack, vec![(0, 2), (2, 2)]);
    }

    /// The preferred pack keeps its small key and therefore sorts ahead of every
    /// other pack, whatever its own index is. This is the half that decides both
    /// the `RIDX` chunk and which object a multi-pack `.bitmap` bit means, and
    /// getting it wrong produces a file that decodes without complaint and
    /// answers every question about the wrong objects.
    #[test]
    fn midx_pack_order_puts_the_preferred_pack_first() {
        let placement = [(0u32, 10u64), (1, 10), (0, 20), (1, 20)];
        let (order, per_pack) = multi_index::write::pack_order(&placement, Some(1), 2);
        assert_eq!(order, vec![1, 3, 0, 2]);
        assert_eq!(per_pack, vec![(2, 2), (0, 2)]);
    }

    /// "if (pack->bitmap_pos == BITMAP_POS_UNKNOWN) pack->bitmap_pos = 0;" — a
    /// pack that contributed nothing still gets a `BTMP` row, and it names
    /// position zero rather than the sentinel.
    #[test]
    fn midx_pack_order_gives_an_empty_pack_a_row_of_its_own() {
        let placement = [(0u32, 10u64)];
        let (order, per_pack) = multi_index::write::pack_order(&placement, None, 3);
        assert_eq!(order, vec![0]);
        assert_eq!(per_pack, vec![(0, 1), (0, 0), (0, 0)]);
    }
}
