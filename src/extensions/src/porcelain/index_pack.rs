//! `git index-pack` — build a `.idx` (and, by default, a `.rev`) for a pack.
//!
//! Covered, byte-for-byte against stock git on stdout and on the files left
//! behind:
//!
//!   * `git index-pack [-v] [-o <index-file>] [--keep[=<msg>]] [--[no-]rev-index]
//!     <pack-file>` — indexes a `.pack` already on disk, writes `<pack>.idx` (or
//!     the `-o` path), writes the matching `.rev` unless `--no-rev-index` /
//!     `pack.writeReverseIndex=false`, drops a `<pack>.keep` under `--keep`, and
//!     prints the pack hash plus `\n`.
//!   * `--promisor[=<msg>]` — `write_special_file("promisor", …)`
//!     (builtin/index-pack.c:1558-1589, called from `final()` at :1629-1631):
//!     a `<pack>.promisor` holding `<msg>\n`, or empty for the bare flag. Unlike
//!     `.keep` it never changes the word `--stdin` prints. `git bundle unbundle`
//!     is the caller that needs it: a filtered bundle installs its pack as a
//!     promisor pack with `--promisor=from-bundle` (bundle.c:632-634).
//!   * `git index-pack --stdin [--fix-thin] [--keep[=<msg>]] [--[no-]rev-index]
//!     [--max-input-size=<n>] [<pack-file>]` — streams the pack from stdin into
//!     `objects/pack/pack-<hash>.{pack,idx,rev}` (or into `<pack-file>` when one
//!     is named, opened `O_CREAT|O_EXCL`, with the index derived from it or from
//!     `-o`) and prints `pack\t<hash>\n`, or `keep\t<hash>\n` when a `.keep` was
//!     created. `--fix-thin` completes a thin pack by resolving its REF_DELTA
//!     bases against the object database; `--max-input-size=<n>` bounds the
//!     bytes read from stdin, dying with git's `pack exceeds maximum allowed
//!     size (<n>)` when exceeded.
//!   * `git index-pack --verify <pack-file>` — checks an existing `.idx`
//!     against its pack and exits 0 with no output when they agree. A missing
//!     `.pack` is `Cannot open existing pack file '<idx>'` and a missing or
//!     unreadable `.idx` is `Cannot open existing pack idx file for '<idx>'`,
//!     both naming the *index* path, as `read_idx_option()` does.
//!   * `--threads=<n>` (`0` = auto), `--object-format=<sha1|sha256>`, and `-h`
//!     (usage on stdout, exit 0). Without the flag the hash comes from the
//!     surrounding repository, and outside one it is git's compiled-in `sha1`.
//!
//! Argument handling mirrors `cmd_index_pack()`'s hand-rolled loop rather than
//! `parse_options()`, because the two disagree in ways the harness sees: only
//! `-o <file>`, `--threads=<n>`, `--progress-title <t>` and `--index-version=<v>`
//! spellings are accepted (`-o<file>`, `--threads <n>`, `--progress-title=<t>`
//! and `--index-version <v>` are usage errors), `--verbose` and `--` are *not*
//! recognised at all, and a repeated `-o` or `--progress-title` or a second
//! `<pack-file>` is a usage error. Anything unrecognised prints the usage block on stderr and exits 129.
//!
//! The post-parse checks run in git's order, which is load-bearing: a command
//! naming both an unported flag and a bad path must fail the way git does, on
//! the path, not on the flag. That order is
//!
//!   1. no `<pack-file>` and no `--stdin`            → usage, exit 129
//!   2. `--fix-thin` without `--stdin`               → fatal, exit 128
//!   3. `--promisor` together with a `<pack-file>`   → fatal, exit 128
//!   4. `--stdin` outside a repository               → fatal, exit 128
//!   5. `--stdin` together with `--object-format`    → fatal, exit 128
//!   6. `<pack-file>` not ending in `.pack` (only when the index name has to
//!      be derived from it, i.e. no `-o`)            → fatal, exit 128
//!   7. `--verify`: the `.idx`/`.pack` pair is unreadable → fatal, exit 128
//!   8. the `<pack-file>` cannot be opened           → fatal, exit 128
//!   9. `parse_pack_header()`: fewer than twelve bytes of input is
//!      `fatal: early EOF`, a wrong magic is `fatal: pack signature mismatch`,
//!      and a version other than 2 or 3 is
//!      `fatal: pack version <n> unsupported` → exit 128
//!
//! Only once every one of those has passed is an unported flag rejected, so
//! `--pack_header=2,1 does-not-exist.pack` reports the missing pack exactly as
//! git does instead of complaining about the flag.
//!
//! Everything past option parsing is a `die()` in git, so the only exit 1 is
//! `--check-self-contained-and-connected`'s deliberate one (see
//! [`self_contained_exit`]); a failure the checks above did not name still
//! becomes a `fatal:` line and exit 128. `--stdin` without a `<pack-file>` also leaves the same
//! `objects/pack/tmp_pack_XXXXXX` behind that git's `open_pack_file(NULL)` does
//! — created before the header is parsed, renamed into place on success, and
//! deliberately not cleaned up when the command dies.
//!
//! File modes match git: `.pack`/`.idx`/`.rev` are left `0444`, a `.keep` is
//! `0600` and holds `<msg>\n` (empty for a bare `--keep`); one that already
//! exists is left as it is (`O_EXCL`), and `--stdin` then prints `pack`. The `.rev` payload
//! is written here directly against `gitformat-pack(5)` — RIDX magic, version
//! 1, the hash function id (1 for SHA-1, 2 for SHA-256), one 4-byte index
//! position per object sorted by pack offset, the pack checksum, then a digest
//! of all of the above in that same algorithm — because the vendored `gix-pack`
//! has no reverse-index writer.
//!
//! Thin-pack completion (`--fix-thin`) follows `conclude_pack()` and
//! `fix_unresolved_deltas()` (builtin/index-pack.c:1370-1541): the pack is
//! stored as it arrives, its REF_DELTAs are resolved against the pack itself
//! first, and only the bases still missing are read from the object database
//! and appended at the end, in the position order of the deltas that need
//! them, before the header count and trailer are rewritten. A base the pack
//! already carries, even as a delta, is never stored twice, and the completed
//! pack is the one stock git writes.
//!
//! `--index-version=<v>[,<off32-limit>]` selects the index layout and
//! `--strict` refuses an object stored twice, both as `write_idx_file()` does:
//! see [`write_idx_options`].
//!
//! `--strict`, `--fsck-objects` and `--check-self-contained-and-connected` are
//! covered: see [`fsck_pack`]. git splits them across two flags
//! (builtin/index-pack.c:1935-1944) — `do_fsck_object` runs `fsck_object()` over
//! every object the pack holds and `fsck_finish()`'s
//! `.gitmodules`/`.gitattributes` lint at the end, while `strict` runs
//! `parse_object_buffer()`'s gate plus `fsck_walk()`/`check_objects()`'s link and
//! type checks. `--strict` raises both, `--fsck-objects` only the first and
//! `--check-self-contained-and-connected` only the second, answering exit 1 when
//! `check_objects()` had to read a linked object out of the object database
//! instead of the pack. The checks reuse the `fsck_object()` port in
//! [`super::fsck`] and run before the index is renamed into place, so a pack that
//! fails them leaves no artifact behind.
//!
//! Not covered, each rejected with a precise message rather than a plausible
//! wrong answer: the `<msg-id>=<severity>` list form of `--strict=` /
//! `--fsck-objects=` (its grammar is validated, but the severities it asks for
//! are not applied — the checks run at git's defaults),
//! `--pack_header`,
//! `--verify` combined with `--stdin`, and a `<pack-file>` on disk (or a self-contained pack read
//! from stdin without `--fix-thin`) holding REF_DELTA entries — which stock git
//! resolves in-pack — since `gix_pack::index::write_data_iter_to_stream` refuses
//! ref-deltas outright and the odb lookup would duplicate an in-pack base rather
//! than reference it. Packs written by `git pack-objects` use OFS_DELTA unless
//! `--no-delta-base-offset` was passed.
//!
//! The fsck message-type list in `--strict=<id>=<severity>...` and
//! `--fsck-objects=<id>=<severity>...` IS validated at parse time by
//! `validate_fsck_msg_types`, mirroring git's `fsck_set_msg_types()`: a
//! malformed value dies (exit 128) with git's exact wording — `Missing '=':
//! '<tok>'`, `Unhandled message id: <id>`, `Unknown fsck message type:
//! '<sev>'`, or `Cannot demote <id> to <sev>` — before any positional check.
//! Only a *well-formed* value reaches the later rejection of the severity list
//! itself.
//!
//! `-v` draws git's `Receiving objects` (`--stdin`) or `Indexing objects`
//! meter, or the `--progress-title` one, then `Resolving deltas`, through the
//! same meters the fetch path uses. One narrower gap is documented rather than
//! papered over: a `--verify` that finds real corruption reports the `gix`
//! error rather than git's diagnostic text.

use anyhow::{bail, Result};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::hash::{Kind, ObjectId};
use gix::odb::pack;

/// Stock git's `index-pack` usage line, byte-for-byte (228 bytes including the
/// trailing newline). Printed on `-h` (stdout) and for a usage error (stderr).
const USAGE: &str = "usage: git index-pack [-v] [-o <index-file>] [--keep | --keep=<msg>] [--[no-]rev-index] [--verify] [--strict[=<msg-id>=<severity>...]] [--fsck-objects[=<msg-id>=<severity>...]] (<pack-file> | --stdin [--fix-thin] [<pack-file>])\n";

/// git's `pack_idx_option.off32_limit` default (pack-write.c:17-23); any other
/// `,<limit>` given to `--index-version` changes the index layout, see
/// [`write_idx_options`].
const DEFAULT_OFF32_LIMIT: u64 = 0x7fff_ffff;

/// Parsed command line for a single `index-pack` invocation.
///
/// Every flag stock git recognises has a field here, including the ones this
/// port cannot honour, so that parsing never fails early on a flag git would
/// have accepted before reporting a different problem.
struct Opts {
    stdin: bool,                  // --stdin: read the pack from standard input
    fix_thin: bool,               // --fix-thin
    verify: bool,                 // --verify
    /// `--verify-stat` (`Some(false)`) and `--verify-stat-only` (`Some(true)`):
    /// git's `show_stat` and `stat_only`.
    show_stat: Option<bool>,
    keep: Option<Option<String>>, // --keep / --keep=<msg>
    index_out: Option<PathBuf>,   // -o <index-file>
    rev_index: Option<bool>,      // --rev-index / --no-rev-index (None = config)
    threads: Option<usize>,       // --threads=<n>, None = all logical cores
    strict: bool,                 // --strict / --strict=<msg-id>=<severity>...
    fsck_objects: bool,           // --fsck-objects[=...]
    msg_types: Option<String>,    // the `<msg-id>=<severity>...` list, if one was given
    self_contained: bool,         // --check-self-contained-and-connected
    /// `--promisor[=<msg>]`: `None` when the flag was not given, otherwise the
    /// message for the `.promisor` file. `skip_to_optional_arg()` defaults the
    /// value to the empty string, which `write_special_file()` writes as an
    /// empty file (index-pack.c:1472-1475).
    promisor: Option<String>,
    index_version: Option<(u64, Option<u64>)>, // --index-version=<v>[,<limit>]
    max_input_size: Option<u64>,  // --max-input-size=<n> (None or 0 = no bound)
    object_format: Option<String>, // --object-format=<algo>
    pack_header: bool,            // --pack_header=<v>,<n> (internal fetch path)
    pack: Option<PathBuf>,        // the positional <pack-file>
    verbose: bool,                // -v
    progress_title: Option<String>, // --progress-title <title>
}

impl Opts {
    /// The meters `-v` draws (builtin/index-pack.c:1258-1263, :1340-1343), or
    /// none. `progress_title` names the first one; otherwise it is `Receiving
    /// objects` for `--stdin` and `Indexing objects` for a named pack.
    ///
    /// Only `--stdin` reports throughput, and only for the bytes read after the
    /// meter starts: the header's `fill()` has already taken one buffer, which
    /// from a regular file is the whole `DEFAULT_IO_BUFFER_SIZE` (128 KiB) and
    /// from a pipe what the pipe held (64 KiB).
    fn meters(&self) -> Box<dyn prodash::DynNestedProgress> {
        if !self.verbose {
            return Box::new(gix::progress::Discard);
        }
        let title: &'static str = match &self.progress_title {
            // One title per process, for the life of the process.
            Some(title) => Box::leak(title.clone().into_boxed_str()),
            None if self.stdin => "Receiving objects",
            None => "Indexing objects",
        };
        let first_read = match self.stdin {
            false => u64::MAX,
            true => {
                use std::os::fd::AsRawFd;
                let fd = io::stdin().as_raw_fd();
                let file = std::mem::ManuallyDrop::new(unsafe {
                    <fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd)
                });
                match file.metadata().map(|m| m.is_file()) {
                    Ok(true) => 128 * 1024,
                    _ => 64 * 1024,
                }
            }
        };
        Box::new(super::fetch_progress::Meters::index_pack(title, first_read))
    }


    fn new() -> Self {
        Opts {
            stdin: false,
            fix_thin: false,
            verify: false,
            show_stat: None,
            keep: None,
            index_out: None,
            rev_index: None,
            threads: None,
            strict: false,
            fsck_objects: false,
            msg_types: None,
            self_contained: false,
            promisor: None,
            index_version: None,
            max_input_size: None,
            object_format: None,
            pack_header: false,
            pack: None,
            verbose: false,
            progress_title: None,
        }
    }

    /// The keys `git_index_pack_config()` (builtin/index-pack.c:1665-1698) acts on by itself;
    /// `pack.writeReverseIndex` is [`want_rev_index`]'s. `Err` is the text it dies with.
    fn read_config(&mut self, repo: Option<&gix::Repository>) -> Result<(), String> {
        if let Some(version) = crate::config::config_int_gently(repo, "pack.indexversion")? {
            let version = version as u32;
            if version > 2 {
                return Err(format!("bad pack.indexVersion={version}"));
            }
            self.index_version = Some((u64::from(version), None));
        }
        if let Some(threads) = crate::config::config_int_gently(repo, "pack.threads")? {
            self.threads = match usize::try_from(threads) {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(_) => return Err(format!("invalid number of threads specified ({threads})")),
            };
        }
        Ok(())
    }

    /// git's `strict` (builtin/index-pack.c:137), which gates `fsck_walk()` and
    /// `check_objects()`. `--strict` raises it, and so does
    /// `--check-self-contained-and-connected` — on its own, without
    /// `do_fsck_object` (builtin/index-pack.c:1935-1941).
    fn strict(&self) -> bool {
        self.strict || self.self_contained
    }

    /// git's `do_fsck_object` (builtin/index-pack.c:138), which gates
    /// `fsck_object()` in `sha1_object()` and `fsck_finish()` at the end.
    /// `--strict` and `--fsck-objects` raise it;
    /// `--check-self-contained-and-connected` does not.
    fn do_fsck_object(&self) -> bool {
        self.strict || self.fsck_objects
    }

    /// The hash algorithm every object id in this pack is spelled in, resolved
    /// the way git's `cmd_index_pack()` resolves `the_hash_algo`: an explicit
    /// `--object-format` wins, otherwise the surrounding repository's format,
    /// and outside a repository git falls back to the compiled-in `sha1`
    /// (`index-pack --object-format` exists precisely because there is no
    /// repository to ask in that case).
    fn object_hash(&self) -> Kind {
        if let Some(fmt) = self.object_format.as_deref() {
            if let Ok(kind) = fmt.parse::<Kind>() {
                return kind;
            }
        }
        crate::setup::discover()
            .map(|repo| repo.object_hash())
            .unwrap_or(Kind::Sha1)
    }
}

pub fn index_pack(args: &[String]) -> Result<ExitCode> {
    // `cmd_index_pack()` (builtin/index-pack.c): `fetch_if_missing = 0;`. A pack is
    // resolved against what is on disk; a delta base that is genuinely absent is
    // the caller's problem to report, not a reason to go to the network.
    gix::odb::store::set_fetch_if_missing(false);
    // `show_usage_if_asked(argc, argv, index_pack_usage)` (builtin/index-pack.c:1909):
    // a LONE `-h` on stdout at exit 0, before any of the scan below.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }

    let mut opts = Opts::new();
    // `repo_config(the_repository, git_index_pack_config, &opts)` (builtin/index-pack.c:1923) runs
    // ahead of the options, which override what it read.
    let repo = crate::setup::discover().ok();
    if let Err(message) = opts.read_config(repo.as_ref()) {
        return Ok(fatal(message));
    }

    // git's own loop: anything starting with '-' is a flag (so a bare "-" and
    // "--" are both usage errors), anything else is the single pack name.
    //
    // `args` holds only the arguments; `dispatch::run` takes the `index-pack`
    // verb as a separate parameter and never passes it through here, so the
    // scan starts at 0. Starting at 1 silently dropped the first argument,
    // which turned every `index-pack <pack-file>` into a "no pack name" usage
    // error instead of the fatal git reports for the path.
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();

        if !a.starts_with('-') {
            if opts.pack.is_some() {
                return Ok(usage_error());
            }
            opts.pack = Some(PathBuf::from(a));
            i += 1;
            continue;
        }

        match a {
            "-v" => opts.verbose = true,
            "--stdin" => opts.stdin = true,
            "--fix-thin" => opts.fix_thin = true,
            "--verify" => opts.verify = true,
            // `show_stat`, and `stat_only` too (builtin/index-pack.c:1952-1958).
            "--verify-stat" => {
                opts.verify = true;
                opts.show_stat = Some(false);
            }
            "--verify-stat-only" => {
                opts.verify = true;
                opts.show_stat = Some(true);
            }
            "--keep" => opts.keep = Some(None),
            "--rev-index" => opts.rev_index = Some(true),
            "--no-rev-index" => opts.rev_index = Some(false),
            "--promisor" => opts.promisor = Some(String::new()),
            "--strict" => opts.strict = true,
            "--fsck-objects" => opts.fsck_objects = true,
            "--check-self-contained-and-connected" => opts.self_contained = true,
            "-o" => {
                // git: a second -o, or a missing value, is a usage error.
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(usage_error());
                };
                if opts.index_out.is_some() {
                    return Ok(usage_error());
                }
                opts.index_out = Some(PathBuf::from(v));
            }
            "--progress-title" => {
                // `if (progress_title || (i+1) >= argc) usage(index_pack_usage);`
                i += 1;
                let (None, Some(title)) = (&opts.progress_title, args.get(i)) else {
                    return Ok(usage_error());
                };
                opts.progress_title = Some(title.clone());
            }
            _ if a.starts_with("--keep=") => {
                opts.keep = Some(Some(a["--keep=".len()..].to_string()));
            }
            _ if a.starts_with("--promisor=") => {
                opts.promisor = Some(a["--promisor=".len()..].to_string());
            }
            _ if a.starts_with("--strict=") => {
                // git parses the fsck message-type list here, in the argument
                // loop, and dies before any positional check when it is
                // malformed. Reproduce that so a bad `--strict=<v>` reports
                // git's exact fatal rather than the deferred usage block.
                if let Err(code) = validate_fsck_msg_types(&a["--strict=".len()..]) {
                    return Ok(code);
                }
                opts.strict = true;
                opts.msg_types = Some(a["--strict=".len()..].to_string());
            }
            _ if a.starts_with("--fsck-objects=") => {
                if let Err(code) = validate_fsck_msg_types(&a["--fsck-objects=".len()..]) {
                    return Ok(code);
                }
                opts.fsck_objects = true;
                opts.msg_types = Some(a["--fsck-objects=".len()..].to_string());
            }
            _ if a.starts_with("--threads=") => {
                // git validates the number here and answers with usage, not a
                // fatal, when it does not parse.
                let Some(n) = parse_threads(&a["--threads=".len()..]) else {
                    return Ok(usage_error());
                };
                opts.threads = n;
            }
            _ if a.starts_with("--max-input-size=") => {
                // git: `max_input_size = strtoumax(arg, NULL, 10)`; base 10,
                // trailing junk ignored, and 0 leaves the bound disabled.
                let (n, _) = strtoul(&a["--max-input-size=".len()..], 10);
                opts.max_input_size = (n != 0).then_some(n);
            }
            _ if a.starts_with("--pack_header=") => opts.pack_header = true,
            _ if a.starts_with("--object-format=") => {
                let fmt = &a["--object-format=".len()..];
                // git resolves the name immediately and dies on an unknown one.
                if fmt != "sha1" && fmt != "sha256" {
                    return Ok(fatal(format!("unknown hash algorithm '{fmt}'")));
                }
                opts.object_format = Some(fmt.to_string());
            }
            _ if a.starts_with("--index-version=") => {
                let Some(parsed) = parse_index_version(&a["--index-version=".len()..]) else {
                    return Ok(fatal(format!("bad {a}")));
                };
                // An absent limit leaves `off32_limit` as it was.
                opts.index_version = Some(parsed);
            }
            // Genuinely unknown: git answers with the usage block and 129.
            _ => return Ok(usage_error()),
        }
        i += 1;
    }

    // --- git's post-parse checks, in git's order. ---

    if opts.pack.is_none() && !opts.stdin {
        return Ok(usage_error());
    }
    if opts.fix_thin && !opts.stdin {
        return Ok(fatal("the option '--fix-thin' requires '--stdin'"));
    }
    if opts.promisor.is_some() && opts.pack.is_some() {
        return Ok(fatal("--promisor cannot be used with a pack name"));
    }
    if opts.stdin {
        if crate::setup::discover().is_err() {
            return Ok(fatal("--stdin requires a git repository"));
        }
        if opts.object_format.is_some() {
            return Ok(fatal(
                "options '--object-format' and '--stdin' cannot be used together",
            ));
        }
    }

    // The index name is derived from the pack name only when -o was not given;
    // that is the sole reason the `.pack` suffix is ever mandatory.
    let index_name = match (&opts.index_out, &opts.pack) {
        (Some(p), _) => Some(p.clone()),
        (None, Some(pack)) => {
            let name = pack.to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".pack") else {
                return Ok(fatal(format!(
                    "packfile name '{name}' does not end with '.pack'"
                )));
            };
            Some(PathBuf::from(format!("{stem}.idx")))
        }
        (None, None) => None,
    };

    if opts.verify {
        let Some(index_name) = index_name else {
            return Ok(fatal("--verify with no packfile name given"));
        };
        if opts.stdin {
            // git reads the pack from stdin and compares against the existing
            // index; the two `Cannot open existing pack ...` spellings it uses
            // there are not reproduced, so refuse rather than guess.
            anyhow::bail!("unsupported: `--verify --stdin` (only verifying a pack already on disk is ported)");
        }
        return Ok(die_on_error(verify_existing(&opts, &index_name)));
    }

    if opts.stdin {
        reject_unported(&opts)?;
        return Ok(die_on_error(index_from_stdin(
            &opts,
            opts.pack.as_deref(),
            index_name.as_deref(),
        )));
    }

    let pack_path = opts.pack.clone().expect("checked above");
    let index_name = index_name.expect("a pack name always yields an index name");
    Ok(die_on_error(index_pack_file(&opts, &pack_path, &index_name)))
}

/// Every way `index-pack` can fail past option parsing is a `die()` in git, so
/// none of them may surface as the dispatcher's exit 1. Whatever the pack
/// machinery could not do becomes git's exit 128 with a `fatal:` line; the
/// wording of the cases git names explicitly is produced ahead of this, by
/// [`parse_pack_header`] and the callers' own checks.
fn die_on_error(outcome: Result<ExitCode>) -> ExitCode {
    match outcome {
        Ok(code) => code,
        Err(e) => fatal(git_wording(&e).unwrap_or_else(|| format!("{e:#}"))),
    }
}

/// Give the two pack-stream failures git names the wording git names them with.
///
/// ```c
/// ssize_t ret = xread(input_fd, ...);
/// if (ret <= 0) {
///         if (!ret)
///                 die(_("early EOF"));
///         die_errno(_("read error on input"));
/// }
/// ```
///
/// (builtin/index-pack.c:325-331, in `fill()`.) A pack that stops mid-entry is a short read to
/// git, which is `early EOF` — gitoxide reaches the same end as an `UnexpectedEof` while
/// streaming. The trailer check is the other one git spells out:
///
/// ```c
/// if (!hasheq(fill(the_hash_algo->rawsz), hash, the_repository->hash_algo))
///         die(_("pack is corrupted (SHA1 mismatch)"));
/// ```
///
/// (builtin/index-pack.c:1297-1298, in `parse_pack_objects()`.) git never prints the two hashes,
/// so neither does this. Anything else keeps gitoxide's own text, which says more than an
/// invented `fatal:` line that only looks like git's.
fn git_wording(e: &anyhow::Error) -> Option<String> {
    let stream = e
        .chain()
        .find_map(|cause| cause.downcast_ref::<pack::data::input::Error>())?;
    match stream {
        pack::data::input::Error::Io(gix::hash::io::Error::Io(io))
            if io.kind() == io::ErrorKind::UnexpectedEof =>
        {
            Some("early EOF".into())
        }
        pack::data::input::Error::Verify(_) => Some("pack is corrupted (SHA1 mismatch)".into()),
        _ => None,
    }
}

/// A `BufRead` that notices when the pack decoder reads past the end of its
/// input.
///
/// `gix-pack` answers both a truncated entry and a zlib stream that ended short
/// of its declared size with `input::Error::IncompletePack`, but git tells them
/// apart: the first runs `fill()` dry and dies `early EOF`
/// (builtin/index-pack.c:325-331, builtin/unpack-objects.c:78-84), the second
/// is an inflate failure. Only the first asks for bytes that are not there, so
/// `saw_eof` is what distinguishes them.
pub(super) struct EofWatch<'a, R> {
    pub inner: R,
    pub saw_eof: &'a std::cell::Cell<bool>,
}

impl<R: io::BufRead> Read for EofWatch<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = io::BufRead::fill_buf(self)?;
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        io::BufRead::consume(self, n);
        Ok(n)
    }
}

impl<R: io::BufRead> io::BufRead for EofWatch<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let available = self.inner.fill_buf()?;
        if available.is_empty() {
            self.saw_eof.set(true);
        }
        Ok(available)
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt);
    }
}

/// The bytes of the input the pack parser has used, git's `consumed_bytes` (builtin/index-pack.c:340-345):
/// what `use()` has taken, as against what `fill()` has merely read into the buffer.
struct Consumed<'a, R> {
    inner: R,
    count: &'a std::cell::Cell<u64>,
}

impl<R: io::BufRead> Read for Consumed<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = io::BufRead::fill_buf(self)?;
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        io::BufRead::consume(self, n);
        Ok(n)
    }
}

impl<R: io::BufRead> io::BufRead for Consumed<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.count.set(self.count.get() + amt as u64);
        self.inner.consume(amt);
    }
}

/// What `index-pack --stdin` handed the vendored pack writer: how many bytes, and the most
/// recent of them. The writer reads ahead through a buffer of its own, so whatever followed
/// the trailer in the last read it made is in `recent`, and `final()`'s copy of the rest of
/// the input buffer to stdout takes it from there.
#[derive(Default)]
struct Taken {
    count: u64,
    recent: std::collections::VecDeque<u8>,
}

/// How much of [`Taken::recent`] is kept: more than one read-ahead of the writer's buffer.
const RECENTLY_TAKEN: usize = 256 * 1024;

impl Taken {
    fn record(&mut self, bytes: &[u8]) {
        self.count += bytes.len() as u64;
        self.recent.extend(bytes);
        let excess = self.recent.len().saturating_sub(RECENTLY_TAKEN);
        self.recent.drain(..excess);
    }
}

/// A reader that records in [`Taken`] every byte that passes through it.
struct Taking<'a, R> {
    inner: R,
    taken: &'a std::cell::RefCell<Taken>,
}

impl<R: io::BufRead> Read for Taking<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = io::BufRead::fill_buf(self)?;
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        io::BufRead::consume(self, n);
        Ok(n)
    }
}

impl<R: io::BufRead> io::BufRead for Taking<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        if let Ok(available) = self.inner.fill_buf() {
            self.taken.borrow_mut().record(&available[..amt.min(available.len())]);
        }
        self.inner.consume(amt);
    }
}

/// ```c
/// /* If input_fd is a file, we should have reached its end now. */
/// if (fstat(input_fd, &st))
///         die_errno(_("cannot fstat packfile"));
/// if (S_ISREG(st.st_mode) &&
///                 lseek(input_fd, 0, SEEK_CUR) - input_len != st.st_size)
///         die(_("pack has junk at the end"));
/// ```
///
/// (`parse_pack_objects()`, builtin/index-pack.c:1301-1306.) The descriptor's offset less what
/// is still buffered is where it started plus what the parser consumed, so a regular file
/// holding anything after the trailer is refused; a pipe is never checked.
fn junk_at_end(meta: Option<&fs::Metadata>, start: u64, consumed: u64) -> bool {
    meta.is_some_and(|m| m.file_type().is_file() && start + consumed != m.len())
}

/// `early EOF` for a stream error that ran the input dry — see [`EofWatch`].
fn early_eof(e: &anyhow::Error, saw_eof: bool) -> bool {
    saw_eof
        && e.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<pack::data::input::Error>(),
                Some(pack::data::input::Error::IncompletePack { .. })
            )
        })
}

/// `index-pack.c::parse_pack_header`, which runs before a byte of pack body is
/// read: `fill()` dies with `early EOF` when the twelve header bytes are not
/// there at all, and the signature and version are checked in that order.
/// `Some` is the exit code to die with.
fn parse_pack_header(header: &[u8]) -> Option<ExitCode> {
    if header.len() < 12 {
        return Some(fatal("early EOF"));
    }
    if &header[0..4] != b"PACK" {
        return Some(fatal("pack signature mismatch"));
    }
    let version = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    if version != 2 && version != 3 {
        return Some(fatal(format!("pack version {version} unsupported")));
    }
    None
}

/// The six-character tail `mkstemp()` puts on `tmp_pack_XXXXXX`. Uniqueness is
/// all that is asked of it — the name is never parsed, only replaced by a rename
/// or left behind.
///
/// Shared with `porcelain::fast_import`, whose `start_packfile()` opens a
/// temporary under the same name in the same directory.
pub(crate) fn mkstemp_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:03x}{:03x}", std::process::id() & 0xfff, nanos & 0xfff)
}

/// Read the twelve header bytes off `stream` without consuming more, so they can
/// be chained back in front of it. A short read is returned as-is and refused by
/// [`parse_pack_header`], which is what keeps an empty input answering
/// `early EOF` instead of a gitoxide streaming error.
fn peek_pack_header(stream: &mut dyn Read) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 12];
    let mut filled = 0;
    while filled < header.len() {
        match stream.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(header[..filled].to_vec())
}

/// Index a `.pack` already on disk, writing the index beside it (or to `-o`).
///
/// The pack is opened before any unported flag is rejected, because that is the
/// order git fails in: a missing pack outranks a flag this port cannot honour.
fn index_pack_file(opts: &Opts, pack_path: &Path, index_path: &Path) -> Result<ExitCode> {
    let file = match fs::File::open(pack_path) {
        Ok(f) => f,
        Err(e) => {
            return Ok(fatal(format!(
                "could not open '{}' for reading: {}",
                pack_path.display(),
                strerror(&e)
            )));
        }
    };

    // git bounds the pack it reads by `--max-input-size`; on disk the whole file
    // is the input, so its size is the byte count git's `consumed_bytes` reaches.
    if let Some(limit) = opts.max_input_size {
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        if size > limit {
            return Ok(fatal(format!(
                "pack exceeds maximum allowed size ({})",
                humanise(limit)
            )));
        }
    }

    reject_unported(opts)?;

    // `parse_pack_header()` is the first thing git does with the bytes, and its
    // three deaths outrank anything the pack decoder below could report.
    let mut file = io::BufReader::new(file);
    if let Some(code) = parse_pack_header(&peek_pack_header(&mut file)?) {
        return Ok(code);
    }
    drop(file);

    // `unsigned foreign_nr = 1; /* zero is a "good" value, assume bad */`
    // (builtin/index-pack.c:1897). It is only ever recomputed under `strict`,
    // which is exactly when `--check-self-contained-and-connected` reads it.
    let mut foreign_nr = 1u32;
    let hash = write_index_for_pack(opts, pack_path, index_path, &mut foreign_nr)?;

    if want_rev_index(opts) {
        write_rev_index(index_path, &hash, opts.object_hash())?;
    }
    set_read_only(index_path)?;

    // ```c
    // if (keep_msg)
    //         write_special_file("keep", keep_msg, final_pack_name, hash, &report);
    // ```
    //
    // (builtin/index-pack.c:1626-1628, in `final()`.) `final()` runs for the named-pack path too,
    // so `--keep` leaves a `.keep` beside the pack that was indexed; only the `report` word it
    // sets is `--stdin`-only, because the non-stdin arm prints the bare hash.
    if let Some(msg) = &opts.keep {
        if let Err(code) = write_special_file(pack_path, "keep", msg.as_deref()) {
            return Ok(code);
        }
    }
    // ```c
    // if (promisor_msg)
    //         write_special_file("promisor", promisor_msg, final_pack_name,
    //                            hash, NULL);
    // ```
    //
    // (builtin/index-pack.c:1523-1526, in `final()`, right after the `.keep`.)
    // `NULL` for the `report` slot is why a `.promisor` never changes the word
    // `--stdin` prints, where a `.keep` does.
    if let Some(msg) = &opts.promisor {
        if let Err(code) = write_special_file(pack_path, "promisor", Some(msg)) {
            return Ok(code);
        }
    }

    println!("{hash}");
    Ok(self_contained_exit(opts, foreign_nr))
}

/// ```c
/// /*
///  * Let the caller know this pack is not self contained
///  */
/// if (check_self_contained_and_connected && foreign_nr)
///         return 1;
///
/// return 0;
/// ```
///
/// (builtin/index-pack.c:2145-2151.) The last thing `cmd_index_pack()` does, so
/// the `pack\t<hash>` / `keep\t<hash>` / bare hash line has already been printed
/// by the time the status turns non-zero.
fn self_contained_exit(opts: &Opts, foreign_nr: u32) -> ExitCode {
    if opts.self_contained && foreign_nr != 0 {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// `write_special_file(suffix, ...)` (builtin/index-pack.c:1558-1589): the
/// `<pack>.<suffix>` beside `pack_path`, named by `derive_filename(pack_name,
/// "pack", suffix)` and opened through `safe_create_file_with_leading_directories()`
/// (path.c:912-924), i.e. `O_RDWR|O_CREAT|O_EXCL, 0600`.
///
/// An empty message writes an empty file — git only appends the trailing newline
/// when `msg_len > 0`. A file that already exists (`EEXIST`) is left untouched
/// and not reported, so a repeated `--keep=<msg>` keeps the first message and
/// `--stdin` prints `pack`, not `keep`. `Ok(true)` is git's `*report = suffix`;
/// `Err` is the exit code to die with.
fn write_special_file(pack_path: &Path, suffix: &str, msg: Option<&str>) -> Result<bool, ExitCode> {
    let name = pack_path.to_string_lossy();
    let Some(stem) = name.strip_suffix(".pack").filter(|s| !s.is_empty()) else {
        return Err(fatal(format!(
            "packfile name '{name}' does not end with '.pack'"
        )));
    };
    let path = PathBuf::from(format!("{stem}.{suffix}"));
    let open = || {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
    };
    // The "slow path": create the leading directories, then try once more.
    let opened = match open() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            open()
        }
        other => other,
    };
    let mut file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => {
            return Err(fatal(format!(
                "cannot write {suffix} file '{}': {}",
                path.display(),
                strerror(&e)
            )))
        }
    };
    if let Some(m) = msg.filter(|m| !m.is_empty()) {
        if let Err(e) = file.write_all(format!("{m}\n").as_bytes()) {
            return Err(fatal(format!("write error: {}", strerror(&e))));
        }
    }
    Ok(true)
}

/// Index the pack at `pack_path` into `index_path`, returning the pack checksum.
///
/// Shared by the named-pack path and the zero-object `--stdin` path. The index
/// is built in a sibling temporary and renamed into place, so a failure never
/// leaves a half-written index behind — the same `git_mkstemp`/`rename` dance
/// git performs.
fn write_index_for_pack(
    opts: &Opts,
    pack_path: &Path,
    index_path: &Path,
    foreign_nr: &mut u32,
) -> Result<ObjectId> {
    let hash = opts.object_hash();
    let saw_eof = std::cell::Cell::new(false);
    let consumed = std::cell::Cell::new(0u64);
    let pack_file = fs::File::open(pack_path)?;
    let pack_meta = pack_file.metadata().ok();
    let file = EofWatch {
        inner: Consumed { inner: io::BufReader::new(pack_file), count: &consumed },
        saw_eof: &saw_eof,
    };
    let mut entries = pack::data::input::BytesToEntriesIter::new_from_header(
        file,
        pack::data::input::Mode::Verify,
        pack::data::input::EntryDataMode::Crc32,
        hash,
    )?;
    let pack_version = entries.version();
    // The vendored iterator reads the trailer along with the last object, so a pack of no
    // objects leaves it unread where `parse_pack_objects()` still `use()`s it.
    let unread_trailer = if entries.len() == 0 { hash.len_in_bytes() as u64 } else { 0 };

    let tmp = with_suffix(index_path, ".tmp");
    let mut out = io::BufWriter::new(fs::File::create(&tmp)?);
    let mut progress = opts.meters();
    let written = pack::index::write_data_iter_to_stream(
        pack::index::Version::default(),
        || {
            let data = fs::read(pack_path)?;
            Ok((slice_of, data))
        },
        &mut entries,
        opts.threads,
        &mut *progress,
        &mut out,
        &AtomicBool::new(false),
        hash,
        None,
        pack_version,
    );
    // The closing `done` lines are drawn as the meters go.
    drop(progress);
    // git indexes into a `git_mkstemp_mode()` file that is only ever renamed into place, so a
    // pack it cannot read leaves nothing behind; the temporary here has to go the same way.
    let outcome = match written {
        Ok(outcome) => outcome,
        Err(e) => {
            drop(out);
            let _ = fs::remove_file(&tmp);
            let e = anyhow::Error::from(e);
            if early_eof(&e, saw_eof.get()) {
                bail!("early EOF");
            }
            return Err(e);
        }
    };
    out.flush()?;
    drop(out);

    // The trailer check is the last step of `parse_pack_objects()`, ahead of everything that
    // writes; see [`junk_at_end`].
    if junk_at_end(pack_meta.as_ref(), 0, consumed.get() + unread_trailer) {
        let _ = fs::remove_file(&tmp);
        crate::git_fatal!("pack has junk at the end");
    }

    // The fsck passes run against the finished index while it is still the
    // temporary, so a failure leaves the repository exactly as git leaves it:
    // the checks git runs before `write_idx_file()` have already failed by then.
    if opts.strict() || opts.do_fsck_object() {
        if let Err(e) = fsck_pack(
            pack_path,
            &tmp,
            opts.strict(),
            opts.do_fsck_object(),
            hash,
            foreign_nr,
        ) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }

    if let Err(e) = write_idx_options(opts, &tmp, hash) {
        let _ = fs::remove_file(&tmp);
        // `unlink(index_name); fd = xopen(index_name, O_CREAT|O_EXCL|O_WRONLY,
        // 0600);` (pack-write.c:90-92) ran before the die, and nothing had been
        // flushed to it yet.
        let _ = fs::remove_file(index_path);
        let _ = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(index_path);
        return Err(e);
    }

    fs::rename(&tmp, index_path)?;
    Ok(outcome.data_hash)
}

/// What `write_idx_file()` (pack-write.c:57-180) decides about an index on its
/// own: under `WRITE_IDX_STRICT` — `--strict` and
/// `--check-self-contained-and-connected` (builtin/index-pack.c:2058-2059) — an
/// object id stored twice dies as it is written (pack-write.c:131-137), and
/// `--index-version=<v>[,<off32-limit>]` (builtin/index-pack.c:1991-1999)
/// picks the layout, [`super::pack_objects::index_file_with`]. `index_path`
/// holds the plain version 2 index the vendored writer produced, and is
/// rewritten in place when the options ask for another.
fn write_idx_options(opts: &Opts, index_path: &Path, hash: Kind) -> Result<()> {
    // `--verify` adds `WRITE_IDX_STRICT` and takes the layout from the index it
    // checks (builtin/index-pack.c:2053-2057), see [`verify_existing`].
    let strict = opts.strict() || opts.verify;
    let wants_layout = !opts.verify
        && opts
            .index_version
            .is_some_and(|(version, limit)| version != 2 || limit.is_some_and(|l| l != DEFAULT_OFF32_LIMIT));
    if !strict && !wants_layout {
        return Ok(());
    }
    let index = pack::index::File::at(index_path, hash)?;
    if strict {
        let mut previous: Option<ObjectId> = None;
        for entry in index.iter() {
            if previous == Some(entry.oid) {
                bail!("The same object {} appears twice in the pack", entry.oid);
            }
            previous = Some(entry.oid);
        }
    }
    if let (true, Some((version, limit))) = (wants_layout, opts.index_version) {
        let entries: Vec<super::pack_objects::PackedEntry> = index
            .iter()
            .map(|e| super::pack_objects::PackedEntry {
                id: e.oid,
                offset: e.pack_offset,
                crc32: e.crc32.unwrap_or(0),
                // Neither is part of an index; only a `.bitmap` reads them.
                kind: gix::object::Kind::Blob,
                name_hash: 0,
            })
            .collect();
        let pack_id = index.pack_checksum();
        let limit = limit.map_or(super::pack_objects::DEFAULT_OFF32_LIMIT, |l| l as u32);
        let bytes = super::pack_objects::index_file_with(hash, version, limit, &[], &pack_id, &entries)?;
        drop(index);
        fs::write(index_path, bytes)?;
    }
    Ok(())
}

/// The `index-pack --verify…` child `verify_one_pack()` runs for `verify-pack`
/// (builtin/verify-pack.c:13-57), in process: its output and its diagnostics,
/// and whether it succeeded.
pub(super) fn verify_for_verify_pack(index_path: &Path, hash: Kind, show_stat: Option<bool>) -> bool {
    let mut opts = Opts::new();
    opts.verify = true;
    opts.show_stat = show_stat;
    opts.object_format = Some(match hash {
        Kind::Sha1 => "sha1".to_string(),
        _ => "sha256".to_string(),
    });
    die_on_error(verify_existing(&opts, index_path)) == ExitCode::SUCCESS
}

/// `--verify`, `--verify-stat` and `--verify-stat-only`: index the pack afresh
/// and check the result against the index already beside it.
///
/// `read_idx_option()` (builtin/index-pack.c:1742-1767) opens the existing pair
/// — its two deaths name the *index* path, see [`open_idx_and_pack`] — and
/// takes its version and its anomalous large offsets. The pack is then parsed
/// and its deltas resolved like any other (`parse_pack_objects()`,
/// `resolve_deltas()`), so a damaged pack dies the way indexing it would, the
/// `--strict` checks run, `show_pack_info()` prints the statistics (:2097-2098),
/// and `write_idx_file()` writes the new index through `hashfd_check()`
/// (:2053-2057, :2102-2105): see [`check_against`]. The `.rev` is checked the
/// same way when there is one (`write_rev_file_order()`, pack-write.c:272-282).
fn verify_existing(opts: &Opts, index_path: &Path) -> Result<ExitCode> {
    let hash = opts.object_hash();
    let (index, data, pack_path) = match open_idx_and_pack(index_path, hash) {
        Ok(triple) => triple,
        Err(message) => return Ok(fatal(message)),
    };
    reject_unported(opts)?;
    // `final()` — and with it `write_special_file()` — is skipped under `--verify`
    // (`if (!verify) final(...); else close(input_fd);`, builtin/index-pack.c:2106-2113), so a
    // `--keep` alongside `--verify` leaves no file behind.
    let version = index.version() as u64;
    drop((index, data));
    let existing = fs::read(index_path)?;
    let anomalies = match version {
        2 => v2_anomalous_offsets(&existing, hash),
        _ => Vec::new(),
    };

    // The fresh index goes to a private scratch directory: `--verify` writes
    // nothing beside the pack.
    let scratch = std::env::temp_dir().join(format!("zvcs-index-pack-verify-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch)?;
    let outcome = verify_in(opts, &pack_path, index_path, &scratch, version, &anomalies, &existing);
    let _ = fs::remove_dir_all(&scratch);
    outcome
}

fn verify_in(
    opts: &Opts,
    pack_path: &Path,
    index_path: &Path,
    scratch: &Path,
    version: u64,
    anomalies: &[u32],
    existing: &[u8],
) -> Result<ExitCode> {
    let hash = opts.object_hash();
    let fresh = scratch.join("fresh.idx");
    let mut foreign_nr = 1u32;
    let pack_hash = write_index_for_pack(opts, pack_path, &fresh, &mut foreign_nr)?;

    let index = pack::index::File::at(&fresh, hash)?;
    if let Some(stat_only) = opts.show_stat {
        let data = pack::data::File::at(pack_path, hash)?;
        super::verify_pack::show_pack_info(&index, &data, !stat_only)?;
    }
    let entries: Vec<super::pack_objects::PackedEntry> = index
        .iter()
        .map(|e| super::pack_objects::PackedEntry {
            id: e.oid,
            offset: e.pack_offset,
            crc32: e.crc32.unwrap_or(0),
            kind: gix::object::Kind::Blob,
            name_hash: 0,
        })
        .collect();
    drop(index);
    let limit = super::pack_objects::DEFAULT_OFF32_LIMIT;
    let rewritten = super::pack_objects::index_file_with(hash, version, limit, anomalies, &pack_hash, &entries)?;
    check_against(&rewritten, existing, index_path)?;

    let rev_path = index_path.with_extension("rev");
    if want_rev_index(opts) && rev_path.exists() {
        fs::write(&fresh, &rewritten)?;
        write_rev_index(&fresh, &pack_hash, hash)?;
        let fresh_rev = fs::read(fresh.with_extension("rev"))?;
        check_against(&fresh_rev, &fs::read(&rev_path)?, &rev_path)?;
    }
    Ok(self_contained_exit(opts, foreign_nr))
}

/// `hashfd_check()` (csum-file.c:17-29, :85-98, :141-154): the file being
/// verified is read back `DEFAULT_IO_BUFFER_SIZE` bytes at a time as the new
/// one is written, so the first chunk it is short of is `sha1 file
/// truncated`, the first that differs `validation error`, and anything left
/// over `trailing garbage`.
fn check_against(fresh: &[u8], existing: &[u8], path: &Path) -> Result<()> {
    const DEFAULT_IO_BUFFER_SIZE: usize = 128 * 1024;
    let name = path.to_string_lossy();
    for (n, chunk) in fresh.chunks(DEFAULT_IO_BUFFER_SIZE).enumerate() {
        let at = n * DEFAULT_IO_BUFFER_SIZE;
        let Some(theirs) = existing.get(at..at + chunk.len()) else {
            bail!("{name}: sha1 file truncated");
        };
        if theirs != chunk {
            bail!("sha1 file '{name}' validation error");
        }
    }
    if existing.len() > fresh.len() {
        bail!("{name}: sha1 file has trailing garbage");
    }
    Ok(())
}

/// `read_v2_anomalous_offsets()` (builtin/index-pack.c:1708-1740): the entries
/// of a v2 index whose offset sits in the 64-bit table although its high word
/// is zero.
fn v2_anomalous_offsets(idx: &[u8], hash: Kind) -> Vec<u32> {
    let word = |at: usize| idx.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let Some(nr) = word(8 + 255 * 4) else { return Vec::new() };
    let nr = nr as usize;
    let off32 = 8 + 256 * 4 + nr * (hash.len_in_bytes() + 4);
    let off64 = off32 + nr * 4;
    let mut out = Vec::new();
    for i in 0..nr {
        let Some(off) = word(off32 + i * 4) else { break };
        if off & 0x8000_0000 == 0 {
            continue;
        }
        let slot = off64 + (off & 0x7fff_ffff) as usize * 8;
        if word(slot) == Some(0) {
            if let Some(low) = word(slot + 4) {
                out.push(low);
            }
        }
    }
    out.sort_unstable();
    out
}

/// `read_idx_option()` (builtin/index-pack.c:1742-1767): open the pack a `.idx`
/// belongs to and then the `.idx` itself, with the two distinct deaths git uses.
///
/// ```c
/// if (!p)
///         die(_("Cannot open existing pack file '%s'"), pack_name);
/// if (open_pack_index(p))
///         die(_("Cannot open existing pack idx file for '%s'"), pack_name);
/// ```
///
/// Both name the *index* path, because that is the argument `read_idx_option()` was
/// handed. `add_packed_git()` — the `!p` arm — fails when the name does not end in
/// `.idx` or when the sibling `.pack` cannot be `stat`ed as a regular file
/// (packfile.c); the idx itself is only opened afterwards. `Err` is the whole
/// `fatal:` text, `error:` lines already printed.
///
/// Shared with `verify-pack`, which git implements as an `index-pack --verify` child.
pub(super) fn open_idx_and_pack(
    index_path: &Path,
    hash: Kind,
) -> std::result::Result<(pack::index::File, pack::data::File, PathBuf), String> {
    let name = index_path.to_string_lossy().into_owned();
    let cannot_open_pack = format!("Cannot open existing pack file '{name}'");

    let Some(stem) = name.strip_suffix(".idx").filter(|s| !s.is_empty()) else {
        return Err(cannot_open_pack);
    };
    let pack_path = PathBuf::from(format!("{stem}.pack"));
    if !fs::metadata(&pack_path).map(|m| m.is_file()).unwrap_or(false) {
        return Err(cannot_open_pack);
    }

    match pack::index::File::at(index_path, hash) {
        Ok(index) => match pack::data::File::at(&pack_path, hash) {
            Ok(data) => Ok((index, data, pack_path)),
            Err(_) => Err(cannot_open_pack),
        },
        Err(_) => {
            report_bad_idx_size(index_path, hash);
            Err(format!("Cannot open existing pack idx file for '{name}'"))
        }
    }
}

/// `check_packed_git_idx()` and `load_idx()` (packfile.c:160-262): the checks
/// that print an `error:` line before `open_pack_index()` fails. The first
/// that trips is the one reported, in git's order:
///
/// ```c
/// if (idx_size < 4 * 256 + hashsz + hashsz)
///         return error("index file %s is too small", path);
/// if (hdr->idx_signature == htonl(PACK_IDX_SIGNATURE)) {
///         version = ntohl(hdr->idx_version);
///         if (version < 2 || version > 2)
///                 return error("index file %s is version %"PRIu32
///                              " and is not supported by this binary"
///                              " (try upgrading GIT to a newer version)", …);
/// } else
///         version = 1;
/// …                       return error("non-monotonic index %s", path);
/// …                       return error("wrong index v1 file size in %s", path);
/// …                       return error("wrong index v2 file size in %s", path);
/// ```
///
/// The bounds depend on the *hash* the reader was told to use, which is why
/// `--object-format=sha256` over a sha1 index reports a wrong size and then
/// refuses to open it. Nothing is printed for a file that passes every check.
pub(super) fn report_bad_idx_size(index_path: &Path, hash: Kind) {
    let Ok(data) = fs::read(index_path) else { return };
    let path = index_path.display();
    let hashsz = hash.len_in_bytes();
    if data.len() < 4 * 256 + hashsz + hashsz {
        eprintln!("error: index file {path} is too small");
        return;
    }
    let word = |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let version = if &data[..4] == b"\xfftOc" { word(4) } else { 1 };
    if version != 1 && version != 2 {
        eprintln!(
            "error: index file {path} is version {version} and is not supported by this binary \
             (try upgrading GIT to a newer version)"
        );
        return;
    }
    let fanout = if version > 1 { 8 } else { 0 };
    let mut nr = 0u32;
    for i in 0..256 {
        let n = word(fanout + 4 * i);
        if n < nr {
            eprintln!("error: non-monotonic index {path}");
            return;
        }
        nr = n;
    }
    let nr = nr as usize;
    if version == 1 {
        if data.len() != 4 * 256 + hashsz + hashsz + nr * (hashsz + 4) {
            eprintln!("error: wrong index v1 file size in {path}");
        }
        return;
    }
    let min_size = 8 + 4 * 256 + hashsz + hashsz + nr * (hashsz + 4 + 4);
    let max_size = min_size + nr.saturating_sub(1) * 8;
    if data.len() < min_size || data.len() > max_size {
        eprintln!("error: wrong index v2 file size in {path}");
    }
}


/// Stream a pack from stdin, then report it git's way.
///
/// With no `<pack-file>` the pack lands in `objects/pack/pack-<hash>.{pack,idx}`
/// under a name derived from its content. A `<pack-file>` argument names the
/// copy git writes instead — opened `O_CREAT|O_EXCL`, so an existing path is
/// fatal — with the index name derived from it (or from `-o`). `--fix-thin`
/// completes a thin pack by resolving its REF_DELTA bases against the object
/// database; `--max-input-size=<n>` bounds the bytes read from stdin.
fn index_from_stdin(
    opts: &Opts,
    target_pack: Option<&Path>,
    target_index: Option<&Path>,
) -> Result<ExitCode> {
    let repo = crate::setup::discover()?;
    // `unsigned foreign_nr = 1; /* zero is a "good" value, assume bad */`
    // (builtin/index-pack.c:1897).
    let mut foreign_nr = 1u32;

    // git opens a named output pack with O_CREAT|O_EXCL before reading stdin, so
    // a path that already exists is fatal with xopen's create-mode wording.
    if let Some(p) = target_pack {
        if let Err(e) = fs::OpenOptions::new().write(true).create_new(true).open(p) {
            return Ok(fatal(format!(
                "unable to create '{}': {}",
                p.display(),
                strerror(&e)
            )));
        }
    }

    // `open_pack_file(NULL)`: with no `<pack-file>` named, git streams stdin into
    // `objects/pack/tmp_pack_XXXXXX` and renames that file into place once the
    // pack is complete. It is created before the header is even parsed and git
    // registers no cleanup for it, so every failure from here on leaves the
    // empty temporary behind — which is part of the state a failed
    // `index-pack --stdin` leaves in the repository, and so is reproduced.
    let temp_pack = match target_pack {
        Some(_) => None,
        None => {
            let dir = repo.objects.store_ref().path().join("pack");
            fs::create_dir_all(&dir)?;
            let path = dir.join(format!("tmp_pack_{}", mkstemp_suffix()));
            fs::File::create(&path)?;
            Some(path)
        }
    };

    // Bound the input to `--max-input-size` by reading at most one byte past the
    // limit: being able to read that extra byte proves the pack is too big,
    // exactly as git's `consumed_bytes > max_input_size` check does.
    //
    // stdin is read through a buffer the size of git's
    // `input_buffer[DEFAULT_IO_BUFFER_SIZE]`, 128 KiB (builtin/index-pack.c:147,
    // git-compat-util.h:741), so what is left in it once the pack has ended is
    // what `final()` copies to stdout. Its offset before the first read and its
    // `fstat()` are what the junk check compares against.
    let stdin_file = fs::File::from(std::os::fd::AsFd::as_fd(&io::stdin()).try_clone_to_owned()?);
    let stdin_meta = stdin_file.metadata().ok();
    let stdin_start = io::Seek::stream_position(&mut &stdin_file).unwrap_or(0);
    let mut buffered = io::BufReader::with_capacity(128 * 1024, stdin_file);
    let mut cursor = io::Cursor::new(Vec::new());
    let taken = std::cell::RefCell::new(Taken::default());
    let input: &mut dyn io::BufRead = match opts.max_input_size {
        Some(limit) => {
            let mut buf = Vec::new();
            (&mut buffered).take(limit.saturating_add(1)).read_to_end(&mut buf)?;
            if buf.len() as u64 > limit {
                return Ok(fatal(format!(
                    "pack exceeds maximum allowed size ({})",
                    humanise(limit)
                )));
            }
            cursor = io::Cursor::new(buf);
            &mut cursor
        }
        None => &mut buffered,
    };
    let mut counted = Taking { inner: input, taken: &taken };
    let input: &mut dyn io::BufRead = &mut counted;

    // `parse_pack_header()` runs before any of the pack body is decoded, so an
    // input too short to hold a header is `early EOF` rather than whatever the
    // streaming decoder would have said about the truncation.
    let header = peek_pack_header(input)?;
    if let Some(code) = parse_pack_header(&header) {
        return Ok(code);
    }
    let object_count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let saw_eof = std::cell::Cell::new(false);
    let mut chained = EofWatch {
        inner: io::Cursor::new(header).chain(input),
        saw_eof: &saw_eof,
    };
    let input: &mut dyn io::BufRead = &mut chained;

    // Where the pack is written before it is renamed onto its destination.
    let write_dir = match target_pack {
        Some(p) => match p.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => PathBuf::from("."),
        },
        None => repo.objects.store_ref().path().join("pack"),
    };

    // A header declaring zero objects is ordinary input to git: the object loop
    // runs zero times, the trailer is checked, and pack, index and rev index are
    // written like any other pack. gix's `write_to_directory` instead discards
    // both files when it indexed nothing, so the empty pack is staged and indexed
    // here through the same index writer the named-pack path uses.
    let (hash, data_path, index_path, gix_keep, pack_len) = if object_count == 0 {
        let (hash, data_path, index_path) =
            index_empty_from_stdin(
                opts,
                input,
                target_pack,
                target_index,
                temp_pack.as_deref(),
                &write_dir,
                &mut foreign_nr,
            )?;
        // The header and the trailer: [`index_empty_from_stdin`] reads nothing more.
        let pack_len = 12 + opts.object_hash().len_in_bytes() as u64;
        (hash, data_path, index_path, None, pack_len)
    } else {
        // With `--fix-thin` the object database resolves REF_DELTA bases missing
        // from the pack, completing a thin pack in place; without it the pack is
        // copied through byte-for-byte and a thin base is a fatal `NotFound`.
        let resolver = opts.fix_thin.then(|| repo.objects.clone());
        let mut progress = opts.meters();
        let outcome = pack::Bundle::write_to_directory(
            input,
            Some(&write_dir),
            &mut *progress,
            &AtomicBool::new(false),
            resolver,
            pack::bundle::write::Options {
                thread_limit: opts.threads,
                object_hash: opts.object_hash(),
                ..Default::default()
            },
        );
        drop(progress);
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(e) => {
                let e = anyhow::Error::from(e);
                if early_eof(&e, saw_eof.get()) {
                    bail!("early EOF");
                }
                return Err(e);
            }
        };

        let hash = outcome.index.data_hash;
        let (Some(gix_data), Some(gix_index)) = (&outcome.data_path, &outcome.index_path) else {
            bail!("gitoxide indexed no objects from a pack whose header declared {object_count}");
        };
        // How much of the input was the pack: the file the writer left, or, when `--fix-thin`
        // appended bases where the trailer was, everything ahead of the first of them plus
        // the trailer it replaced.
        let pack_len = match outcome.thin_pack_bases.is_empty() {
            true => fs::metadata(gix_data)?.len(),
            false => {
                let index = pack::index::File::at(gix_index, opts.object_hash())?;
                let first_base = outcome
                    .thin_pack_bases
                    .iter()
                    .filter_map(|id| index.lookup(id).map(|i| index.pack_offset_at_index(i)))
                    .min()
                    .unwrap_or(0);
                first_base + opts.object_hash().len_in_bytes() as u64
            }
        };

        // Before the pack is moved anywhere, so a failing check leaves nothing
        // in `objects/pack` — the state git leaves, since its own checks run
        // ahead of `write_idx_file()`.
        if opts.strict() || opts.do_fsck_object() {
            if let Err(e) = fsck_pack(
                gix_data,
                gix_index,
                opts.strict(),
                opts.do_fsck_object(),
                opts.object_hash(),
                &mut foreign_nr,
            ) {
                for path in [gix_data, gix_index].into_iter().chain(outcome.keep_path.as_ref()) {
                    let _ = fs::remove_file(path);
                }
                return Err(e);
            }
        }
        if let Err(e) = write_idx_options(opts, gix_index, opts.object_hash()) {
            // git dies inside `write_idx_file()`: the streamed pack is still in
            // its output file, and the index it had just opened is empty —
            // `odb_mkstemp(…, "pack/tmp_idx_XXXXXX")` (0444) without a name,
            // `xopen(index_name, …, 0600)` with one (pack-write.c:84-93).
            for path in [gix_index].into_iter().chain(outcome.keep_path.as_ref()) {
                let _ = fs::remove_file(path);
            }
            if let Some(output) = target_pack.or(temp_pack.as_deref()) {
                fs::rename(gix_data, output)?;
                if target_pack.is_none() {
                    set_read_only(output)?;
                }
            }
            match target_index {
                Some(ti) => {
                    let _ = fs::remove_file(ti);
                    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(ti)?;
                }
                None => {
                    let path = write_dir.join(format!("tmp_idx_{}", mkstemp_suffix()));
                    fs::OpenOptions::new().write(true).create_new(true).mode(0o444).open(&path)?;
                }
            }
            return Err(e);
        }

        // Move gix's hash-named files onto git's chosen destinations, if any.
        let (data_path, index_path): (PathBuf, PathBuf) = match (target_pack, target_index) {
            (Some(tp), Some(ti)) => {
                fs::rename(gix_index, ti)?;
                fs::rename(gix_data, tp)?;
                (tp.to_path_buf(), ti.to_path_buf())
            }
            (None, Some(ti)) => {
                fs::rename(gix_index, ti)?;
                (gix_data.clone(), ti.to_path_buf())
            }
            (Some(tp), None) => {
                fs::rename(gix_data, tp)?;
                (tp.to_path_buf(), gix_index.clone())
            }
            (None, None) => (gix_data.clone(), gix_index.clone()),
        };
        (hash, data_path, index_path, outcome.keep_path.clone(), pack_len)
    };

    // [`junk_at_end`]: git dies in `parse_pack_objects()`, before an index is written,
    // with the pack it streamed still in its output file — `tmp_pack_XXXXXX`, or the
    // named `<pack-file>` — and nothing else beside it.
    if junk_at_end(stdin_meta.as_ref(), stdin_start, pack_len) {
        for path in std::iter::once(&index_path).chain(gix_keep.as_ref()) {
            let _ = fs::remove_file(path);
        }
        // `flush()` has written everything up to the trailer (builtin/index-pack.c:1293),
        // and the trailer's own `use()` is not flushed before the check.
        if let Some(output) = target_pack.or(temp_pack.as_deref()) {
            fs::rename(&data_path, output)?;
            let trailer = opts.object_hash().len_in_bytes() as u64;
            fs::OpenOptions::new().write(true).open(output)?.set_len(pack_len - trailer)?;
            // `odb_mkstemp(&tmp_file, "pack/tmp_pack_XXXXXX")` creates the temporary
            // 0444 and lets the umask do the rest (builtin/index-pack.c:365-366,
            // odb.c:72-84); a named `<pack-file>` is opened 0600 (:369) and keeps that.
            if target_pack.is_none() {
                // SAFETY: `umask()` cannot fail, and the mask is put straight back.
                let umask = unsafe {
                    let mask = libc::umask(0);
                    libc::umask(mask);
                    mask as u32
                };
                fs::set_permissions(output, fs::Permissions::from_mode(0o444 & !umask))?;
            }
        }
        return Ok(fatal("pack has junk at the end"));
    }

    // `write_to_directory` always drops a `.keep` beside the pack it wrote; git
    // only leaves one when asked, so drop gix's and, under `--keep`, write our
    // own beside the final pack holding the requested message.
    if let Some(kp) = &gix_keep {
        let _ = fs::remove_file(kp);
    }

    // git's temporary *becomes* the finished pack through a rename; gix wrote its
    // own file instead, so the placeholder goes now that the run has succeeded.
    if let Some(tmp) = &temp_pack {
        let _ = fs::remove_file(tmp);
    }

    if want_rev_index(opts) {
        write_rev_index(&index_path, &hash, opts.object_hash())?;
    }
    set_read_only(&index_path)?;
    set_read_only(&data_path)?;

    // `const char *report = "pack";` (builtin/index-pack.c:1613); the `.keep`
    // goes first and turns the word into `keep` only when it created the file,
    // then the `.promisor`, which never touches `report` (1626-1631).
    let mut report = "pack";
    if let Some(msg) = &opts.keep {
        match write_special_file(&data_path, "keep", msg.as_deref()) {
            Ok(true) => report = "keep",
            Ok(false) => {}
            Err(code) => return Ok(code),
        }
    }
    if let Some(msg) = &opts.promisor {
        if let Err(code) = write_special_file(&data_path, "promisor", Some(msg)) {
            return Ok(code);
        }
    }

    println!("{report}\t{hash}");
    // ```c
    // /* Write the last part of the buffer to stdout */
    // write_in_full(1, input_buffer + input_offset, input_len);
    // ```
    //
    // (`final()`, builtin/index-pack.c:1656-1657.) Whatever followed the pack into the
    // buffer goes on to stdout after the report line; nothing more is read for it. The
    // vendored writer reads ahead through a buffer of its own, so that is what it took
    // past the trailer, then what is still in this side's buffer.
    let still_buffered = match opts.max_input_size {
        Some(_) => &cursor.get_ref()[(cursor.position() as usize).min(cursor.get_ref().len())..],
        None => buffered.buffer(),
    };
    {
        let taken = taken.borrow();
        let past_pack = usize::try_from(taken.count.saturating_sub(pack_len)).unwrap_or(usize::MAX);
        let skip = taken.recent.len().saturating_sub(past_pack);
        let read_ahead: Vec<u8> = taken.recent.iter().skip(skip).copied().collect();
        let mut out = io::stdout().lock();
        out.write_all(&read_ahead)?;
        out.write_all(still_buffered)?;
        out.flush()?;
    }
    Ok(self_contained_exit(opts, foreign_nr))
}

/// Stream a pack whose header declares zero objects from `input` and index it.
///
/// Returns the pack checksum and the final pack and index paths. git streams
/// stdin straight into its output file — the named `<pack-file>` when there is
/// one, otherwise `tmp_pack_XXXXXX`, which is then renamed to the
/// content-addressed name — so that is what happens here; the index is built
/// beside the staged pack and renamed alongside it.
fn index_empty_from_stdin(
    opts: &Opts,
    input: &mut dyn io::BufRead,
    target_pack: Option<&Path>,
    target_index: Option<&Path>,
    temp_pack: Option<&Path>,
    write_dir: &Path,
    foreign_nr: &mut u32,
) -> Result<(ObjectId, PathBuf, PathBuf)> {
    let staged = match (target_pack, temp_pack) {
        (Some(p), _) => p.to_path_buf(),
        (None, Some(t)) => t.to_path_buf(),
        (None, None) => write_dir.join(format!("tmp_pack_{}", mkstemp_suffix())),
    };
    let mut bytes = Vec::new();
    // The header and the trailing checksum, and nothing after it: `parse_pack_objects()` stops
    // at `fill(the_hash_algo->rawsz)` (builtin/index-pack.c:1297-1299).
    let pack_len = 12 + opts.object_hash().len_in_bytes() as u64;
    input.take(pack_len).read_to_end(&mut bytes)?;
    fs::write(&staged, &bytes)?;

    // The pack's own checksum names it, so the index is written beside the
    // staged pack first and both are moved once the checksum is known.
    let staged_index = with_suffix(&staged, ".idx");
    let hash = write_index_for_pack(opts, &staged, &staged_index, foreign_nr)?;

    let data_path = match target_pack {
        Some(p) => p.to_path_buf(),
        None => write_dir.join(format!("pack-{hash}.pack")),
    };
    if data_path != staged {
        fs::rename(&staged, &data_path)?;
    }
    let index_path = match target_index {
        Some(p) => p.to_path_buf(),
        None => data_path.with_extension("idx"),
    };
    if index_path != staged_index {
        fs::rename(&staged_index, &index_path)?;
    }
    Ok((hash, data_path, index_path))
}

/// `--strict` / `--fsck-objects`: the fsck passes git runs over the pack.
///
/// `fsck_options_init(&fsck_options, repo, FSCK_OPTIONS_MISSING_GITMODULES)`
/// gives `index-pack` `strict = 1` and *no* configuration: `git_index_pack_config()`
/// reads four `pack.*`/`core.*` keys and nothing from `fsck.*`. So every severity
/// is the static default from `fsck.h` with `fsck_msg_severity()`'s promotion of
/// an unconfigured warning to an error — see [`strict_severity`]. Three passes
/// can fail:
///
/// * `fsck_object()` from `sha1_object()`, on every object the pack holds →
///   `fsck error in packed object`. A *blob* is only checked if some object
///   already in `gitmodules_found`/`gitattributes_found` named it, which for a
///   blob under `core.bigFileThreshold` means the naming tree came earlier in the
///   pack. A blob over the threshold is different: `unpack_entry_data()`
///   (`builtin/index-pack.c:488`) hands over `NULL` for it, and
///   `parse_pack_objects()` (`builtin/index-pack.c:1279`) puts it on a delay list
///   drained once the whole pack has been read, so it is always checked against
///   the complete set — and that null buffer is the only thing that ever reports
///   `gitmodulesLarge`.
/// * `fsck_walk()` plus `check_objects()`, under `--strict` only: every object a
///   packed object links to must be in the pack or already in the object
///   database, with the type the link implies → `did not receive expected
///   object <oid>` or `object <oid>: expected type <a>, found <b>`.
/// * `fsck_finish()`, which lints the `.gitmodules` and `.gitattributes` blobs
///   the tree walk queued → `fsck error in pack objects`.
///
/// git runs the first two before it writes the index and the third after the
/// rename. Here all three run against a finished index that has not been moved
/// into place, so a failure still leaves no artifact behind — the caller removes
/// the temporary it passed.
fn fsck_pack(
    pack_path: &Path,
    index_path: &Path,
    strict: bool,
    do_fsck_object: bool,
    hash: Kind,
    foreign_nr: &mut u32,
) -> Result<()> {
    use super::fsck::{check_blob, Severity};
    use gix::object::Kind as ObjKind;

    let bundle = pack::Bundle {
        index: pack::index::File::at(index_path, hash)?,
        pack: pack::data::File::at(pack_path, hash)?,
    };

    // `sha1_object()` sees objects in the order they are unpacked, so the first
    // diagnostic is the one lowest in the pack.
    let mut order: Vec<(u64, u32)> = (0..bundle.index.num_objects())
        .map(|i| (bundle.index.pack_offset_at_index(i), i))
        .collect();
    order.sort_unstable();

    let in_pack: std::collections::HashSet<ObjectId> =
        (0..bundle.index.num_objects()).map(|i| bundle.index.oid_at_index(i).to_owned()).collect();

    let mut inflate = gix::zlib::Inflate::default();
    let mut cache = pack::cache::Never;
    let mut buf = Vec::new();
    let mut queued: Vec<(ObjectId, bool, bool)> = Vec::new();
    let mut links: Vec<(ObjectId, ObjKind)> = Vec::new();
    let mut object_error = false;
    // `options->gitmodules_found` / `gitattributes_found` as they stand *while*
    // the pack is being walked, so the per-object pass below can tell a blob some
    // earlier object already named from one nothing has named yet.
    let mut modules_found: std::collections::HashSet<ObjectId> = Default::default();
    let mut attrs_found: std::collections::HashSet<ObjectId> = Default::default();
    // `options->gitmodules_done` / `gitattributes_done`: what `fsck_finish()`
    // skips (`fsck.c:1334`).
    let mut done_early: std::collections::HashSet<ObjectId> = Default::default();
    // `parse_pack_objects()`'s delay list: the blobs `unpack_entry_data()` could
    // not hand over, drained after the whole pack has been read.
    let mut delayed: Vec<ObjectId> = Vec::new();
    /// One blob finding from the per-object pass, at `index-pack`'s always-strict
    /// severity and in its spelling — which names the object, not its type.
    fn report_blob_finding(
        finding: &super::fsck::Finding,
        id: &ObjectId,
        object_error: &mut bool,
    ) {
        match strict_severity(finding.msg) {
            Severity::Ignore => {}
            Severity::Info | Severity::Warn => {
                eprintln!("warning: object {id}: {}: {}", finding.msg.id, finding.text);
            }
            Severity::Error | Severity::Fatal => {
                eprintln!("error: object {id}: {}: {}", finding.msg.id, finding.text);
                *object_error = true;
            }
        }
    }
    // `repo_settings_get_big_file_threshold()`. `index-pack` can run outside a
    // repository, where git falls back to the same built-in default.
    let threshold = crate::setup::discover()
        .map(|repo| super::fsck::big_file_threshold(&repo))
        .unwrap_or(512 * 1024 * 1024);

    for (_, index) in &order {
        let id = bundle.index.oid_at_index(*index).to_owned();
        let (object, _) = bundle.get_object_by_index(*index, &mut buf, &mut inflate, &mut cache)?;
        let (kind, data) = (object.kind, object.data.to_vec());

        // `parse_pack_objects()` (`builtin/index-pack.c:1284`) fscks every
        // non-delta object as it is unpacked, so a blob an earlier object in the
        // pack already named is linted here rather than in `fsck_finish()`.
        //
        // A blob over `core.bigFileThreshold` goes on the *delay* list instead
        // (`builtin/index-pack.c:1279`): `unpack_entry_data()`
        // (`builtin/index-pack.c:488`) inflated it into a fixed scratch buffer
        // and returned `NULL`, so it is re-visited once the whole pack has been
        // read (`builtin/index-pack.c:1308`) — by which point every tree has
        // named what it names. That null buffer is the only thing that ever
        // reports `gitmodulesLarge`: `fsck_blobs()` reads the whole object
        // (`fsck.c:1337`), so the finish pass never can.
        if kind == ObjKind::Blob {
            if data.len() as u64 > threshold {
                delayed.push(id);
                continue;
            }
            let as_modules = modules_found.contains(&id);
            let as_attrs = attrs_found.contains(&id);
            if do_fsck_object && (as_modules || as_attrs) {
                done_early.insert(id);
                for finding in check_blob(Some(&data), as_modules, as_attrs) {
                    report_blob_finding(&finding, &id, &mut object_error);
                }
                // `if (do_fsck_object && fsck_object(...)) die(_("fsck error in
                // packed object"));` (builtin/index-pack.c:936-938) fires per
                // object, so the first object that fails is the last one reported.
                if object_error {
                    crate::git_fatal!("fsck error in packed object");
                }
            }
            continue;
        }

        // `parse_object_buffer()` runs *before* `fsck_object()` (builtin/index-pack.c:950-957)
        // and its failure is a `die()`, so a commit or tag the parser rejects never
        // reaches the content checks at all.
        if !parse_object_buffer(kind, &data, &id, hash.len_in_hex()) {
            crate::git_fatal!("invalid {kind}");
        }

        // `fsck_object()` — and with it the `.gitmodules`/`.gitattributes` queue it
        // fills — is `do_fsck_object` only; `--check-self-contained-and-connected`
        // raises `strict` alone (builtin/index-pack.c:1939-1941) and so runs the
        // link pass below over content it never lints.
        if do_fsck_object {
            let reported = report_fsck_object(kind, &data, &id, hash.len_in_hex());
            object_error |= reported.error;
            for blob in &reported.gitmodules {
                queued.push((*blob, true, false));
                modules_found.insert(*blob);
            }
            for blob in &reported.gitattributes {
                queued.push((*blob, false, true));
                attrs_found.insert(*blob);
            }
            // `if (do_fsck_object && fsck_object(obj, buf, size, &fsck_options))
            // die(_("fsck error in packed object"));`
            // (builtin/index-pack.c:955-957) — before `fsck_walk()` below, and
            // before any later object is looked at.
            if object_error {
                crate::git_fatal!("fsck error in packed object");
            }
        }
        // ```c
        // if (strict && fsck_walk(obj, NULL, &fsck_options))
        //         die(_("Not all child objects of %s are reachable"), oid_to_hex(&obj->oid));
        // ```
        //
        // (builtin/index-pack.c:958-959.)
        if strict && !collect_links(kind, &data, &id, &mut links, hash) {
            crate::git_fatal!("Not all child objects of {id} are reachable");
        }
    }
    // `parse_pack_objects()`'s delayed sweep (`builtin/index-pack.c:1308`): the
    // streamed blobs, now that every tree in the pack has named what it names.
    // Still part of the per-object pass, so a finding here is
    // `fsck error in packed object`.
    for id in delayed.iter().filter(|_| do_fsck_object) {
        let as_modules = modules_found.contains(id);
        let as_attrs = attrs_found.contains(id);
        if !as_modules && !as_attrs {
            continue;
        }
        done_early.insert(*id);
        for finding in check_blob(None, as_modules, as_attrs) {
            report_blob_finding(&finding, id, &mut object_error);
        }
        if object_error {
            crate::git_fatal!("fsck error in packed object");
        }
    }

    if object_error {
        crate::git_fatal!("fsck error in packed object");
    }

    // `check_objects()` (builtin/index-pack.c:278-295): a linked object already in
    // this pack carries `FLAG_CHECKED` and is skipped; anything else has to be in
    // the object database with the type the link gave it, and each one it had to
    // read from there counts towards `foreign_nr` — the count
    // `--check-self-contained-and-connected` turns into exit status 1
    // (builtin/index-pack.c:2148-2149).
    if strict {
        // `foreign_nr = check_objects();` (builtin/index-pack.c:2090) *assigns*,
        // discarding the pessimistic 1 the caller started from.
        *foreign_nr = 0;
    }
    if strict && !links.is_empty() {
        let repo = crate::setup::discover()?;
        use gix::odb::HeaderExt;
        let mut counted: std::collections::HashSet<ObjectId> = Default::default();
        for (id, expected) in &links {
            if in_pack.contains(id) {
                continue;
            }
            // `check_object()` counts an object once: the first visit sets
            // `FLAG_CHECKED`, and every later link to it returns 0.
            if !counted.insert(*id) {
                continue;
            }
            let Ok(header) = repo.objects.header(id) else {
                crate::git_fatal!("did not receive expected object {id}");
            };
            if header.kind() != *expected {
                crate::git_fatal!(
                    "object {id}: expected type {expected}, found {}",
                    header.kind()
                );
            }
            *foreign_nr += 1;
        }
    }

    // `fsck_finish()`. The pack has been loaded into the store by now in git, so
    // a queued blob is looked up across the whole database — here the pack is
    // still only a pair of files, so it is consulted directly first.
    if !queued.is_empty() {
        let repo = crate::setup::discover()?;
        let mut finish_error = false;
        let mut done: Vec<ObjectId> = Vec::new();
        for (id, as_modules, as_attrs) in &queued {
            // `fsck_blobs()` skips whatever the per-object pass already linted.
            if done.contains(id) || done_early.contains(id) {
                continue;
            }
            done.push(*id);
            let mut found = bundle
                .find(id, &mut buf, &mut inflate, &mut cache)
                .ok()
                .flatten()
                .map(|(object, _)| (object.kind, object.data.to_vec()));
            if found.is_none() {
                found = repo.find_object(*id).ok().map(|o| (o.kind, o.data.clone()));
            }
            finish_error |= report_fsck_finish_blob(id, found, *as_modules, *as_attrs);
        }
        if finish_error {
            crate::git_fatal!("fsck error in pack objects");
        }
    }
    Ok(())
}

/// What `fsck_object()` reported for one object, through
/// `fsck_objects_error_function()` (fsck.c:1282-1297) at strict severity.
pub(super) struct ReportedObject {
    /// Some line was an `error:` — `fsck_object()` returned non-zero.
    pub error: bool,
    /// The blobs a tree named `.gitmodules` / `.gitattributes`, which
    /// `fsck_finish()` checks later.
    pub gitmodules: Vec<ObjectId>,
    pub gitattributes: Vec<ObjectId>,
}

/// `fsck_object()` for a commit, tree or tag under strict options, printing
/// each finding as `error: object <oid>: <msg-id>: <text>` or `warning: …`.
/// Shared by `index-pack --strict` and `unpack-objects --strict`.
pub(super) fn report_fsck_object(
    kind: gix::object::Kind,
    data: &[u8],
    id: &ObjectId,
    hexsz: usize,
) -> ReportedObject {
    use super::fsck::{check_object, Severity};
    let checked = check_object(kind, data, true, hexsz);
    let mut error = false;
    // `init_tree_desc_gently()` and `update_tree_entry_gently()` call
    // `error()` themselves, with no msg-id and so no severity to consult;
    // the text arrives carrying its own `error: ` prefix.
    for line in &checked.raw {
        eprintln!("{line}");
        error = true;
    }
    for finding in &checked.findings {
        match strict_severity(finding.msg) {
            Severity::Ignore => {}
            Severity::Info | Severity::Warn => {
                eprintln!("warning: object {id}: {}: {}", finding.msg.id, finding.text);
            }
            Severity::Error | Severity::Fatal => {
                eprintln!("error: object {id}: {}: {}", finding.msg.id, finding.text);
                error = true;
            }
        }
    }
    ReportedObject {
        error,
        gitmodules: checked.gitmodules.clone(),
        gitattributes: checked.gitattributes.clone(),
    }
}

/// `fsck_blobs()` (fsck.c) for one `.gitmodules` / `.gitattributes` blob
/// `fsck_finish()` checks, given what reading it found. Returns whether it
/// reported an error.
pub(super) fn report_fsck_finish_blob(
    id: &ObjectId,
    found: Option<(gix::object::Kind, Vec<u8>)>,
    as_modules: bool,
    as_attrs: bool,
) -> bool {
    use super::fsck::{check_blob, Severity};
    let label = if as_modules { ".gitmodules" } else { ".gitattributes" };
    let Some((kind, data)) = found else {
        // `fsck_objects_error_cb_print_missing_gitmodules()` answers a
        // missing `.gitmodules` by printing its id and *not* failing:
        // that id is what `unpack-objects`' caller fetches next.
        if as_modules {
            println!("{id}");
            return false;
        }
        eprintln!("error: object {id}: gitattributesMissing: unable to read {label} blob");
        return true;
    };
    if kind != gix::object::Kind::Blob {
        let msg = if as_modules { "gitmodulesBlob" } else { "gitattributesBlob" };
        eprintln!("error: object {id}: {msg}: non-blob found at {label}");
        return true;
    }
    // `fsck_finish()` reaches a queued blob through `fsck_blobs()`, which
    // always reads the whole object (`fsck.c:1337`), so no blob is streamed
    // here however big it is.
    let mut error = false;
    for finding in check_blob(Some(&data), as_modules, as_attrs) {
        match strict_severity(finding.msg) {
            Severity::Ignore => {}
            Severity::Info | Severity::Warn => {
                eprintln!("warning: object {id}: {}: {}", finding.msg.id, finding.text);
            }
            Severity::Error | Severity::Fatal => {
                eprintln!("error: object {id}: {}: {}", finding.msg.id, finding.text);
                error = true;
            }
        }
    }
    error
}

/// `fsck_msg_severity()` for `index-pack`: its options always carry `strict = 1`
/// and nothing configures a row, so an unconfigured warning becomes an error and
/// every other default is left alone.
/// `parse_object_buffer()` as `sha1_object()` calls it under `strict` or
/// `do_fsck_object` (builtin/index-pack.c:950-954):
///
/// ```c
/// obj = parse_object_buffer(the_repository, oid, type, size, buf, &eaten);
/// if (!obj)
///         die(_("invalid %s"), type_name(type));
/// ```
///
/// `false` is its `NULL`. The parsers for the two types that can fail print their
/// own `error:` lines first; a tree is only recorded here and decoded lazily, so
/// `parse_tree_buffer()` cannot fail, and a blob has no parser at all.
pub(super) fn parse_object_buffer(
    kind: gix::object::Kind,
    data: &[u8],
    id: &ObjectId,
    hexsz: usize,
) -> bool {
    use gix::object::Kind as ObjKind;
    match kind {
        ObjKind::Commit => parse_commit_buffer(data, id, hexsz),
        ObjKind::Tag => parse_tag_buffer(data, id, hexsz),
        ObjKind::Tree | ObjKind::Blob => true,
    }
}

/// `parse_commit_buffer()` (commit.c) as far as it can fail on a buffer alone.
///
/// ```c
/// const int tree_entry_len = the_hash_algo->hexsz + 5;
/// const int parent_entry_len = the_hash_algo->hexsz + 7;
/// tail += size;
/// if (tail <= bufptr + tree_entry_len + 1 || memcmp(bufptr, "tree ", 5) ||
///                 bufptr[tree_entry_len] != '\n')
///         return error("bogus commit object %s", oid_to_hex(&item->object.oid));
/// if (get_oid_hex(bufptr + 5, &parent) < 0)
///         return error("bad tree pointer in commit %s", …);
/// …
/// while (bufptr + parent_entry_len < tail && !memcmp(bufptr, "parent ", 7)) {
///         if (tail <= bufptr + parent_entry_len + 1 ||
///             get_oid_hex(bufptr + 7, &parent) ||
///             bufptr[parent_entry_len] != '\n')
///                 return error("bad parents in commit %s", …);
///         bufptr += parent_entry_len + 1;
///         …
/// }
/// ```
///
/// `lookup_tree()`/`lookup_commit()` allocate rather than look up, so the three
/// `bad … pointer` deaths behind them cannot fire; the grafts branch needs a
/// graft file this path never has.
fn parse_commit_buffer(data: &[u8], id: &ObjectId, hexsz: usize) -> bool {
    let tree_entry_len = hexsz + 5;
    let parent_entry_len = hexsz + 7;
    if data.len() <= tree_entry_len + 1
        || !data.starts_with(b"tree ")
        || data[tree_entry_len] != b'\n'
    {
        eprintln!("error: bogus commit object {id}");
        return false;
    }
    if !data[5..5 + hexsz].iter().all(u8::is_ascii_hexdigit) {
        eprintln!("error: bad tree pointer in commit {id}");
        return false;
    }
    let mut at = tree_entry_len + 1;
    while at + parent_entry_len < data.len() && data[at..].starts_with(b"parent ") {
        if data.len() <= at + parent_entry_len + 1
            || !data[at + 7..at + 7 + hexsz].iter().all(u8::is_ascii_hexdigit)
            || data[at + parent_entry_len] != b'\n'
        {
            eprintln!("error: bad parents in commit {id}");
            return false;
        }
        at += parent_entry_len + 1;
    }
    true
}

/// `parse_tag_buffer()` (tag.c). Every structural failure is a silent `-1`; only
/// an unrecognised `type` value prints, and `lookup_*()` allocating means the
/// `bad tag pointer` death below it is unreachable.
///
/// ```c
/// if (size < r->hash_algo->hexsz + 24)
///         return -1;
/// if (memcmp("object ", bufptr, 7) ||
///     parse_oid_hex_algop(bufptr + 7, &oid, &bufptr, r->hash_algo) ||
///     *bufptr++ != '\n')
///         return -1;
/// if (!starts_with(bufptr, "type "))
///         return -1;
/// bufptr += 5;
/// nl = memchr(bufptr, '\n', tail - bufptr);
/// if (!nl || sizeof(type) <= (nl - bufptr))
///         return -1;
/// …
/// else
///         return error("unknown tag type '%s' in %s", type, …);
/// …
/// if (bufptr + 4 < tail && starts_with(bufptr, "tag "))
///         ;               /* good */
/// else
///         return -1;
/// bufptr += 4;
/// nl = memchr(bufptr, '\n', tail - bufptr);
/// if (!nl)
///         return -1;
/// ```
///
/// `char type[20]`, so a `type` value of 20 bytes or more is rejected before it
/// is ever compared.
fn parse_tag_buffer(data: &[u8], id: &ObjectId, hexsz: usize) -> bool {
    if data.len() < hexsz + 24 || !data.starts_with(b"object ") {
        return false;
    }
    let mut at = 7;
    if !data[at..at + hexsz].iter().all(u8::is_ascii_hexdigit) || data[at + hexsz] != b'\n' {
        return false;
    }
    at += hexsz + 1;
    if !data[at..].starts_with(b"type ") {
        return false;
    }
    at += 5;
    let Some(nl) = data[at..].iter().position(|&b| b == b'\n') else {
        return false;
    };
    if nl >= 20 {
        return false;
    }
    let type_name = &data[at..at + nl];
    if !matches!(type_name, b"blob" | b"tree" | b"commit" | b"tag") {
        eprintln!(
            "error: unknown tag type '{}' in {id}",
            String::from_utf8_lossy(type_name)
        );
        return false;
    }
    at += nl + 1;
    if !(at + 4 < data.len() && data[at..].starts_with(b"tag ")) {
        return false;
    }
    at += 4;
    data[at..].contains(&b'\n')
}

pub(super) fn strict_severity(msg: &super::fsck::Msg) -> super::fsck::Severity {
    use super::fsck::Severity;
    match msg.default {
        Severity::Warn => Severity::Error,
        other => other,
    }
}

/// `fsck_walk_{commit,tree,tag}` (fsck.c): the objects `obj` links to, each with
/// the type the link gives it. `false` is the walk's `-1`, which
/// `sha1_object()` turns into `die(_("Not all child objects of %s are
/// reachable"), …)` (builtin/index-pack.c:958-959).
///
/// The walk runs over the object `parse_object_buffer()` already accepted, not
/// over a fresh parse — a commit's `tree` and `parent` lines are exactly the ones
/// [`parse_commit_buffer`] read, so a commit with no `author` line still links to
/// its tree. A gitlink is skipped: it names a commit in another repository, which
/// `fsck_walk_tree()` never follows.
pub(super) fn collect_links(
    kind: gix::object::Kind,
    data: &[u8],
    id: &ObjectId,
    out: &mut Vec<(ObjectId, gix::object::Kind)>,
    hash: Kind,
) -> bool {
    use gix::object::Kind as ObjKind;
    let hexsz = hash.len_in_hex();
    match kind {
        ObjKind::Commit => {
            // The shape [`parse_commit_buffer`] validated: `tree <hex>\n` then a
            // run of `parent <hex>\n`.
            let Ok(tree) = ObjectId::from_hex(&data[5..5 + hexsz]) else { return true };
            out.push((tree, ObjKind::Tree));
            let parent_entry_len = hexsz + 7;
            let mut at = hexsz + 6;
            while at + parent_entry_len < data.len() && data[at..].starts_with(b"parent ") {
                let Ok(parent) = ObjectId::from_hex(&data[at + 7..at + 7 + hexsz]) else {
                    return true;
                };
                out.push((parent, ObjKind::Commit));
                at += parent_entry_len + 1;
            }
            true
        }
        ObjKind::Tree => {
            // ```c
            // if (init_tree_desc_gently(&desc, &tree->object.oid, tree->buffer, tree->size, 0))
            //         return -1;
            // while (tree_entry_gently(&desc, &entry)) { … }
            // ```
            //
            // `init_tree_desc_gently()` and `update_tree_entry_gently()` print
            // their own diagnostic; only the first of the two ends the walk in
            // failure, because the second just reports end-of-tree.
            let (entries, stop) = super::fsck::tree_entries(data, hexsz);
            let usable = match stop {
                super::fsck::TreeStop::AtInit(msg) => {
                    eprintln!("error: {msg}");
                    return false;
                }
                super::fsck::TreeStop::AtUpdate(msg) => {
                    eprintln!("error: {msg}");
                    entries.len() - 1
                }
                super::fsck::TreeStop::End => entries.len(),
            };
            for entry in &entries[..usable] {
                let oid = ObjectId::from_bytes_or_panic(entry.oid);
                match entry.mode & 0o170000 {
                    // `S_ISGITLINK()` is tested first and is a `continue`.
                    _ if entry.mode == 0o160000 => {}
                    0o040000 => out.push((oid, ObjKind::Tree)),
                    0o100000 | 0o120000 => out.push((oid, ObjKind::Blob)),
                    // `error("in tree %s: entry %s has bad mode %.6o", …)`
                    // returns -1, which ends the walk in failure.
                    _ => {
                        eprintln!(
                            "error: in tree {id}: entry {} has bad mode {:06o}",
                            String::from_utf8_lossy(entry.name),
                            entry.mode
                        );
                        return false;
                    }
                }
            }
            true
        }
        ObjKind::Tag => {
            // `options->walk(tag->tagged, OBJ_ANY, …)`: the tagged object carries
            // the type the `type ` line named, which [`parse_tag_buffer`] already
            // accepted.
            let Some(nl) = data[hexsz + 8..].iter().position(|&b| b == b'\n') else {
                return true;
            };
            let target_kind = match &data[hexsz + 13..hexsz + 8 + nl] {
                b"blob" => ObjKind::Blob,
                b"tree" => ObjKind::Tree,
                b"commit" => ObjKind::Commit,
                _ => ObjKind::Tag,
            };
            let Ok(target) = ObjectId::from_hex(&data[7..7 + hexsz]) else { return true };
            out.push((target, target_kind));
            true
        }
        ObjKind::Blob => true,
    }
}

/// Reject the flags stock git implements that this port does not.
///
/// Called only after every check git performs first has passed, so a terse
/// refusal here can never hide an error git would have reported instead. Each
/// message names the flag and why it is not honoured; none of these are
/// silently ignored, which would turn a wrong answer into an apparent success.
fn reject_unported(opts: &Opts) -> Result<()> {
    if let Some(list) = &opts.msg_types {
        bail!(
            "unsupported fsck severity list {list:?} \
             (the checks run at git's defaults; per-message severities are not honoured)"
        );
    }
    if opts.pack_header {
        bail!("unsupported flag \"--pack_header\" (internal fetch fast-path is not ported)");
    }
    // `sha1` and `sha256` are the two `hash_algo_by_name()` accepts, and
    // [`Opts::object_hash`] resolves either into the `gix_hash::Kind` every
    // pack read and write below is parameterized on. Anything else names no
    // algorithm at all.
    if let Some(fmt) = &opts.object_format {
        if fmt.parse::<Kind>().is_err() {
            anyhow::bail!("unsupported object format {fmt:?}");
        }
    }
    Ok(())
}

/// Whether a `.rev` must be produced: the explicit flag wins, otherwise
/// `pack.writeReverseIndex`, which git defaults to true.
fn want_rev_index(opts: &Opts) -> bool {
    if let Some(explicit) = opts.rev_index {
        return explicit;
    }
    crate::setup::discover()
        .ok()
        .and_then(|repo| repo.config_snapshot().boolean("pack.writeReverseIndex"))
        .unwrap_or(true)
}

/// Give every `.idx` under `pack_dir` the `.rev` file git's `index-pack` would
/// have written beside it.
///
/// git indexes a fetched pack with `index-pack`, which writes the reverse index
/// whenever `pack.writeReverseIndex` allows it (the default). gitoxide's fetch
/// writes the pack and its index through `gix-pack`, which has no reverse-index
/// writer at all, so a clone or fetch that received a pack came out one file
/// short of git's. This fills that gap in after the fetch, for the packs that
/// are missing it; a pack that already has one is left alone.
///
/// Best-effort per pack: a `.rev` that cannot be produced is skipped rather than
/// failing the clone, since git's own `index-pack` treats the reverse index as
/// an accelerator and the repository is complete without it.
pub(super) fn write_missing_rev_indexes(pack_dir: &Path, hash: Kind) {
    let Ok(entries) = fs::read_dir(pack_dir) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().is_none_or(|ext| ext != "idx") || path.with_extension("rev").exists() {
            continue;
        }
        // The trailer of the `.idx` is the checksum of the pack it indexes, which
        // is the id the `.rev` records. Reading it from the index rather than the
        // filename keeps this correct for a pack named any other way.
        let Ok(index) = pack::index::File::at(&path, hash) else {
            continue;
        };
        let _ = write_rev_index(&path, &index.pack_checksum(), hash);
    }
}

/// Write the reverse index for `index_path` per `gitformat-pack(5)`.
///
/// Layout: `RIDX`, version 1, the hash function id (`gitformat-pack(5)`: 1 for
/// SHA-1, 2 for SHA-256), then one 4-byte big-endian index position per object
/// ordered by pack offset, the pack checksum, and a trailer over everything
/// preceding it in that same algorithm. The file lands beside the index with the
/// `.idx` suffix swapped for `.rev`, matching git even under `-o`.
pub(super) fn write_rev_index(index_path: &Path, pack_hash: &ObjectId, hash: Kind) -> Result<()> {
    let index = pack::index::File::at(index_path, hash)?;

    let mut by_offset: Vec<(u64, u32)> = (0..index.num_objects())
        .map(|position| (index.pack_offset_at_index(position), position))
        .collect();
    by_offset.sort_unstable();

    let mut buf = Vec::with_capacity(12 + 4 * by_offset.len() + 2 * hash.len_in_bytes());
    buf.extend_from_slice(b"RIDX");
    buf.extend_from_slice(&1u32.to_be_bytes()); // version
    // `gitformat-pack(5)`'s hash function id, the same mapping
    // `gix-pack`'s own reverse-index writer uses.
    let hash_id: u32 = match hash {
        Kind::Sha1 => 1,
        _ => 2,
    };
    buf.extend_from_slice(&hash_id.to_be_bytes());
    for (_, position) in &by_offset {
        buf.extend_from_slice(&position.to_be_bytes());
    }
    buf.extend_from_slice(pack_hash.as_slice());

    let mut hasher = gix::hash::hasher(hash);
    hasher.update(&buf);
    let checksum = hasher.try_finalize()?;
    buf.extend_from_slice(checksum.as_slice());

    let rev_path = index_path.with_extension("rev");
    let tmp = with_suffix(&rev_path, ".tmp");
    fs::write(&tmp, &buf)?;
    fs::rename(&tmp, &rev_path)?;
    set_read_only(&rev_path)?;
    Ok(())
}

/// Resolver handed to `write_data_iter_to_stream`: the whole pack is held in
/// memory and entries are sliced out of it by byte range.
///
/// The `&Vec<u8>` is load-bearing: the resolver's bound is
/// `for<'r> Fn(EntryRange, &'r R) -> Option<&'r [u8]>`, so the parameter has to
/// name the owned buffer type rather than a slice.
#[allow(clippy::ptr_arg)]
fn slice_of(entry: pack::data::EntryRange, data: &Vec<u8>) -> Option<&[u8]> {
    data.get(entry.start as usize..entry.end as usize)
}

/// `<path><suffix>-<pid>`, used for the sibling temporaries we rename into place.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.to_path_buf().into_os_string();
    name.push(format!("{suffix}-{}", std::process::id()));
    PathBuf::from(name)
}

/// git leaves `.pack`, `.idx` and `.rev` world-readable but immutable (0444).
pub(super) fn set_read_only(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o444))?;
    Ok(())
}

/// `--threads=<n>`; `0` means "pick a sensible number", which is `None` here.
/// `None` is returned when the value does not parse, which git answers with the
/// usage block rather than a fatal.
fn parse_threads(value: &str) -> Option<Option<usize>> {
    let n: usize = value.parse().ok()?;
    Some((n != 0).then_some(n))
}

/// `--index-version=<version>[,<off32-limit>]`.
///
/// Mirrors git's two `strtoul()` calls: the version is read in base 10 and the
/// optional limit in base 0 (so `0x…` is hex and a leading `0` is octal). Any
/// trailing junk, a version above 2, or a limit with bit 31 set is what git
/// answers with `fatal: bad --index-version=<raw>`; `None` reports that here.
fn parse_index_version(rest: &str) -> Option<(u64, Option<u64>)> {
    let (version, tail) = strtoul(rest, 10);
    if version > 2 {
        return None;
    }
    match tail.strip_prefix(',') {
        Some(after) => {
            let (limit, tail) = strtoul(after, 0);
            if !tail.is_empty() || limit & 0x8000_0000 != 0 {
                return None;
            }
            Some((version, Some(limit)))
        }
        None => tail.is_empty().then_some((version, None)),
    }
}

/// Whether `id` — already lowercased by the caller, as `fsck_set_msg_types()`
/// lowercases the token — names a message `parse_msg_id()` knows.
///
/// `prepare_msg_ids()` (`fsck.c:42`) builds its comparison key by lowercasing the
/// `FOREACH_FSCK_MSG_ID` enum name and dropping the underscores, which is exactly
/// the ASCII-lowercase of the camel-cased id [`super::fsck::MSGS`] already
/// carries: `BAD_TREE_SHA1` → `badtreesha1` → `badTreeSha1`. So the table is the
/// single source for both, rather than a second hand-maintained list that can
/// drift from it.
fn is_fsck_msg_id(id: &str) -> bool {
    super::fsck::MSGS.iter().any(|m| m.id.to_ascii_lowercase() == id)
}

/// Whether `id` names a message whose default severity is `FSCK_FATAL`; git
/// refuses to demote one of those to anything other than `error` (`fsck.c:176`).
fn is_fsck_fatal_id(id: &str) -> bool {
    super::fsck::MSGS
        .iter()
        .any(|m| m.default == super::fsck::Severity::Fatal && m.id.to_ascii_lowercase() == id)
}

/// Validate a `--strict=<v>` / `--fsck-objects=<v>` message-type list exactly as
/// git's `fsck_set_msg_types()` → `fsck_set_msg_type()` do, dying (fatal, exit
/// 128) with git's message on the first malformed token.
///
/// git splits the value on space, comma or pipe, skips empty tokens, lowercases
/// the id (the part before the first `=`), and for each token in order:
/// ```text
///   * no `=`                       → `Missing '=': '<id>'`
///   * unknown id                   → `Unhandled message id: <id>`
///   * severity not error/warn/ignore (case-sensitive) → `Unknown fsck message
///     type: '<severity>'`
///   * a `FSCK_FATAL` id set below `error` → `Cannot demote <id> to <severity>`
/// ```
/// A fully valid list returns `Ok`; the flag is still rejected later as
/// unported, but only after every check git performs first has passed.
fn validate_fsck_msg_types(values: &str) -> std::result::Result<(), ExitCode> {
    for token in values.split([' ', ',', '|']) {
        if token.is_empty() {
            continue;
        }
        let Some(eq) = token.find('=') else {
            return Err(fatal(format!("Missing '=': '{}'", token.to_ascii_lowercase())));
        };
        let id = token[..eq].to_ascii_lowercase();
        let severity = &token[eq + 1..];
        if !is_fsck_msg_id(&id) {
            return Err(fatal(format!("Unhandled message id: {id}")));
        }
        if !matches!(severity, "error" | "warn" | "ignore") {
            return Err(fatal(format!("Unknown fsck message type: '{severity}'")));
        }
        if severity != "error" && is_fsck_fatal_id(&id) {
            return Err(fatal(format!("Cannot demote {id} to {severity}")));
        }
    }
    Ok(())
}

/// C's `strtoul` reduced to what `--index-version` needs: returns the parsed
/// value and the unconsumed tail, consuming nothing (and yielding `0`) when no
/// digits follow. Base `0` selects hex for a `0x` prefix, octal for a leading
/// `0`, decimal otherwise. A negative value wraps as C does, which always
/// leaves it above any limit the caller accepts.
fn strtoul(s: &str, base: u32) -> (u64, &str) {
    // `isspace()` in the C locale: space, \t, \n, \v, \f, \r.
    let trimmed = s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, digits_at) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, 1),
        Some(b'+') => (false, 1),
        _ => (false, 0),
    };
    let body = &trimmed[digits_at..];

    // A `0x` prefix counts only when a hex digit follows it; otherwise the `0` is the
    // whole number and the `x` stays in the tail.
    let has_hex_prefix = (body.starts_with("0x") || body.starts_with("0X"))
        && body[2..].starts_with(|c: char| c.is_ascii_hexdigit());
    let (base, body_at) = match base {
        0 if has_hex_prefix => (16, 2),
        0 if body.starts_with('0') => (8, 0),
        0 => (10, 0),
        b => (b, 0),
    };
    let digits = &body[body_at..];

    let end = digits
        .find(|c: char| !c.is_digit(base))
        .unwrap_or(digits.len());
    if end == 0 {
        // No digits at all: nothing was consumed, so `endptr` is the original `s`.
        return (0, s);
    }
    let value = u64::from_str_radix(&digits[..end], base).unwrap_or(u64::MAX);
    let value = if negative { value.wrapping_neg() } else { value };
    (value, &digits[end..])
}

/// `strbuf_humanise_bytes()` from `strbuf.c`, used for the `--max-input-size`
/// fatal's `(%s)`: git's truncating fraction arithmetic and its `>` (not `>=`)
/// unit boundaries, so `1048576` renders as `1024.00 KiB` and `1` as `1 byte`.
fn humanise(bytes: u64) -> String {
    if bytes > 1 << 30 {
        format!(
            "{}.{:02} GiB",
            bytes >> 30,
            (bytes & ((1 << 30) - 1)) / 10_737_419
        )
    } else if bytes > 1 << 20 {
        let x = bytes + 5243; // git's rounding nudge
        format!("{}.{:02} MiB", x >> 20, ((x & ((1 << 20) - 1)) * 100) >> 20)
    } else if bytes > 1 << 10 {
        let x = bytes + 5;
        format!("{}.{:02} KiB", x >> 10, ((x & ((1 << 10) - 1)) * 100) >> 10)
    } else if bytes == 1 {
        "1 byte".to_string()
    } else {
        format!("{bytes} bytes")
    }
}

/// `std::io::Error`'s message without Rust's ` (os error N)` tail, so the
/// `fatal:` line reads exactly as git's `strerror`-based one does.
fn strerror(e: &io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// git's `die()`: the message on stderr behind `fatal: `, exit 128.
fn fatal(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("fatal: {message}");
    ExitCode::from(128)
}

/// git's answer to a missing, duplicated or unrecognised argument: the usage
/// block on stderr, exit 129.
fn usage_error() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(129)
}
