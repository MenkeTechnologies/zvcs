//! `git commit-graph` — manage the serialized commit-graph file.
//!
//! Both subcommands are implemented, including the file format writer.
//!
//! * `git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]`
//!   A port of `graph_verify()` and `verify_commit_graph()`, in
//!   `commit_graph_verify.rs`: opens `<object-dir>/info/commit-graph` (or the
//!   split chain under `<object-dir>/info/commit-graphs/`, whose layers may live in
//!   any source of the object database), loads it with git's own checks and
//!   messages, and compares every commit with the object database. `--shallow`
//!   verifies only the tip file of a split chain. On success stdout is empty and
//!   the exit code is 0. When no commit-graph file exists at all git treats that
//!   as success too, and so does this.
//! * `git commit-graph write [--object-dir <dir>] [--append] [--reachable |
//!   --stdin-packs | --stdin-commits] [--[no-]progress] <split-options>`
//!   Collects the commit set the way git does — from every pack in the object
//!   directory by default, from all refs under `--reachable`, from stdin under
//!   `--stdin-commits` / `--stdin-packs` — closes it over all ancestors, then
//!   serializes `OIDF`/`OIDL`/`CDAT`/`GDA2` (plus `GDO2`, `EDGE`, the
//!   changed-path `BIDX`/`BDAT` pair and, for a layer of a chain, `BASE`) into
//!   `<object-dir>/info/commit-graph`, or under `info/commit-graphs/` for
//!   `--split`. As in git, an empty commit set writes no file and exits 0, and a
//!   successful non-split write removes any existing split chain.
//!
//! `core.commitGraph=false` turns the feature off outright: `write_commit_graph()`
//! opens with that check, so a `write` under it warns `attempting to write a
//! commit-graph, but 'core.commitGraph' is disabled`, leaves the object
//! directory untouched, and still exits 0. The key defaults to true.
//!
//! `commitGraph.generationVersion` selects the generation-number version, as in
//! git: value 2 (git's default, and the value used when the key is unset) writes
//! the corrected-commit-date `GDA2` chunk (plus `GDO2` on overflow); any other
//! value — 0, 1, 3, negatives — keeps only the topological level already stored
//! in the `CDAT` generation bits and omits the corrected-date chunks. git gates
//! this on the value being exactly 2, and a non-numeric value is fatal.
//!
//! `--changed-paths` writes the changed-path Bloom filters: for each commit, the
//! paths it changed against its first parent — plus every leading directory of
//! each — hashed by [`gix::commitgraph::bloom`], a port of git's `bloom.c`, into
//! the `BIDX` offset table and the `BDAT` filter data. Four keys steer them, as
//! in git: `commitGraph.changedPaths` turns them on without the flag,
//! `commitGraph.changedPathsVersion` (-1, 0, 1 or 2) picks which murmur3 hashes
//! them and, at 0, refuses to read existing ones at all,
//! `commitGraph.readChangedPaths` is the deprecated boolean spelling of that
//! last behavior, and `commitGraph.maxNewFilters` bounds how many filters one
//! write may compute. A write that neither asks for filters nor forbids them
//! keeps whatever the graph it replaces already had.
//!
//! The vendored `gix-commitgraph` writes nothing (`src/{init,access,verify}.rs`,
//! `src/file/`, plus the `bloom` port it gained for the filters above), so the
//! serializer here is written against git's
//! `commit-graph-format.txt` layout and validated against files produced by
//! stock git: header `CGPH`, version 1, `<hash-version>`, `<chunk-count>`,
//! `<base-graph-count>`; a chunk lookup of `(id, u64 offset)` pairs terminated
//! by a zero id; `CDAT` entries of `<tree><parent1><parent2><generation<<34 |
//! committer-date>`; `NO_PARENT` = `0x70000000`; the extra-edge marker and the
//! last-extra-edge marker both `0x80000000`; `GDA2` holding the corrected
//! commit date *offset* per commit.
//!
//! `--split` writes a *chain*: every layer lives at
//! `info/commit-graphs/graph-<checksum>.graph` and `commit-graph-chain` names
//! them bottom-first, one checksum per line. Into an object directory that has
//! no graph the chain is one layer, whose bytes are exactly the single-file
//! graph's — verified byte-for-byte against git 2.55.0 — and only the naming
//! differs.
//!
//! Over a graph that *does* exist, the write reproduces
//! `split_graph_merge_strategy()` (commit-graph.c:2192-2273): the layers that
//! survive underneath the new tip keep their bytes and their positions, the new
//! tip holds only the commits none of them already carries, its header records
//! how many layers it sits on and a `BASE` chunk names their checksums, and its
//! parent references are positions in the *whole chain* — the surviving layers
//! occupy `0..num_commits_in_base`, the tip's own commits follow. The three
//! strategies differ only in how many layers survive: the default merges a layer
//! into the tip while `layer.num_commits <= size_multiple * new_commits` (or
//! while `max_commits` is exceeded), `--split=no-merge` merges none, and
//! `--split=replace` merges all of them into a single layer.
//!
//! A non-split write still supersedes a chain: it writes `info/commit-graph` and
//! removes `info/commit-graphs/`, as git does.
//!
//! A layer the merge strategy dropped is unlinked once it is older than `--expire-time`, which
//! defaults to the time of the write (`expire_commit_graphs()`).
//!
//! `write` emits no progress. `verify` draws git's `Verifying commits in commit
//! graph` meter and reports with git's wording; its exit code is
//! `verify_commit_graph()`'s error bits (1 for a mismatch, 2 for a bad checksum
//! alone, 3 for both), 1 when the file fails to load, 128 for `fatal:` and 129
//! for usage errors.

use anyhow::Result;
use gix::hash::ObjectId;
use gix::odb::pack;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[path = "commit_graph_verify.rs"]
pub(super) mod verify_port;

use verify_port::Layer;

/// Top-level usage, byte-for-byte as git 2.55 emits it.
/// `cmd_commit_graph()`'s top-level option table (builtin/commit-graph.c:347),
/// which is `parse_options_concat(builtin_commit_graph_options, common_opts)`.
///
/// The two `OPT_SUBCOMMAND` entries carry no long *option* name — `parse_long_opt()`
/// skips `OPTION_SUBCOMMAND` outright (parse-options.c:542-543) — so `--object-dir`
/// from `common_opts` is the only name this level resolves. The `verify` and `write`
/// tables belong to those subcommands and are reached only after one is named.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "object-dir",                  neg: true,  arg: super::Arg::Required },
];

const TOP_USAGE: &str = "\
usage: git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]
   or: git commit-graph write [--object-dir <dir>] [--append]
                              [--split[=<strategy>]] [--reachable | --stdin-packs | --stdin-commits]
                              [--changed-paths] [--[no-]max-new-filters <n>] [--[no-]progress]
                              <split-options>

    --[no-]object-dir <dir>
                          the object directory to store the graph

";

/// `git commit-graph verify -h`.
const VERIFY_USAGE: &str = "\
usage: git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]

    --[no-]object-dir <dir>
                          the object directory to store the graph
    --[no-]shallow        if the commit-graph is split, only verify the tip file
    --[no-]progress       force progress reporting

";

/// `git commit-graph write -h`.
const WRITE_USAGE: &str = "\
usage: git commit-graph write [--object-dir <dir>] [--append]
                              [--split[=<strategy>]] [--reachable | --stdin-packs | --stdin-commits]
                              [--changed-paths] [--[no-]max-new-filters <n>] [--[no-]progress]
                              <split-options>

    --[no-]object-dir <dir>
                          the object directory to store the graph
    --[no-]reachable      start walk at all refs
    --[no-]stdin-packs    scan pack-indexes listed by stdin for commits
    --[no-]stdin-commits  start walk at commits listed by stdin
    --[no-]append         include all commits already in the commit-graph file
    --[no-]changed-paths  enable computation for changed paths
    --split[=...]         allow writing an incremental commit-graph file
    --[no-]max-commits <n>
                          maximum number of commits in a non-base split commit-graph
    --[no-]size-multiple <n>
                          maximum ratio between two levels of a split commit-graph
    --[no-]expire-time <expiry-date>
                          only expire files older than a given date-time
    --[no-]max-new-filters ...
                          maximum number of changed-path Bloom filters to compute
    --[no-]progress       force progress reporting

";

// Format constants, mirroring `gix_commitgraph::file` (which keeps them private)
// and git's `commit-graph.h`.
const SIGNATURE: &[u8; 4] = b"CGPH";
const HEADER_LEN: usize = 8;
const CHUNK_LOOKUP_ENTRY_LEN: usize = 12;
const FAN_LEN: usize = 256;
const NO_PARENT: u32 = 0x7000_0000;
const EXTENDED_EDGES_MASK: u32 = 0x8000_0000;
const LAST_EXTENDED_EDGE_MASK: u32 = 0x8000_0000;
/// Generation numbers are stored in the top 30 bits of the `CDAT` date word.
const GENERATION_MAX: u64 = 0x3FFF_FFFF;
/// Committer dates occupy the low 34 bits of that same word.
const DATE_MASK: u64 = 0x0003_FFFF_FFFF;
/// A corrected-date offset wider than this moves into the `GDO2` chunk.
const OFFSET_MAX: u64 = 0x7FFF_FFFF;
/// Set in a `GDA2` slot to mean "the offset lives at this index in `GDO2`".
const OFFSET_OVERFLOW_MASK: u32 = 0x8000_0000;

/// `git commit-graph` — dispatch on the subcommand after the shared options.
///
/// git parses the leading options with `parse_options` in `OPT_SUBCOMMAND`
/// mode: only `--object-dir` is recognised before the subcommand name, anything
/// else is an unknown option, and `--` ends the search without having found a
/// subcommand.
pub fn commit_graph(args: &[String]) -> Result<ExitCode> {
    let mut object_dir: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        // Respell a unique abbreviation as the name it resolves to, so an
        // abbreviation lands on the arm its full spelling lands on.
        let canonical;
        let a = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, TOP_USAGE))
            }
        };
        match a {
            // `--help-all` renders `USAGE_FULL`, identical to the `-h` block:
            // no entry of this table is `PARSE_OPT_HIDDEN`.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(TOP_USAGE));
            }
            // `--` stops option parsing; no subcommand was seen by then.
            "--" => return Ok(usage_error(Some("need a subcommand"), TOP_USAGE)),
            "--object-dir" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(missing_value("object-dir"));
                };
                object_dir = Some(v.clone());
            }
            "--no-object-dir" => object_dir = None,
            "verify" => return verify(&args[i + 1..], object_dir),
            "write" => return write_graph(&args[i + 1..], object_dir),
            s if s.starts_with("--object-dir=") => {
                object_dir = Some(s["--object-dir=".len()..].to_string());
            }
            s if s.starts_with("--") => return Ok(unknown_option(&s[2..], TOP_USAGE)),
            s if s.len() > 1 && s.starts_with('-') => {
                return Ok(unknown_switch(s, TOP_USAGE))
            }
            other => {
                eprint!("error: unknown subcommand: `{other}'\n{TOP_USAGE}");
                return Ok(ExitCode::from(129));
            }
        }
        i += 1;
    }

    Ok(usage_error(Some("need a subcommand"), TOP_USAGE))
}

// --- shared error shapes ---------------------------------------------------

/// parse-options' failure shape: an optional `error: <msg>` line followed by the
/// usage block, both on stderr, exit 129. A stray positional prints usage alone.
fn usage_error(msg: Option<&str>, usage: &str) -> ExitCode {
    match msg {
        Some(m) => eprint!("error: {m}\n{usage}"),
        None => eprint!("{usage}"),
    }
    ExitCode::from(129)
}

fn unknown_option(name: &str, usage: &str) -> ExitCode {
    usage_error(Some(&format!("unknown option `{name}'")), usage)
}

/// The short-option form of the above: git names the offending character, so the
/// second character of the argument is taken rather than a byte slice of it.
fn unknown_switch(arg: &str, usage: &str) -> ExitCode {
    let c = arg.chars().nth(1).unwrap_or('-');
    usage_error(Some(&format!("unknown switch `{c}'")), usage)
}

/// A missing option argument prints no usage block, unlike every other 129 path.
fn missing_value(name: &str) -> ExitCode {
    eprintln!("error: option `{name}' requires a value");
    ExitCode::from(129)
}

fn fatal(msg: &str) -> ExitCode {
    eprintln!("fatal: {msg}");
    ExitCode::from(128)
}

/// `error: <msg>` with exit 1 — git's shape for a bad object fed to `write`.
fn error_exit(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::from(1)
}

/// git's `config_error_nonbool`/`git_config_int` shape for a numeric config
/// value that will not parse: `fatal: bad numeric config value '<raw>' for
/// '<lowercased-key>': <reason>`, exit 128. git reports `out of range` when the
/// magnitude overflows and `invalid unit` otherwise.
fn bad_numeric_config(raw: &str, lowercased_key: &str) -> ExitCode {
    let reason = if is_overflowing_integer(raw) {
        "out of range"
    } else {
        "invalid unit"
    };
    fatal(&format!(
        "bad numeric config value '{raw}' for '{lowercased_key}': {reason}"
    ))
}

/// Whether `raw` is syntactically an integer (optional sign, digits, optional
/// single `k`/`m`/`g`/`t` scale suffix) whose value cannot fit — the only way a
/// well-formed integer still fails to parse, which git reports as `out of range`.
fn is_overflowing_integer(raw: &str) -> bool {
    let digits = match raw.as_bytes().last() {
        Some(c) if matches!(c.to_ascii_lowercase(), b'k' | b'm' | b'g' | b't') => {
            &raw[..raw.len() - 1]
        }
        _ => raw,
    };
    let digits = digits.strip_prefix(['+', '-']).unwrap_or(digits);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Split `--name=value`, returning the value when `arg` names `name`.
fn long_value<'a>(arg: &'a str, name: &str) -> Option<&'a str> {
    arg.strip_prefix("--")
        .and_then(|rest| rest.strip_prefix(name))
        .and_then(|rest| rest.strip_prefix('='))
}

/// git's `OPT_INTEGER` scanner: a decimal number with an optional `k`/`m`/`g`
/// suffix. Only the validity of the value matters here — the values themselves
/// steer split writes, which are not produced.
fn parse_scaled_int(name: &str, raw: &str) -> std::result::Result<i64, ExitCode> {
    let (digits, scale) = match raw.chars().last() {
        Some(c) if matches!(c.to_ascii_lowercase(), 'k' | 'm' | 'g') => (&raw[..raw.len() - 1], true),
        _ => (raw, false),
    };
    let parsed = digits.parse::<i64>().ok();
    let ok = !digits.is_empty() && parsed.is_some() && (!scale || !digits.starts_with('-'));
    if !ok {
        eprintln!("error: option `{name}' expects an integer value with an optional k/m/g suffix");
        return Err(ExitCode::from(129));
    }
    // `OPT_MAGNITUDE` scales by 1024 per suffix step.
    let factor = match raw.chars().last().map(|c| c.to_ascii_lowercase()) {
        Some('k') => 1024,
        Some('m') => 1024 * 1024,
        Some('g') => 1024 * 1024 * 1024,
        _ => 1,
    };
    Ok(parsed.unwrap_or_default().saturating_mul(factor))
}

// --- verify ----------------------------------------------------------------

/// `git commit-graph verify` — read the commit-graph and check it against itself.
fn verify(args: &[String], inherited_object_dir: Option<String>) -> Result<ExitCode> {
    let mut object_dir = inherited_object_dir;
    let mut shallow = false;
    // `opts.progress = isatty(2)` ahead of `parse_options()`
    // (builtin/commit-graph.c:91), so `--[no-]progress` overrides it.
    let mut progress = {
        use std::io::IsTerminal;
        std::io::stderr().is_terminal()
    };
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_opts {
            // `verify` takes no positionals.
            return Ok(usage_error(None, VERIFY_USAGE));
        }
        match a {
            // `--help-all` renders `USAGE_FULL`, identical to the `-h` block:
            // no entry of this subcommand's table is `PARSE_OPT_HIDDEN`.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(VERIFY_USAGE));
            }
            "--" => end_of_opts = true,
            "--object-dir" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(missing_value("object-dir"));
                };
                object_dir = Some(v.clone());
            }
            "--no-object-dir" => object_dir = None,
            "--shallow" => shallow = true,
            "--no-shallow" => shallow = false,
            "--progress" => progress = true,
            "--no-progress" => progress = false,
            s if s.starts_with("--object-dir=") => {
                object_dir = Some(s["--object-dir=".len()..].to_string());
            }
            s if s.starts_with("--") => return Ok(unknown_option(&s[2..], VERIFY_USAGE)),
            s if s.len() > 1 && s.starts_with('-') => {
                return Ok(unknown_switch(s, VERIFY_USAGE))
            }
            _ => return Ok(usage_error(None, VERIFY_USAGE)),
        }
        i += 1;
    }

    // `disable_replace_refs()` in `cmd_commit_graph()` (builtin/commit-graph.c:356): the object
    // database is compared as stored, not through `refs/replace/*`.
    let repo = {
        let mut repo = crate::setup::discover()?;
        repo.objects.ignore_replacements = true;
        repo
    };
    let source = match verify_source(&repo, object_dir.as_deref()) {
        Ok(s) => s,
        Err(code) => return Ok(code),
    };
    let sources = verify_port::odb_sources(&repo);
    Ok(verify_port::graph_verify(&repo, &sources, &source, shallow, progress))
}

/// `odb_find_source_or_die()` for `verify` (builtin/commit-graph.c:102-108): no `--object-dir`
/// is `repo_get_object_directory()`, the first source; otherwise the source the value resolves to,
/// as [`object_directory`] finds it, kept with the spelling git prints it by.
fn verify_source(
    repo: &gix::Repository,
    dir: Option<&str>,
) -> std::result::Result<verify_port::Source, ExitCode> {
    let sources = verify_port::odb_sources(repo);
    let Some(dir) = dir else {
        return Ok(sources.into_iter().next().expect("the primary source"));
    };
    let want = object_dir_realpath(repo, dir)?;
    verify_port::find_source(sources, &want)
        .ok_or_else(|| fatal(&format!("could not find object directory matching {dir}")))
}

// --- write -----------------------------------------------------------------

/// Where the commit set comes from. git allows at most one of these.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Source {
    /// Every commit in every pack of the object directory (git's default).
    Packs,
    /// Every commit reachable from any ref.
    Reachable,
    /// Pack index names on stdin.
    StdinPacks,
    /// Commit ids on stdin.
    StdinCommits,
}

/// `git commit-graph write` — collect commits and serialize the graph file.
fn write_graph(args: &[String], inherited_object_dir: Option<String>) -> Result<ExitCode> {
    let mut object_dir = inherited_object_dir;
    let mut reachable = false;
    let mut stdin_packs = false;
    let mut stdin_commits = false;
    let mut append = false;
    // git's tri-state: `--[no-]changed-paths` always beats
    // `commitGraph.changedPaths`, and "nobody said" additionally means "keep
    // whatever the existing graph already has".
    let mut changed_paths: Option<bool> = None;
    // `--max-new-filters`, defaulting to `commitGraph.maxNewFilters`; git's
    // `opts->max_new_filters`, where a negative value means "no bound".
    let mut max_new_filters: Option<i64> = None;
    let mut split = false;
    // `opts->split_flags` / `opts->max_commits` / `opts->size_multiple`
    // (builtin/commit-graph.c), the three inputs to `split_graph_merge_strategy()`.
    let mut split_flags = SplitFlags::Unspecified;
    let mut max_commits: i64 = 0;
    let mut size_multiple: i64 = 0;
    let mut expire_time: i64 = 0;
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_opts {
            return Ok(usage_error(None, WRITE_USAGE));
        }
        match a {
            // `--help-all` renders `USAGE_FULL`, identical to the `-h` block:
            // no entry of this subcommand's table is `PARSE_OPT_HIDDEN`.
            "-h" | "--help-all" => {
                return Ok(super::show_usage(WRITE_USAGE));
            }
            "--" => end_of_opts = true,
            "--object-dir" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(missing_value("object-dir"));
                };
                object_dir = Some(v.clone());
            }
            "--no-object-dir" => object_dir = None,
            "--reachable" => reachable = true,
            "--no-reachable" => reachable = false,
            "--stdin-packs" => stdin_packs = true,
            "--no-stdin-packs" => stdin_packs = false,
            "--stdin-commits" => stdin_commits = true,
            "--no-stdin-commits" => stdin_commits = false,
            "--append" => append = true,
            "--no-append" => append = false,
            "--changed-paths" => changed_paths = Some(true),
            "--no-changed-paths" => changed_paths = Some(false),
            "--progress" | "--no-progress" => {}
            "--split" => split = true,
            // `--max-new-filters` bounds how many filters one run may compute;
            // git's `--no-max-new-filters` restores the unbounded default.
            "--no-max-new-filters" => max_new_filters = None,
            "--max-new-filters" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(missing_value("max-new-filters"));
                };
                // `write_option_max_new_filters()` reads the value with C `strtol`, so
                // overflow saturates instead of failing and only trailing junk is an
                // error.
                match crate::optint::strtol_all(v) {
                    Some(n) => max_new_filters = Some(n),
                    None => {
                        eprintln!("error: option `max-new-filters' expects a numerical value");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // Split-only knobs: validated, then ignored, exactly as git does for
            // a non-split write.
            "--max-commits" | "--size-multiple" => {
                let name = &a[2..];
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(missing_value(name));
                };
                match parse_scaled_int(name, v) {
                    Ok(n) if name == "max-commits" => max_commits = n,
                    Ok(n) => size_multiple = n,
                    Err(code) => return Ok(code),
                }
            }
            "--no-max-commits" => max_commits = 0,
            "--no-size-multiple" => size_multiple = 0,
            "--no-expire-time" => expire_time = 0,
            "--expire-time" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Ok(missing_value("expire-time"));
                };
                // `OPT_EXPIRY_DATE` (parse-options-cb.c:45) is `parse_expiry_date()`.
                match crate::date::parse_expiry_date(v) {
                    Some(at) => expire_time = at,
                    None => return Ok(fatal(&format!("malformed expiration date '{v}'"))),
                }
            }
            s if s.starts_with("--object-dir=") => {
                object_dir = Some(s["--object-dir=".len()..].to_string());
            }
            s if s.starts_with("--split=") => {
                split = true;
                split_flags = match &s["--split=".len()..] {
                    "no-merge" => SplitFlags::MergeProhibited,
                    "replace" => SplitFlags::Replace,
                    strategy => {
                        return Ok(fatal(&format!("unrecognized --split argument, {strategy}")))
                    }
                };
            }
            s if long_value(s, "max-new-filters").is_some() => {
                let v = long_value(s, "max-new-filters").unwrap_or_default();
                // `write_option_max_new_filters()` reads the value with C `strtol`, so
                // overflow saturates instead of failing and only trailing junk is an
                // error.
                match crate::optint::strtol_all(v) {
                    Some(n) => max_new_filters = Some(n),
                    None => {
                        eprintln!("error: option `max-new-filters' expects a numerical value");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            s if long_value(s, "max-commits").is_some() => {
                let v = long_value(s, "max-commits").unwrap_or_default();
                match parse_scaled_int("max-commits", v) {
                    Ok(n) => max_commits = n,
                    Err(code) => return Ok(code),
                }
            }
            s if long_value(s, "size-multiple").is_some() => {
                let v = long_value(s, "size-multiple").unwrap_or_default();
                match parse_scaled_int("size-multiple", v) {
                    Ok(n) => size_multiple = n,
                    Err(code) => return Ok(code),
                }
            }
            s if long_value(s, "expire-time").is_some() => {
                let v = long_value(s, "expire-time").unwrap_or_default();
                // `OPT_EXPIRY_DATE` (parse-options-cb.c:45) is `parse_expiry_date()`.
                match crate::date::parse_expiry_date(v) {
                    Some(at) => expire_time = at,
                    None => return Ok(fatal(&format!("malformed expiration date '{v}'"))),
                }
            }
            s if s.starts_with("--") => return Ok(unknown_option(&s[2..], WRITE_USAGE)),
            s if s.len() > 1 && s.starts_with('-') => {
                return Ok(unknown_switch(s, WRITE_USAGE))
            }
            _ => return Ok(usage_error(None, WRITE_USAGE)),
        }
        i += 1;
    }

    if usize::from(reachable) + usize::from(stdin_packs) + usize::from(stdin_commits) > 1 {
        return Ok(fatal(
            "use at most one of --reachable, --stdin-commits, or --stdin-packs",
        ));
    }

    // `cmd_commit_graph()` calls `disable_replace_refs()` before anything else,
    // so the graph records the parents each commit's own bytes name rather than
    // the ones `refs/replace/*` would substitute — and, as a side effect, makes
    // `commit_graph_compatible()`'s replace test unreachable for this command.
    let repo = {
        let mut repo = crate::setup::discover()?;
        repo.objects.ignore_replacements = true;
        repo
    };

    // `commitGraph.generationVersion` selects the generation-number version.
    // Version 2 (git's default) additionally records the corrected commit date
    // in the `GDA2` chunk (and `GDO2` on overflow); version 1 stores only the
    // topological level, which already lives in the `CDAT` generation bits, so
    // the corrected-date chunks are omitted. git gates this on the value being
    // exactly 2: 0, 1, 3 and negatives all drop the chunk, an absent key means
    // 2, and a non-numeric value is fatal.
    let mut write_generation_data = match repo
        .config_snapshot()
        .try_integer("commitGraph.generationVersion")
    {
        Ok(v) => v.unwrap_or(2) == 2,
        Err(_) => {
            let raw = repo
                .config_snapshot()
                .string("commitGraph.generationVersion")
                .map(|v| v.to_string())
                .unwrap_or_default();
            return Ok(bad_numeric_config(&raw, "commitgraph.generationversion"));
        }
    };

    // `commitGraph.readChangedPaths` is the deprecated spelling: true means
    // `changedPathsVersion = -1`, false means `0`, and an explicit
    // `changedPathsVersion` wins over either. git resolves both in
    // `prepare_repo_settings()`.
    let read_changed_paths = repo
        .config_snapshot()
        .boolean("commitGraph.readChangedPaths")
        .unwrap_or(true);
    let changed_paths_version = match repo
        .config_snapshot()
        .try_integer("commitGraph.changedPathsVersion")
    {
        Ok(Some(v)) => v,
        Ok(None) => {
            if read_changed_paths {
                -1
            } else {
                0
            }
        }
        Err(_) => {
            let raw = repo
                .config_snapshot()
                .string("commitGraph.changedPathsVersion")
                .map(|v| v.to_string())
                .unwrap_or_default();
            return Ok(bad_numeric_config(&raw, "commitgraph.changedpathsversion"));
        }
    };

    let target = match verify_source(&repo, object_dir.as_deref()) {
        Ok(p) => p,
        Err(code) => return Ok(code),
    };

    // `write_commit_graph()`'s first act is to refuse outright when the feature
    // is switched off, so `-c core.commitGraph=false commit-graph write` warns,
    // leaves the object directory untouched, and still succeeds. The default is
    // on (`prepare_repo_settings()` reads it with a fallback of 1).
    if !repo
        .config_snapshot()
        .boolean("core.commitGraph")
        .unwrap_or(true)
    {
        eprintln!(
            "warning: attempting to write a commit-graph, but 'core.commitGraph' is disabled"
        );
        return Ok(ExitCode::SUCCESS);
    }

    // `if (!commit_graph_compatible(r)) return 0;` (commit-graph.c:2586-2587) — nothing written, no
    // diagnostic, exit 0. `cmd_commit_graph()` has already called `disable_replace_refs()` by then,
    // so only a graft file or a shallow boundary can trip it here.
    if commit_graph_incompatible(&repo) {
        return Ok(ExitCode::SUCCESS);
    }

    // git's `write_commit_graph()` refuses to write at all — not just to write
    // filters — when the version is outside the range it understands, and warns
    // rather than failing.
    if !(-1..=2).contains(&changed_paths_version) {
        eprintln!(
            "warning: attempting to write a commit-graph, but \
             'commitGraph.changedPathsVersion' ({changed_paths_version}) is not supported"
        );
        return Ok(ExitCode::SUCCESS);
    }

    // `--max-new-filters` beats `commitGraph.maxNewFilters`, which git reads as
    // the option's default in `git_commit_graph_write_config()`.
    if max_new_filters.is_none() {
        match repo.config_snapshot().try_integer("commitGraph.maxNewFilters") {
            Ok(v) => max_new_filters = v,
            Err(_) => {
                let raw = repo
                    .config_snapshot()
                    .string("commitGraph.maxNewFilters")
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                return Ok(bad_numeric_config(&raw, "commitgraph.maxnewfilters"));
            }
        }
    }

    // `prepare_commit_graph(ctx.r)` (commit-graph.c:2608): the graph of the first source that has
    // one, which an alternate may be, with the loader's diagnostics.
    let mut layers = match verify_port::prepare_commit_graph(&repo) {
        Ok(layers) => layers,
        Err(msg) => return Ok(fatal(&msg)),
    };
    let existing = open_layers(&layers);
    if existing.is_none() {
        layers.clear();
    }

    // `if (g && g->bloom_filter_settings)` (commit-graph.c:2614-2626) asks the tip layer.
    let inherited = layers.last().and_then(|tip| tip.bloom);
    let write_changed_paths = match changed_paths {
        Some(explicit) => explicit,
        None => {
            repo.config_snapshot()
                .boolean("commitGraph.changedPaths")
                .unwrap_or(false)
                || inherited.is_some()
        }
    };

    // git only propagates the hash version from the old graph when nothing
    // asked for one, but always inherits the sizing so that the filters already
    // on disk and the ones about to be written can share a chunk.
    let mut bloom_settings = gix::commitgraph::bloom::Settings::default();
    if write_changed_paths {
        let mut hash_version = changed_paths_version;
        if let Some((old_version, num_hashes, bits_per_entry)) = inherited {
            if hash_version == -1 {
                hash_version = i64::from(old_version);
            }
            bloom_settings.bits_per_entry = bits_per_entry;
            bloom_settings.num_hashes = num_hashes;
        }
        // git's final clamp: only 2 means version 2, and -1 or 0 both settle on
        // 1, which is what an unconfigured repository writes.
        bloom_settings.hash_version = if hash_version == 2 { 2 } else { 1 };
    }

    let source = if reachable {
        Source::Reachable
    } else if stdin_packs {
        Source::StdinPacks
    } else if stdin_commits {
        Source::StdinCommits
    } else {
        Source::Packs
    };
    // `ctx.order_by_pack` (commit-graph.c:2658-2672).
    let order_by_pack = matches!(source, Source::Packs | Source::StdinPacks);

    // `if (ctx.append && g)` (commit-graph.c:2649-2656): the tip layer's own commits.
    let mut oids: Vec<ObjectId> = Vec::new();
    if append {
        if let Some(tip) = layers.last().and_then(|tip| gix::commitgraph::File::at(&tip.filename).ok()) {
            oids.extend(tip.iter_ids().map(ToOwned::to_owned));
        }
    }
    let seeds = match collect_seeds(&repo, &target, source) {
        Ok(s) => s,
        Err(code) => return Ok(code),
    };
    // `commit_pos` (commit-graph.c:1523): the order the packs were read in.
    let pack_order: HashMap<ObjectId, usize> = match order_by_pack {
        true => seeds.iter().enumerate().map(|(i, id)| (*id, i)).collect(),
        false => HashMap::new(),
    };
    oids.extend(seeds);

    let odb = Odb { repo: &repo, graph: existing.as_ref() };
    let replace = split && split_flags == SplitFlags::Replace;
    let mut entries = match close_reachable(&odb, oids, split, replace) {
        Ok(e) => e,
        Err(code) => return Ok(code),
    };

    // `if (!ctx.commits.nr && !replace) goto cleanup;` (commit-graph.c:2684): nothing new to
    // record leaves every file as it was found.
    if entries.is_empty() && !replace {
        return Ok(ExitCode::SUCCESS);
    }

    // `split_graph_merge_strategy()` picks how many of the layers stay underneath the new tip, and
    // `merge_commit_graphs()` folds the others into it.
    let mut kept = 0;
    if split {
        kept = surviving_layers(&layers, &target.real, split_flags, size_multiple, max_commits, entries.len());
        if let Some(top) = kept.checked_sub(1) {
            write_generation_data = layers[top].has_generation_chunk;
        }
    }
    let base = Base::open(&layers[..kept], existing.as_ref());
    if split && !replace {
        if let Some(graph) = existing.as_ref() {
            merge_commit_graphs(&repo, graph, base.as_ref().map_or(0, |b| b.num_commits), &mut entries);
        }
    }

    let parents = match parent_positions(&entries, base.as_ref()) {
        Ok(p) => p,
        Err(missing) => return Ok(error_exit(&format!("commit has parent {missing} outside the graph"))),
    };
    // `compute_topological_levels()` and `compute_generation_numbers()` (commit-graph.c:2698-2700).
    let level = match generations(&odb, &entries, &parents, base.as_ref(), Generation::TopologicalLevel) {
        Ok(level) => level,
        Err(code) => return Ok(code),
    };
    let corrected = match write_generation_data {
        true => {
            // `ctx->trust_generation_numbers` (commit-graph.c:1765-1771).
            if existing.as_ref().is_some_and(|graph| !graph.has_generation_data()) {
                for entry in &entries {
                    if let Err(code) = parse_again(&odb, entry) {
                        return Ok(code);
                    }
                }
            }
            match generations(&odb, &entries, &parents, base.as_ref(), Generation::CorrectedDate) {
                Ok(corrected) => Some(corrected),
                Err(code) => return Ok(code),
            }
        }
        false => None,
    };

    // The filters must line up with the entries as they will be stored, and
    // `serialize` writes them in the order it is given, so they are computed
    // against the same slice.
    let filters = if write_changed_paths {
        // `commit_pos_cmp()` or `commit_gen_cmp()` (commit-graph.c:1844-1847).
        let mut order: Vec<usize> = (0..entries.len()).collect();
        if order_by_pack {
            order.sort_by_key(|&i| pack_order.get(&entries[i].id).copied().unwrap_or(0));
        } else {
            order.sort_by_key(|&i| (corrected.as_ref().map_or(0, |c| c[i]), entries[i].time));
        }
        let stored = StoredFilters { layers: &layers, graph: existing.as_ref() };
        match compute_bloom_filters(&repo, &entries, &order, &bloom_settings, &stored, max_new_filters) {
            Ok(filters) => Some(filters),
            Err(code) => return Ok(code),
        }
    } else {
        None
    };

    let out = GraphWriter {
        odb: &odb,
        target: &target,
        shared: super::update_server_info::shared_repository(&repo),
        expire_time,
    };
    let bytes = || {
        // `write_graph_chunk_data()` (commit-graph.c:1231-1233) parses without the graph, which
        // reads again what came out of one (`repo_parse_commit_no_graph()`, commit.h:108-122).
        for entry in entries.iter_mut().filter(|e| !e.parsed || e.from_graph) {
            *entry = odb
                .read(entry.id, false)?
                .ok_or_else(|| fatal(&format!("unable to parse commit {}", entry.id)))?;
        }
        let parents = parent_positions(&entries, base.as_ref())
            .map_err(|missing| error_exit(&format!("commit has parent {missing} outside the graph")))?;
        serialize(
            repo.object_hash(),
            &entries,
            &parents,
            &level,
            corrected.as_deref(),
            filters.as_ref().map(|f| (f.as_slice(), &bloom_settings)),
            base.as_ref(),
        )
    };
    let written = match split {
        true => out.write_split(bytes, &layers, kept),
        false => out.write_single(bytes),
    };
    Ok(written.err().unwrap_or(ExitCode::SUCCESS))
}

/// `enum commit_graph_split_flags` (commit-graph.h): which layers a `--split`
/// write is allowed to fold into its new tip.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitFlags {
    /// Plain `--split`: merge while the size heuristic says to.
    Unspecified,
    /// `--split=no-merge`: keep every layer, always add one.
    MergeProhibited,
    /// `--split=replace`: fold the whole chain into a single layer.
    Replace,
}

/// The layers [`verify_port::prepare_commit_graph`] checked, opened for lookups.
fn open_layers(layers: &[Layer]) -> Option<gix::commitgraph::Graph> {
    let files: Option<Vec<_>> = layers.iter().map(|l| gix::commitgraph::File::at(&l.filename).ok()).collect();
    gix::commitgraph::Graph::new(files?).ok()
}

/// `split_graph_merge_strategy()` (commit-graph.c:2282-2344), reduced to how many of the bottom
/// layers stay underneath the new tip: `ctx->num_commit_graphs_after - 1`.
///
/// A layer of another object directory is never folded into this one's tip, and the single
/// `info/commit-graph` of an alternate cannot serve as a base, since a chain names its layers
/// `graph-<hash>.graph`: its commits are written again.
fn surviving_layers(
    layers: &[Layer],
    target: &Path,
    flags: SplitFlags,
    size_multiple: i64,
    max_commits: i64,
    new_commits: usize,
) -> usize {
    if flags == SplitFlags::Replace {
        return 0;
    }
    // git's `size_mult` defaults to 2 and `max_commits` to "no bound".
    let size_mult = if size_multiple > 0 { size_multiple } else { 2 };
    let mut num_commits = new_commits as i64;
    let mut kept = layers.len();
    while flags == SplitFlags::Unspecified && kept > 0 {
        let g = &layers[kept - 1];
        let small = i64::from(g.num_commits) <= size_mult.saturating_mul(num_commits);
        if !(small || (max_commits != 0 && num_commits > max_commits)) || g.objdir != target {
            break;
        }
        num_commits += i64::from(g.num_commits);
        kept -= 1;
    }
    let foreign_single =
        |g: &Layer| g.objdir != target && g.filename == g.objdir.join("info").join("commit-graph");
    if kept == 1 && foreign_single(&layers[0]) {
        kept = 0;
    }
    kept
}

/// `merge_commit_graphs()` (commit-graph.c:2372-2477): every commit of the layers from chain
/// position `from` up joins the commits being written, "only … if they still exist in the repo".
fn merge_commit_graphs(repo: &gix::Repository, graph: &gix::commitgraph::Graph, from: u32, entries: &mut Vec<Entry>) {
    let held: HashSet<ObjectId> = entries.iter().map(|e| e.id).collect();
    let before = entries.len();
    for pos in from..graph.num_commits() {
        let commit = graph.commit_at(gix::commitgraph::Position(pos));
        if held.contains(commit.id()) || !repo.has_object(commit.id()) {
            continue;
        }
        entries.extend(Entry::from_graph(graph, commit));
    }
    if entries.len() != before {
        entries.sort_by_key(|e| e.id);
        entries.dedup_by_key(|e| e.id);
    }
}

/// The surviving layers, read for the three facts the new tip needs from them:
/// where a commit sits in the whole chain, and the two generation numbers a
/// child inherits across the layer boundary.
struct Base<'a> {
    /// Checksums bottom-first — the `BASE` chunk and the chain file's head.
    checksums: Vec<ObjectId>,
    /// Commits below the tip; the tip's first commit takes this position.
    num_commits: u32,
    graph: &'a gix::commitgraph::Graph,
    /// `g->read_generation_data`, which one layer without `GDA2` clears for the whole chain
    /// (`validate_mixed_generation_chain()`, commit-graph.c:524-543).
    read_generation_data: bool,
}

impl<'a> Base<'a> {
    /// `None` when nothing survives, which is every non-split write and the first
    /// layer of a chain.
    fn open(surviving: &[Layer], graph: Option<&'a gix::commitgraph::Graph>) -> Option<Self> {
        let graph = graph.filter(|_| !surviving.is_empty())?;
        Some(Base {
            checksums: surviving.iter().map(|l| l.oid).collect(),
            num_commits: surviving.iter().map(|l| l.num_commits).sum(),
            graph,
            read_generation_data: graph.has_generation_data(),
        })
    }

    /// The chain position of `id`, or `None` when no surviving layer holds it.
    ///
    /// The surviving layers are a *prefix* of the chain the graph was opened
    /// from, so a position below `num_commits` is exactly a surviving one.
    fn position(&self, id: &ObjectId) -> Option<u32> {
        let pos = self.graph.lookup(id)?;
        (pos.0 < self.num_commits).then_some(pos.0)
    }

    /// The generation `fill_commit_graph_info()` (commit-graph.c:896-940) gives the chain position
    /// `pos`: the topological level, or the corrected commit date where the chain's can be read.
    fn generation(&self, pos: u32, which: Generation) -> u64 {
        let commit = self.graph.commit_at(gix::commitgraph::Position(pos));
        match which {
            Generation::CorrectedDate if self.read_generation_data => {
                commit.corrected_commit_date().unwrap_or_else(|| commit.committer_timestamp())
            }
            _ => u64::from(commit.generation()),
        }
    }
}

/// The half of git's `commit_graph_compatible()` that no `disable_replace_refs()`
/// can clear: a graft file or a shallow boundary.
///
/// ```c
/// static int commit_graph_compatible(struct repository *r)
/// {
///         if (replace_refs_enabled(r)) {
///                 prepare_replace_object(r);
///                 if (hashmap_get_size(&r->objects->replace_map->map))
///                         return 0;
///         }
///         prepare_commit_graft(r);
///         if (r->parsed_objects &&
///             (r->parsed_objects->grafts_nr || r->parsed_objects->substituted_parent))
///                 return 0;
///         if (is_repository_shallow(r))
///                 return 0;
///         return 1;
/// }
/// ```
///
/// The reason is the same for all three: the graph stores each commit's parents
/// as positions in the file, so a parent list that the object's own bytes do not
/// carry — grafted, replaced, or cut off by `.git/shallow` — would be baked in
/// and then read back by commands that had those substitutions switched off.
///
/// The replace test is left to callers, because it is the one that differs
/// between them: `git commit-graph write` disables replacement first and so
/// always passes it, while `gc` does not and so must ask
/// [`replacements_in_use`] itself.
///
/// `prepare_commit_graft()` is the read that prints the `info/grafts`
/// deprecation advice and the `bad graft data` errors, so a write in a grafted
/// repository prints them and then writes nothing. `grafts_nr` counts what
/// parsed, not the file's size: a graft file of comments and blank lines leaves
/// the table empty and the graph is written. `is_repository_shallow()`
/// (shallow.c:62-90) is a successful `fopen()` of `shallow`, so an empty file
/// still makes the repository shallow.
pub(crate) fn commit_graph_incompatible(repo: &gix::Repository) -> bool {
    // An empty `--shallow-file ""` names no file (shallow.c:76), which joined onto
    // the common directory would otherwise open the directory itself.
    let shallow = repo.shallow_file();
    !repo.commit_grafts().is_empty() || (shallow != repo.common_dir() && std::fs::File::open(&shallow).is_ok())
}

/// Whether `refs/replace/*` is both enabled and non-empty, which is git's
/// `replace_refs_enabled(r) && hashmap_get_size(&r->objects->replace_map->map)`.
///
/// The enable half is `setup_git_env()`'s: `GIT_NO_REPLACE_OBJECTS` in the
/// environment (tested for presence, so an empty value still disables) or
/// `core.useReplaceRefs=false`. The non-empty half is the ref namespace, which
/// is where the map is built from.
pub(crate) fn replacements_in_use(repo: &gix::Repository) -> bool {
    if std::env::var_os("GIT_NO_REPLACE_OBJECTS").is_some() {
        return false;
    }
    if repo.config_snapshot().boolean("core.useReplaceRefs") == Some(false) {
        return false;
    }
    repo.references()
        .ok()
        .and_then(|p| p.prefixed("refs/replace/").ok().map(|mut it| it.next().is_some()))
        .unwrap_or(false)
}

/// The bloom filters of the loaded chain, as `load_bloom_filter_from_graph()` finds them.
struct StoredFilters<'a> {
    layers: &'a [Layer],
    graph: Option<&'a gix::commitgraph::Graph>,
}

impl StoredFilters<'_> {
    /// The non-empty filter stored for `id` and the hash version it was built with. A layer whose
    /// settings were refused, or not read at all under version 0, has none.
    fn get(&self, id: ObjectId) -> Option<(gix::commitgraph::bloom::Filter, u32)> {
        let graph = self.graph?;
        let pos = graph.lookup(id)?;
        let mut end = 0;
        let layer = self.layers.iter().find(|l| {
            end += l.num_commits;
            pos.0 < end
        })?;
        let (version, ..) = layer.bloom?;
        let filter = graph.bloom_filter_at(pos)?;
        (!filter.data.is_empty()).then_some((filter, version))
    }
}

/// A changed-path Bloom filter for every entry, in the order `serialize` will
/// store them; git's `compute_bloom_filters()`.
///
/// A commit's filter holds the paths it changed against its first parent, or
/// against the empty tree when it is a root — git's `diff_tree_oid(NULL, ...)`.
/// Rename detection is off and the diff is recursive, which is what
/// `get_or_compute_bloom_filter()` sets up, because a filter is about paths and
/// not about what happened to them.
///
/// `max_new_filters` bounds how many filters one run may *compute*, and git
/// spends that budget in `order`. A commit left unfiltered when the budget runs
/// out is stored with a length of zero, which is how the format says "this
/// commit has no filter": a reader sees an empty range and falls back to a real
/// tree diff, and a later write computes it.
fn compute_bloom_filters(
    repo: &gix::Repository,
    entries: &[Entry],
    order: &[usize],
    settings: &gix::commitgraph::bloom::Settings,
    stored: &StoredFilters<'_>,
    max_new_filters: Option<i64>,
) -> std::result::Result<Vec<gix::commitgraph::bloom::Filter>, ExitCode> {
    use gix::commitgraph::bloom;

    // A negative bound is git's "no bound at all"; an absent one likewise,
    // since `commitGraph.maxNewFilters` and `--max-new-filters` share this.
    let budget = match max_new_filters {
        Some(n) if n >= 0 => n as usize,
        _ => usize::MAX,
    };
    let upgrades = crate::setup::git_env_bool("GIT_TEST_UPGRADE_BLOOM_FILTERS", true);
    let mut high_bit = HashMap::new();
    let mut computed = 0usize;
    let mut out = vec![bloom::Filter { data: Vec::new() }; entries.len()];
    for &i in order {
        let entry = &entries[i];
        let may_compute = computed < budget;
        // bloom.c:468-484.
        if let Some((filter, version)) = stored.get(entry.id) {
            if version == settings.hash_version {
                out[i] = filter;
                continue;
            }
            // `upgrade_filter()` (bloom.c:408-422): the two hash versions only differ on paths with
            // a high bit, so a filter over none of those is good for either.
            if may_compute
                && upgrades
                && !commit_has_high_bit_paths(repo, entry.id, &mut high_bit)
                && !entry.parents.first().is_some_and(|p| commit_has_high_bit_paths(repo, *p, &mut high_bit))
            {
                out[i] = filter;
                continue;
            }
        }
        if !may_compute {
            continue;
        }
        computed += 1;
        let max = settings.max_changed_paths as usize;
        let old = match entry.parents.first() {
            Some(parent) => Some(root_tree(repo, *parent)?),
            None => None,
        };
        let new = root_tree(repo, entry.id)?;
        let mut paths = Vec::new();
        diff_trees(repo, old, Some(new), &mut Vec::new(), &mut paths, max)?;
        let refs: Vec<&[u8]> = paths.iter().map(Vec::as_slice).collect();
        out[i] = bloom::compute(&refs, settings);
    }
    Ok(out)
}

/// `commit_tree_has_high_bit_paths()` (bloom.c:396-406), which takes a tree it cannot read for one
/// that has such paths.
fn commit_has_high_bit_paths(repo: &gix::Repository, commit: ObjectId, seen: &mut HashMap<ObjectId, bool>) -> bool {
    fn tree(repo: &gix::Repository, id: ObjectId, seen: &mut HashMap<ObjectId, bool>) -> bool {
        if let Some(&known) = seen.get(&id) {
            return known;
        }
        let answer = match repo.find_object(id) {
            Ok(object) if object.kind == gix::objs::Kind::Tree => {
                gix::objs::TreeRefIter::from_bytes(&object.data, id.kind()).any(|entry| match entry {
                    Ok(e) => {
                        e.filename.iter().any(|b| b & 0x80 != 0)
                            || (e.mode.is_tree() && tree(repo, e.oid.to_owned(), seen))
                    }
                    Err(_) => true,
                })
            }
            _ => true,
        };
        seen.insert(id, answer);
        answer
    }
    match repo.find_commit(commit).ok().and_then(|c| c.tree_id().ok().map(|id| id.detach())) {
        Some(root) => tree(repo, root, seen),
        None => true,
    }
}

/// The tree `fill_tree_descriptor()` (tree-walk.c:104-120) reads for a commit: an object database
/// that cannot produce it is `die("unable to read tree (%s)")`, naming the commit it was asked for.
fn root_tree(repo: &gix::Repository, commit: ObjectId) -> std::result::Result<ObjectId, ExitCode> {
    let unreadable = || fatal(&format!("unable to read tree ({commit})"));
    let object = super::fsck::read_object_or_die(repo, commit).map_err(|msg| fatal(&msg))?;
    let object = object.ok_or_else(unreadable)?;
    let tree = gix::objs::CommitRefIter::from_bytes(&object.data, commit.kind())
        .tree_id()
        .map_err(|_| unreadable())?;
    // The commit is what the message names when it is the tree that cannot be read, too.
    super::fsck::read_object_or_die(repo, tree)
        .map_err(|msg| fatal(&msg))?
        .filter(|object| object.kind == gix::objs::Kind::Tree)
        .ok_or_else(unreadable)?;
    Ok(tree)
}

/// One entry of a tree being compared.
struct Side {
    name: Vec<u8>,
    mode: u16,
    is_tree: bool,
    id: ObjectId,
}

/// `fill_tree_descriptor()` and the decode of every entry behind it.
fn read_tree(repo: &gix::Repository, id: Option<ObjectId>) -> std::result::Result<Vec<Side>, ExitCode> {
    let Some(id) = id else { return Ok(Vec::new()) };
    let object = super::fsck::read_object_or_die(repo, id).map_err(|msg| fatal(&msg))?;
    let object = object
        .filter(|object| object.kind == gix::objs::Kind::Tree)
        .ok_or_else(|| fatal(&format!("unable to read tree ({id})")))?;
    gix::objs::TreeRefIter::from_bytes(&object.data, id.kind())
        .map(|entry| {
            entry
                .map(|e| Side {
                    name: e.filename.to_vec(),
                    mode: e.mode.value(),
                    is_tree: e.mode.is_tree(),
                    id: e.oid.to_owned(),
                })
                .map_err(|_| fatal("too-short tree object"))
        })
        .collect()
}

/// `ll_diff_tree_paths()` (tree-diff.c:432-572) under `flags.recursive`: the path of every blob or
/// gitlink that differs, stopping as `opt->max_changes` does once more than `max` are queued.
fn diff_trees(
    repo: &gix::Repository,
    old: Option<ObjectId>,
    new: Option<ObjectId>,
    prefix: &mut Vec<u8>,
    out: &mut Vec<Vec<u8>>,
    max: usize,
) -> std::result::Result<(), ExitCode> {
    use std::cmp::Ordering;
    if old == new {
        return Ok(());
    }
    let old = read_tree(repo, old)?;
    let new = read_tree(repo, new)?;
    // `base_name_compare()`: a tree sorts as if its name ended in `/`.
    let key = |s: &Side| s.name.iter().copied().chain(s.is_tree.then_some(b'/')).collect::<Vec<u8>>();
    let (mut a, mut b) = (old.iter().peekable(), new.iter().peekable());
    while out.len() <= max {
        let order = match (a.peek(), b.peek()) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(x), Some(y)) => key(x).cmp(&key(y)),
        };
        let from = if order.is_le() { a.next() } else { None };
        let to = if order.is_ge() { b.next() } else { None };
        if let (Some(x), Some(y)) = (from, to) {
            if x.mode == y.mode && x.id == y.id {
                continue;
            }
        }
        let side = from.or(to).expect("one side is present");
        let len = prefix.len();
        prefix.extend_from_slice(&side.name);
        if side.is_tree {
            prefix.push(b'/');
            diff_trees(repo, from.map(|s| s.id), to.map(|s| s.id), prefix, out, max)?;
        } else {
            out.push(prefix.clone());
        }
        prefix.truncate(len);
    }
    Ok(())
}

/// The `generation_version` of `compute_reachable_generation_numbers()`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Generation {
    /// 1, stored in `CDAT`.
    TopologicalLevel,
    /// 2, stored in `GDA2`.
    CorrectedDate,
}

/// `repo_parse_commit()` of an entry that no read has parsed yet, which every pass over the commits
/// repeats: the commit-graph supplies it silently where it can, for the final write to throw away
/// again, and otherwise the object database fails aloud once more.
fn parse_again(odb: &Odb<'_>, entry: &Entry) -> std::result::Result<(), ExitCode> {
    if !entry.parsed && !odb.in_graph(&entry.id) {
        odb.read(entry.id, false)?;
    }
    Ok(())
}

/// `compute_reachable_generation_numbers()` (commit-graph.c:1647-1695): the topological level or
/// the corrected commit date of every entry.
///
/// Both are "one more than the largest among my parents", differing only in
/// what they count: the level counts commits, the corrected date counts from
/// each commit's own timestamp so that it never decreases along a parent edge.
/// The explicit list keeps a deep history from overflowing the real stack.
fn generations(
    odb: &Odb<'_>,
    entries: &[Entry],
    parents: &[Vec<u32>],
    base: Option<&Base<'_>>,
    which: Generation,
) -> std::result::Result<Vec<u64>, ExitCode> {
    // Positions are chain-wide: a surviving layer owns `0..offset`, this file's
    // own commits follow. A parent below `offset` already has its number
    // written, and is never recomputed.
    let offset = base.map_or(0, |b| b.num_commits);
    let mut generation = vec![0u64; entries.len()];
    let mut list: Vec<usize> = Vec::new();
    for start in 0..entries.len() {
        parse_again(odb, &entries[start])?;
        if generation[start] != 0 {
            continue;
        }
        list.push(start);
        'list: while let Some(&current) = list.last() {
            let mut max = 0u64;
            for k in 0..parents[current].len() {
                let p = parents[current][k];
                let gen = match base {
                    Some(b) if p < offset => b.generation(p, which),
                    _ => {
                        let local = (p - offset) as usize;
                        parse_again(odb, &entries[local])?;
                        if generation[local] == 0 {
                            list.push(local);
                            continue 'list;
                        }
                        generation[local]
                    }
                };
                max = max.max(gen);
            }
            list.pop();
            // `compute_generation_from_max()` (commit-graph.c:1627-1645): a date of 0 does not
            // count, and the unsigned `timestamp_t` arithmetic wraps.
            let date = entries[current].time;
            generation[current] = match which {
                Generation::TopologicalLevel => max.min(GENERATION_MAX - 1) + 1,
                Generation::CorrectedDate if date != 0 && date > max => date,
                Generation::CorrectedDate => max.wrapping_add(1),
            };
        }
    }
    Ok(generation)
}

/// Parent positions per commit, or the id of a parent that has no slot.
///
/// The format encodes a parent as a position within the same file, so a parent
/// outside the entry set cannot be stored at all.
fn parent_positions(
    entries: &[Entry],
    base: Option<&Base<'_>>,
) -> std::result::Result<Vec<Vec<u32>>, ObjectId> {
    // In a chain the position is chain-wide, so this file's commit `i` is
    // `num_commits_in_base + i` and a parent may resolve into a layer below.
    let offset = base.map_or(0, |b| b.num_commits);
    let mut position: HashMap<ObjectId, u32> = HashMap::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        position.insert(e.id, offset + i as u32);
    }
    entries
        .iter()
        .map(|e| {
            e.parents
                .iter()
                .map(|p| {
                    position
                        .get(p)
                        .copied()
                        .or_else(|| base.and_then(|b| b.position(p)))
                        .ok_or(*p)
                })
                .collect()
        })
        .collect()
}

/// A commit as it will be stored, before positions are assigned.
struct Entry {
    id: ObjectId,
    tree: ObjectId,
    parents: Vec<ObjectId>,
    /// Committer date in seconds since the epoch, as the unsigned `timestamp_t`.
    time: u64,
    /// `commit->object.parsed`. A commit no read could parse is carried with no
    /// parents until `write_graph_chunk_data()` dies on it.
    parsed: bool,
    /// The commit-graph supplied it: git leaves `maybe_tree` unset on such a commit.
    from_graph: bool,
}

impl Entry {
    /// `fill_commit_in_graph()` (commit-graph.c:950-985); `None` when a parent edge leads nowhere.
    fn from_graph(graph: &gix::commitgraph::Graph, commit: gix::commitgraph::file::Commit<'_>) -> Option<Self> {
        let parents: Option<Vec<ObjectId>> =
            commit.iter_parents().map(|p| p.ok().map(|p| graph.id_at(p).to_owned())).collect();
        Some(Entry {
            id: commit.id().to_owned(),
            tree: commit.root_tree_id().to_owned(),
            parents: parents?,
            time: commit.committer_timestamp(),
            parsed: true,
            from_graph: true,
        })
    }
}

/// Where the writer parses commits from.
struct Odb<'a> {
    repo: &'a gix::Repository,
    /// `r->objects->commit_graph`.
    graph: Option<&'a gix::commitgraph::Graph>,
}

impl Odb<'_> {
    /// `commit_graph_position(commit) != COMMIT_NOT_FROM_GRAPH`.
    fn in_graph(&self, id: &ObjectId) -> bool {
        self.graph.is_some_and(|g| g.lookup(id).is_some())
    }

    /// `repo_parse_commit_internal()` (commit.c:600-660) for a commit not parsed yet: `None` after
    /// the `error()` that says why, and the `die()` of a corrupt object as the exit code.
    fn read(&self, id: ObjectId, use_graph: bool) -> std::result::Result<Option<Entry>, ExitCode> {
        if let Some(graph) = self.graph.filter(|_| use_graph) {
            if let Some(entry) = graph.commit_by_id(id).and_then(|c| Entry::from_graph(graph, c)) {
                return Ok(Some(entry));
            }
        }
        let Some(object) = super::fsck::read_object_or_die(self.repo, id).map_err(|msg| fatal(&msg))? else {
            crate::fatal::write_report("error: ", &format!("Could not read {id}"));
            return Ok(None);
        };
        if object.kind != gix::objs::Kind::Commit {
            crate::fatal::write_report("error: ", &format!("Object {id} not a commit"));
            return Ok(None);
        }
        // `parse_commit_buffer()` (commit.c:516-598): only the tree and the
        // parents can fail the parse; the date is `parse_commit_date()`'s, 0
        // for idents it cannot read, kept as the unsigned `timestamp_t`.
        let Ok(commit) = gix::objs::commit::walk::WalkInfo::from_bytes(&object.data, id.kind()) else {
            verify_port::report_bogus_commit(self.repo, id, &object.data);
            return Ok(None);
        };
        Ok(Some(Entry {
            id,
            tree: commit.tree,
            parents: commit.parents.to_vec(),
            time: commit.date as u64,
            parsed: true,
            from_graph: false,
        }))
    }
}

/// Resolve the starting commit ids for `source`.
fn collect_seeds(
    repo: &gix::Repository,
    target: &verify_port::Source,
    source: Source,
) -> std::result::Result<Vec<ObjectId>, ExitCode> {
    let mut seeds = Vec::new();
    match source {
        Source::Reachable => {
            // The platform is bound to a local: `all()` borrows from it.
            let platform = repo.references().map_err(|e| error_exit(&e.to_string()))?;
            let refs = platform.all().map_err(|e| error_exit(&e.to_string()))?;
            for reference in refs {
                let Ok(mut reference) = reference else { continue };
                // `add_ref_to_set()` (commit-graph.c:1889-1903): the peeled id, or the ref's own where
                // `peel_object()` leads nowhere, if its type reads as a commit. Only an id packed-refs
                // has already peeled spares `peel_object()` its own read of the type.
                let packed_peel = reference.inner.peeled;
                let Ok(own) = reference.follow_to_object().map(|id| id.detach()) else { continue };
                let id = match packed_peel {
                    Some(peeled) => peeled,
                    None if super::fsck::read_type(repo, own) == Some(gix::objs::Kind::Tag) => {
                        peel_tags(repo, own)
                    }
                    None => own,
                };
                if super::fsck::read_type(repo, id) == Some(gix::objs::Kind::Commit) {
                    seeds.push(id);
                }
            }
        }
        Source::Packs => {
            // `fill_oids_from_all_packs()` (commit-graph.c:2018-2022) reads every source, the
            // alternates included.
            for source in verify_port::odb_sources(repo) {
                for idx in open_pack_indices(&source.real, repo.object_hash()) {
                    collect_pack_commits(repo, &idx, &mut seeds);
                }
            }
        }
        Source::StdinPacks => {
            let pack_dir = target.real.join("pack");
            for name in read_stdin_lines()? {
                let path = if Path::new(&name).is_absolute() {
                    PathBuf::from(&name)
                } else {
                    pack_dir.join(&name)
                };
                match pack::index::File::at(&path, repo.object_hash()) {
                    Ok(idx) => collect_pack_commits(repo, &idx, &mut seeds),
                    Err(_) => {
                        // `fill_oids_from_packs` builds the name from
                        // `ctx->odb->path` (commit-graph.c:1693,1707-1711), which
                        // inside a repository is git's own spelling of the object
                        // directory — `.git/objects`. gix hands back the
                        // discovery-relative `./.git/objects`, whose leading `./`
                        // git never prints.
                        return Err(error_exit(&format!(
                            "error adding pack {}",
                            display_path(&path)
                        )))
                    }
                }
            }
        }
        Source::StdinCommits => {
            for line in read_stdin_lines()? {
                let Ok(id) = ObjectId::from_hex(line.as_bytes()) else {
                    return Err(error_exit(&format!("unexpected non-hex object ID: {line}")));
                };
                // `read_one_commit()` (builtin/commit-graph.c:168-188): `parse_object()` asks for the
                // type and then reads, and what does not peel to a commit is silently dropped.
                if super::fsck::read_type(repo, id).is_none() && !repo.has_object(id) {
                    return Err(error_exit(&format!("invalid object: {id}")));
                }
                let object = super::fsck::read_object_or_die(repo, id).map_err(|msg| fatal(&msg))?;
                let Some(object) = object else {
                    return Err(error_exit(&format!("invalid object: {id}")));
                };
                match object.kind {
                    gix::objs::Kind::Commit => seeds.push(id),
                    gix::objs::Kind::Tag => {
                        if let Ok(peeled) = object.peel_to_kind(gix::objs::Kind::Commit) {
                            seeds.push(peeled.id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(seeds)
}

fn read_stdin_lines() -> std::result::Result<Vec<String>, ExitCode> {
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() {
        return Err(fatal("could not read from stdin"));
    }
    Ok(buf
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Every readable `.idx` in `<objects>/pack`, mirroring `prepare_packed_git_one()`.
fn open_pack_indices(objects: &Path, hash: gix::hash::Kind) -> Vec<pack::index::File> {
    let dir = objects.join("pack");
    let mut names: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "idx"))
            .collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();
    names
        .into_iter()
        .filter_map(|p| pack::index::File::at(&p, hash).ok())
        .collect()
}

fn collect_pack_commits(repo: &gix::Repository, idx: &pack::index::File, out: &mut Vec<ObjectId>) {
    // `ODB_FOR_EACH_OBJECT_PACK_ORDER`.
    let mut entries: Vec<_> = idx.iter().collect();
    entries.sort_by_key(|entry| entry.pack_offset);
    for entry in entries {
        if matches!(repo.try_find_header(entry.oid), Ok(Some(h)) if h.kind() == gix::objs::Kind::Commit)
        {
            out.push(entry.oid);
        }
    }
}

/// The `while` loop of `peel_object_ext()` (object.c:230-246): through tags to the id the last one
/// names, which is not itself read; the tag's own id when a tag does not parse.
fn peel_tags(repo: &gix::Repository, tag: ObjectId) -> ObjectId {
    let mut id = tag;
    loop {
        let Ok(object) = repo.find_object(id) else { return tag };
        let Ok(decoded) = object.try_to_tag_ref() else { return tag };
        id = decoded.target();
        if decoded.target_kind != gix::objs::Kind::Tag {
            return id;
        }
    }
}

/// `close_reachable()` and `copy_oids_to_commits()` (commit-graph.c:1555-1614, 2029-2066): the
/// commits to write, sorted by object id, which is the order the file stores.
///
/// A split write stops at the commits the chain already holds and leaves them out; `--split=replace`
/// walks through them and writes everything again.
fn close_reachable(
    odb: &Odb<'_>,
    mut oids: Vec<ObjectId>,
    split: bool,
    replace: bool,
) -> std::result::Result<Vec<Entry>, ExitCode> {
    let mut reachable: HashSet<ObjectId> = oids.iter().copied().collect();
    let mut parsed: HashMap<ObjectId, Entry> = HashMap::with_capacity(oids.len());
    let mut at = 0;
    while let Some(&id) = oids.get(at) {
        at += 1;
        if !parsed.contains_key(&id) {
            let Some(entry) = odb.read(id, split)? else { continue };
            parsed.insert(id, entry);
        }
        if split && !replace && odb.in_graph(&id) {
            continue;
        }
        for parent in &parsed[&id].parents {
            if reachable.insert(*parent) {
                oids.push(*parent);
            }
        }
    }

    oids.sort();
    oids.dedup();
    let mut out = Vec::with_capacity(oids.len());
    for id in oids {
        if split && !replace && odb.in_graph(&id) {
            continue;
        }
        let entry = match parsed.remove(&id) {
            Some(entry) => Some(entry),
            None => odb.read(id, replace)?,
        };
        out.push(entry.unwrap_or_else(|| Entry {
            id,
            tree: id.kind().null(),
            parents: Vec::new(),
            time: 0,
            parsed: false,
            from_graph: false,
        }));
    }
    Ok(out)
}

/// Serialize `entries` into the on-disk commit-graph representation.
fn serialize(
    hash: gix::hash::Kind,
    entries: &[Entry],
    parents: &[Vec<u32>],
    level: &[u64],
    corrected: Option<&[u64]>,
    bloom: Option<(
        &[gix::commitgraph::bloom::Filter],
        &gix::commitgraph::bloom::Settings,
    )>,
    base: Option<&Base<'_>>,
) -> std::result::Result<Vec<u8>, ExitCode> {
    let hash_len = hash.len_in_bytes();
    let n = entries.len();

    // --- chunks ---
    let mut oidf = Vec::with_capacity(FAN_LEN * 4);
    let mut counts = [0u32; FAN_LEN];
    for e in entries {
        counts[usize::from(e.id.as_bytes()[0])] += 1;
    }
    let mut running = 0u32;
    for c in counts {
        running += c;
        oidf.extend_from_slice(&running.to_be_bytes());
    }

    let mut oidl = Vec::with_capacity(n * hash_len);
    for e in entries {
        oidl.extend_from_slice(e.id.as_bytes());
    }

    let mut edge: Vec<u8> = Vec::new();
    let mut cdat = Vec::with_capacity(n * (hash_len + 16));
    for (idx, e) in entries.iter().enumerate() {
        cdat.extend_from_slice(e.tree.as_bytes());
        let ps = &parents[idx];
        let (p1, p2) = match ps.len() {
            0 => (NO_PARENT, NO_PARENT),
            1 => (ps[0], NO_PARENT),
            2 => (ps[0], ps[1]),
            _ => {
                let first_edge = (edge.len() / 4) as u32;
                for (k, &p) in ps[1..].iter().enumerate() {
                    let last = k + 2 == ps.len();
                    let word = if last { p | LAST_EXTENDED_EDGE_MASK } else { p };
                    edge.extend_from_slice(&word.to_be_bytes());
                }
                (ps[0], first_edge | EXTENDED_EDGES_MASK)
            }
        };
        cdat.extend_from_slice(&p1.to_be_bytes());
        cdat.extend_from_slice(&p2.to_be_bytes());
        let word = (level[idx] << 34) | (e.time & DATE_MASK);
        cdat.extend_from_slice(&word.to_be_bytes());
    }

    // The corrected-date chunks are only emitted under generation-number
    // version 2; version 1 keeps the topological level in `CDAT` and writes no
    // `GDA2`/`GDO2`, so their construction is skipped entirely.
    let (gda2, gdo2) = if let Some(corrected) = corrected {
        let mut gda2 = Vec::with_capacity(n * 4);
        let mut gdo2: Vec<u8> = Vec::new();
        for (idx, e) in entries.iter().enumerate() {
            // `compute_generation_offset()` (commit-graph.c:1338-1348): the generation
            // less the date masked to 34 bits, in wrapping `timestamp_t`.
            let offset = corrected[idx].wrapping_sub(e.time & DATE_MASK);
            if offset > OFFSET_MAX {
                let slot = (gdo2.len() / 8) as u32;
                gdo2.extend_from_slice(&offset.to_be_bytes());
                gda2.extend_from_slice(&(slot | OFFSET_OVERFLOW_MASK).to_be_bytes());
            } else {
                gda2.extend_from_slice(&(offset as u32).to_be_bytes());
            }
        }
        (Some(gda2), gdo2)
    } else {
        (None, Vec::new())
    };

    // The changed-path Bloom filters. `BIDX` stores each filter's *end* as a
    // running byte count, so filter `i` is found by subtracting `BIDX[i-1]`;
    // `BDAT` opens with the three settings a reader needs to reproduce a key,
    // then concatenates the filters in the same order. The format requires the
    // two chunks to appear together, so they are built together.
    let (bidx, bdat) = match bloom {
        Some((filters, settings)) => {
            let mut bidx = Vec::with_capacity(n * 4);
            let mut bdat = Vec::with_capacity(12 + n);
            bdat.extend_from_slice(&settings.hash_version.to_be_bytes());
            bdat.extend_from_slice(&settings.num_hashes.to_be_bytes());
            bdat.extend_from_slice(&settings.bits_per_entry.to_be_bytes());
            let mut running = 0u32;
            for filter in filters {
                running += filter.data.len() as u32;
                bidx.extend_from_slice(&running.to_be_bytes());
                bdat.extend_from_slice(&filter.data);
            }
            (Some(bidx), Some(bdat))
        }
        None => (None, None),
    };

    // git's chunk order: OIDF, OIDL, CDAT, GDA2, GDO2, EDGE, BIDX, BDAT.
    let mut chunks: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"OIDF", oidf),
        (b"OIDL", oidl),
        (b"CDAT", cdat),
    ];
    if let Some(gda2) = gda2 {
        chunks.push((b"GDA2", gda2));
    }
    if !gdo2.is_empty() {
        chunks.push((b"GDO2", gdo2));
    }
    if !edge.is_empty() {
        chunks.push((b"EDGE", edge));
    }
    if let (Some(bidx), Some(bdat)) = (bidx, bdat) {
        chunks.push((b"BIDX", bidx));
        chunks.push((b"BDAT", bdat));
    }
    // `BASE` names the layers this one sits on, bottom-first, and git writes it
    // last (commit-graph.c's chunk order for a split write).
    if let Some(b) = base {
        let mut data = Vec::with_capacity(b.checksums.len() * hash_len);
        for id in &b.checksums {
            data.extend_from_slice(id.as_bytes());
        }
        chunks.push((b"BASE", data));
    }

    // --- header, chunk lookup, data, trailer ---
    let mut out = Vec::new();
    out.extend_from_slice(SIGNATURE);
    out.push(1); // file version
    out.push(hash as u8); // hash version: 1 = SHA-1, 2 = SHA-256
    out.push(chunks.len() as u8);
    // `<base-graph-count>`: how many layers sit below this one, which is what a
    // reader adds to a parent position to find the file that holds it.
    out.push(base.map_or(0, |b| b.checksums.len()) as u8);

    let mut offset = (HEADER_LEN + (chunks.len() + 1) * CHUNK_LOOKUP_ENTRY_LEN) as u64;
    for (id, data) in &chunks {
        out.extend_from_slice(*id);
        out.extend_from_slice(&offset.to_be_bytes());
        offset += data.len() as u64;
    }
    out.extend_from_slice(&[0u8; 4]); // terminating chunk id
    out.extend_from_slice(&offset.to_be_bytes());

    for (_, data) in &chunks {
        out.extend_from_slice(data);
    }

    let mut hasher = gix::hash::hasher(hash);
    hasher.update(&out);
    match hasher.try_finalize() {
        Ok(id) => out.extend_from_slice(id.as_bytes()),
        Err(e) => return Err(error_exit(&e.to_string())),
    }
    Ok(out)
}

/// `struct lock_file`: `<path>.lock`, created exclusively and removed again unless it is committed.
struct Lock {
    path: PathBuf,
    lock: PathBuf,
    committed: bool,
}

impl Lock {
    /// `repo_hold_lock_file_for_update_mode(r, lk, path, LOCK_DIE_ON_ERROR, 0444)`, `spelled` being
    /// the path as git's message names it.
    fn hold(path: PathBuf, spelled: &Path, shared: i32) -> std::result::Result<(Self, std::fs::File), ExitCode> {
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let file = create_read_only(&lock)
            .map_err(|e| fatal(&super::maintenance_schedule::unable_to_lock_message(spelled, &e)))?;
        let held = Lock { path, lock, committed: false };
        adjust_shared_perm(&held.lock, shared)?;
        Ok((held, file))
    }

    /// `commit_lock_file()`.
    fn commit(mut self) -> std::io::Result<()> {
        std::fs::rename(&self.lock, &self.path)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

/// `open(path, O_RDWR | O_CREAT | O_EXCL, 0444)`.
fn create_read_only(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o444);
    options.open(path)
}

/// `adjust_shared_perm()` (path.c:762-789).
fn adjust_shared_perm(path: &Path, shared: i32) -> std::result::Result<(), ExitCode> {
    #[cfg(unix)]
    if shared != 0 && super::init::adjust_shared_perm(path, shared).is_err() {
        return Err(error_exit(&format!("unable to adjust shared permissions for '{}'", display_path(path))));
    }
    Ok(())
}

/// `write_commit_graph_file()`, `mark_commit_graphs()` and `expire_commit_graphs()`
/// (commit-graph.c:2095-2280, 2479-2554): one finished graph put in place.
struct GraphWriter<'a> {
    odb: &'a Odb<'a>,
    /// `ctx->odb_source`.
    target: &'a verify_port::Source,
    shared: i32,
    /// `--expire-time`, 0 for none.
    expire_time: i64,
}

impl GraphWriter<'_> {
    /// `safe_create_leading_directories()` for a file in `dir`, a directory below the source.
    fn create_dir(&self, dir: &Path) -> std::result::Result<PathBuf, ExitCode> {
        let mut at = self.target.real.clone();
        for part in dir.components() {
            at.push(part);
            if at.is_dir() {
                continue;
            }
            if std::fs::create_dir(&at).is_err() && !at.is_dir() {
                return Err(error_exit(&format!(
                    "unable to create leading directories of {}",
                    display_path(&self.target.spelled.join(dir))
                )));
            }
            adjust_shared_perm(&at, self.shared)?;
        }
        Ok(at)
    }

    /// The single `info/commit-graph`, which supersedes a chain.
    fn write_single(
        &self,
        bytes: impl FnOnce() -> std::result::Result<Vec<u8>, ExitCode>,
    ) -> std::result::Result<(), ExitCode> {
        let info = self.create_dir(Path::new("info"))?;
        let spelled = self.target.spelled.join("info").join("commit-graph");
        let (lock, mut file) = Lock::hold(info.join("commit-graph"), &spelled, self.shared)?;
        let bytes = bytes()?;
        write_all(&mut file, &bytes, &lock.lock)?;
        let _ = lock.commit();

        let chains = info.join("commit-graphs");
        let _ = std::fs::remove_file(chains.join("commit-graph-chain"));
        self.expire(&chains, &HashSet::new());
        Ok(())
    }

    /// A layer over the bottom `kept` of `layers`, and the chain file that names them.
    fn write_split(
        &self,
        bytes: impl FnOnce() -> std::result::Result<Vec<u8>, ExitCode>,
        layers: &[Layer],
        kept: usize,
    ) -> std::result::Result<(), ExitCode> {
        let dir = self.create_dir(&Path::new("info").join("commit-graphs"))?;
        let spelled = self.target.spelled.join("info").join("commit-graphs").join("commit-graph-chain");
        let (lock, mut chain_file) = Lock::hold(dir.join("commit-graph-chain"), &spelled, self.shared)?;

        let bytes = bytes()?;
        let hash = self.odb.repo.object_hash();
        let checksum = ObjectId::from_bytes_or_panic(&bytes[bytes.len() - hash.len_in_bytes()..]);
        let tmp = dir.join(format!("tmp_graph_{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut layer = create_read_only(&tmp).map_err(|_| error_exit("unable to create temporary graph layer"))?;
        let installed = (|| {
            adjust_shared_perm(&tmp, self.shared)?;
            write_all(&mut layer, &bytes, &tmp)?;

            let name = |id: &ObjectId| format!("graph-{id}.graph");
            match kept.checked_sub(1).map(|top| &layers[top]) {
                // A chain layer is already where it belongs; a graph that was never split is
                // *moved* under `commit-graphs/`, under the name its own checksum gives it.
                Some(top) => {
                    let want = top.objdir.join("info").join("commit-graphs").join(name(&top.oid));
                    if top.filename != want && std::fs::rename(&top.filename, &want).is_err() {
                        return Err(error_exit("failed to rename base commit-graph file"));
                    }
                }
                None => {
                    let _ = std::fs::remove_file(self.target.real.join("info").join("commit-graph"));
                }
            }
            let tip = dir.join(name(&checksum));
            std::fs::rename(&tmp, &tip).map_err(|_| error_exit("failed to rename temporary commit-graph file"))?;

            // Bottom-first, one checksum per line, with the new tip last.
            let chain: String =
                layers[..kept].iter().map(|l| l.oid).chain([checksum]).map(|id| format!("{id}\n")).collect();
            write_all(&mut chain_file, chain.as_bytes(), &lock.lock)?;
            let _ = lock.commit();
            Ok(tip)
        })();
        let tip = installed.inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;

        // `mark_commit_graphs()`: a layer that dropped out of the chain ages from now on.
        let now = std::time::SystemTime::now();
        for dropped in &layers[kept..] {
            if let Ok(file) = std::fs::File::open(&dropped.filename) {
                let _ = file.set_modified(now);
            }
        }
        let keep = layers[..kept]
            .iter()
            .map(|l| l.objdir.join("info").join("commit-graphs").join(format!("graph-{}.graph", l.oid)))
            .chain([tip])
            .collect();
        self.expire(&dir, &keep);
        Ok(())
    }

    /// `expire_commit_graphs()` (commit-graph.c:2497-2554): every `.graph` file the chain no longer
    /// names and whose mtime is not past the expiry goes.
    fn expire(&self, dir: &Path, keep: &HashSet<PathBuf>) {
        use std::time::{SystemTime, UNIX_EPOCH};
        let seconds = |at: SystemTime| at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let expire_time = match self.expire_time {
            0 => seconds(SystemTime::now()),
            at => at,
        };
        let Ok(read) = std::fs::read_dir(dir) else { return };
        for path in read.flatten().map(|entry| entry.path()) {
            let Ok(mtime) = std::fs::metadata(&path).and_then(|m| m.modified()) else { continue };
            // `timestamp_t` is unsigned: a date before the epoch is the far future.
            if seconds(mtime) as u64 > expire_time as u64 {
                continue;
            }
            if path.to_string_lossy().ends_with(".graph") && !keep.contains(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// `hashwrite()` and `fprintf()` onto a file git holds open: a failure is `die_errno()`.
fn write_all(file: &mut std::fs::File, bytes: &[u8], path: &Path) -> std::result::Result<(), ExitCode> {
    use std::io::Write;
    file.write_all(bytes)
        .map_err(|e| fatal(&format!("unable to write '{}': {}", display_path(path), crate::external::strerror(&e))))
}

/// Render a path the way git's `ctx->odb->path` reads: gix records the object
/// database as the discovery-relative `./.git/objects`, git as `.git/objects`, and
/// the difference is visible in every message built from it.
fn display_path(path: &Path) -> String {
    let s = path.display().to_string();
    s.strip_prefix("./").unwrap_or(&s).to_string()
}

// --- object directory ------------------------------------------------------

/// `real_pathdup(obj_dir, 1)` at the head of `odb_find_source()` (odb.c:362).
fn object_dir_realpath(repo: &gix::Repository, dir: &str) -> std::result::Result<PathBuf, ExitCode> {
    if dir.is_empty() {
        return Err(fatal("The empty string is not a valid path"));
    }
    // `commit-graph` takes `--object-dir` as a plain string (no `OPT_FILENAME`), so a relative one is
    // read from where `setup_git_directory()` left git standing, the work tree top, not from the
    // directory the user typed it in.
    let at_setup = match (Path::new(dir).is_relative(), crate::setup::setup_cwd(repo)) {
        (true, Some(top)) => top.join(dir),
        _ => PathBuf::from(dir),
    };
    // `real_pathdup(path, 1)` dies on a missing intermediate component.
    crate::setup::realpath_or_die(&at_setup).map_err(|message| fatal(&message))
}
