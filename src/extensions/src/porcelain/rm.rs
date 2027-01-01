//! `git rm [<options>] <pathspec>...` — remove tracked paths from the index and
//! (unless `--cached`) from the working tree.
//!
//! Served natively through the vendored gitoxide crates so tools on PATH observe
//! the same staged index. The full stock `git rm` flag surface is reproduced:
//!
//!   * `--cached`                     — remove from the index only, keep the file
//!   * `-f`, `--force`                — skip the up-to-date safety check
//!   * `-r`                           — allow recursive removal of a directory pathspec
//!   * `-n`, `--dry-run`              — report what would be removed, change nothing
//!   * `--ignore-unmatch`             — exit 0 even if a pathspec matched nothing
//!   * `-q`, `--quiet`                — suppress the `rm '<path>'` lines
//!   * `--sparse`                     — also remove entries outside the sparse cone
//!   * `--pathspec-from-file=<file>`  — read pathspecs from `<file>` (or stdin with `-`)
//!   * `--pathspec-file-nul`          — NUL-separated pathspec file entries
//!   * `--`, `--end-of-options`       — end option parsing
//!
//! Long options accept unambiguous abbreviations (`--dry`, `--cach`) and `--no-`
//! negations (`--no-cached`), matching git's parse-options; the last spelling of a
//! toggle wins. Unknown options/switches exit 129 with git's usage block on
//! stderr; an ambiguous abbreviation (`--p`, which names both
//! `--pathspec-from-file` and `--pathspec-file-nul`) puts its message and the
//! block on stderr, also 129; `` error: option `no-cached' takes no
//! value `` and `` error: option `pathspec-from-file' requires a value `` are
//! `PARSE_OPT_ERROR` and print no block at all. With no pathspec at all, a command run below
//! the top level takes its own directory as the pathspec (`PATHSPEC_PREFER_CWD`); at the top
//! level it exits 128 ("No pathspec was given").
//!
//! The name is looked up in the option table *before* any `=<value>` is split
//! off, which is what `parse_long_opt()` does and what keeps a value-carrying
//! spelling from reaching an arm its bare form cannot:
//! `git rm --no-pathspec-from-file=x <file>` used to clear the option and go on
//! to delete `<file>`, where stock refuses at 129 without touching anything.
//!
//! Faithfully reproduced: literal, glob, and full magic-signature pathspecs
//! (`:(glob)`, `:(literal)`, `:(icase)`, `:(top)`, `:(exclude)`/`:!`, `:(attr:…)`)
//! via the shared `repo.pathspec()` engine; the per-spec matched/recursion rules
//! (`did not match any files`, `not removing '<x>' recursively without -r`); the
//! index-vs-HEAD and worktree-vs-index safety check (raw blob hashing; conservative
//! — a filtered worktree that differs at the byte level is reported as modified, so
//! `-f` is required, never silently discarded); submodule (gitlink) removal
//! including recursive worktree pruning and `.gitmodules` section removal + staging;
//! and the `rm '<path>'` output in index order.
//!
//! Unmerged (conflicted) paths are removable without `-f` (all stages dropped),
//! exactly as stock git does.
//!
//! Sparse-checkout, as in `builtin/rm.c`: without `--sparse` an index entry that
//! lives outside the sparse-checkout definition is left out of the removal list
//! entirely, and a pathspec that matched *only* such entries is not the fatal
//! "did not match any files" — it is collected and reported through
//! [`crate::advice::on_updating_sparse_paths`], which makes the command exit 1
//! while still removing whatever the other pathspecs matched. `--sparse` puts
//! those entries back in scope and the report never fires.
//!
//! An entry counts as outside the definition when it carries the index
//! `SKIP_WORKTREE` bit or the sparse patterns exclude its path
//! (`path_in_sparse_checkout`), as a file `sparse-checkout set` left behind does.
//! Pathspec files are read through the one shared `parse_pathspec_file` port in `commit`.

use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::process::ExitCode;

use gix::bstr::{BString, ByteSlice};
use gix::hash::ObjectId;
use gix::index::entry::Mode;
use gix::pathspec::search::MatchKind;

/// `usage_with_options()` over `builtin/rm.c`'s option table: the synopsis, a
/// blank line, the options, and the blank line the renderer always ends on.
const USAGE: &str = r"usage: git rm [-f | --force] [-n] [-r] [--cached] [--ignore-unmatch]
              [--quiet] [--pathspec-from-file=<file> [--pathspec-file-nul]]
              [--] [<pathspec>...]

    -n, --[no-]dry-run    dry run
    -q, --[no-]quiet      do not list removed files
    --[no-]cached         only remove from the index
    -f, --[no-]force      override the up-to-date check
    -r                    allow recursive removal
    --[no-]ignore-unmatch exit with a zero status even if nothing matched
    --[no-]sparse         allow updating entries outside of the sparse-checkout cone
    --[no-]pathspec-from-file <file>
                          read pathspec from file
    --[no-]pathspec-file-nul
                          with --pathspec-from-file, pathspec elements are separated with NUL character

";

/// A tracked path selected for removal, captured before the index is mutated.
struct Target {
    path: BString,
    id: ObjectId,
    mode: Mode,
    stage: u32,
    /// `ce_skip_worktree(ce)`: the entry sits outside the sparse-checkout
    /// definition, so `git rm` ignores it unless `--sparse` was given.
    sparse: bool,
    /// `ce_intent_to_add(ce)`: an `add -N` placeholder, which `rm --cached` is
    /// allowed to drop however far the index has drifted from HEAD and the file
    /// (builtin/rm.c:307).
    intent_to_add: bool,
}

/// Parsed option state.
#[derive(Default)]
struct Opts {
    cached: bool,
    force: bool,
    recursive: bool,
    dry_run: bool,
    ignore_unmatch: bool,
    quiet: bool,
    /// `--sparse` (git's `include_sparse`): operate on entries outside the
    /// sparse-checkout definition too.
    sparse: bool,
    pathspec_from_file: Option<String>,
    pathspec_file_nul: bool,
}

/// `cmd_rm`'s `struct option builtin_rm_options[]` (builtin/rm.c:288-303), in
/// table order, as [`super::resolve_long`] reads it. Only the entries carrying a
/// `long_name` appear; `OPT_BOOL('r', NULL, …)` has none.
///
/// Every entry is negatable: `OPT__DRY_RUN` and the `OPT_BOOL`s are plain,
/// `OPT__QUIET`/`OPT__FORCE` are `OPT_COUNTUP_F` whose only flags are
/// `PARSE_OPT_NOARG` (plus `PARSE_OPT_NOCOMPLETE` on `--force`, which governs
/// completion rather than negation), and `OPT_PATHSPEC_FROM_FILE` is an
/// `OPT_FILENAME` with no flags at all.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "dry-run",            neg: true, arg: super::Arg::None },
    super::LongOpt { name: "quiet",              neg: true, arg: super::Arg::None },
    super::LongOpt { name: "cached",             neg: true, arg: super::Arg::None },
    super::LongOpt { name: "force",              neg: true, arg: super::Arg::None },
    super::LongOpt { name: "ignore-unmatch",     neg: true, arg: super::Arg::None },
    super::LongOpt { name: "sparse",             neg: true, arg: super::Arg::None },
    super::LongOpt { name: "pathspec-from-file", neg: true, arg: super::Arg::Required },
    super::LongOpt { name: "pathspec-file-nul",  neg: true, arg: super::Arg::None },
];

/// `error: <msg>` + usage, exit 129 (git's usage-error convention).
fn usage_err(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("error: {msg}");
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// `fatal: <msg>`, exit 128 (git's fatal convention).
fn fatal(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("fatal: {msg}");
    ExitCode::from(128)
}

pub fn rm(args: &[String]) -> Result<ExitCode> {
    let mut opts = Opts::default();
    let mut pathspecs: Vec<String> = Vec::new();
    let mut opts_done = false;

    // 1. Parse flags. Mirrors git's parse-options: `--` / `--end-of-options`
    //    terminate; long options abbreviate and take `--no-` negations; short
    //    flags cluster. Toggles are last-wins.
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if opts_done {
            pathspecs.push(a.clone());
            i += 1;
            continue;
        }
        if a == "--" || a == "--end-of-options" {
            opts_done = true;
            i += 1;
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates and never takes
        // an `=<value>`. This table has no `PARSE_OPT_HIDDEN` entry, so
        // `USAGE_FULL` renders the same block `-h` prints.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }
        if let Some(body) = a.strip_prefix("--") {
            // The table lookup happens on the whole body, *before* the
            // `=<value>` split, exactly as `parse_long_opt()` does. Gating on
            // table membership first is what stops a value-carrying spelling
            // from escaping a restriction its bare form obeys:
            // `--no-pathspec-from-file=x` used to clear the option and go on to
            // remove the named files, where stock refuses at 129.
            let (opt, unset) = match super::resolve_long(LONG_OPTS, body) {
                super::Resolved::One(opt, unset) => (opt, unset),
                super::Resolved::Ambiguous(first, second) => {
                    return Ok(super::ambiguous_option(a, &first, &second, USAGE))
                }
                // `error(_("unknown option `%s'"), ctx.argv[0] + 2)` quotes the
                // argument exactly as typed, `=<value>` and all.
                super::Resolved::Unknown => {
                    return Ok(usage_err(format!("unknown option `{body}'")))
                }
            };
            let inline_val = body.split_once('=').map(|(_, v)| v.to_string());

            // The set sense of the one value-taking entry is the only spelling
            // that consumes a value; every other spelling, the unset sense of
            // that same entry included, is a pure boolean.
            if opt.arg == super::Arg::Required && !unset {
                let val = match inline_val {
                    Some(v) => v,
                    None => match args.get(i + 1) {
                        Some(v) => {
                            i += 1;
                            v.clone()
                        }
                        None => return Ok(super::missing_option_value("--pathspec-from-file")),
                    },
                };
                // `OPT_PATHSPEC_FROM_FILE` is an `OPT_FILENAME` (parse-options.c:223-233).
                crate::parseopt::opt_filename(&mut opts.pathspec_from_file, &val, crate::parseopt::discovered_prefix)?;
                i += 1;
                continue;
            }
            if inline_val.is_some() {
                // `PARSE_OPT_ERROR` out of `get_value()`: one line, no usage
                // block, naming the entry the way `optname()` spells it — the
                // table's own name, `no-`-prefixed for the unset sense,
                // however far it was abbreviated.
                let shown = match unset {
                    true => format!("no-{}", opt.name),
                    false => opt.name.to_string(),
                };
                eprintln!("error: option `{shown}' takes no value");
                return Ok(ExitCode::from(129));
            }

            let on = !unset;
            match opt.name {
                "dry-run" => opts.dry_run = on,
                "quiet" => opts.quiet = on,
                "cached" => opts.cached = on,
                "force" => opts.force = on,
                "ignore-unmatch" => opts.ignore_unmatch = on,
                "sparse" => opts.sparse = on,
                "pathspec-file-nul" => opts.pathspec_file_nul = on,
                // Reached only as `--no-pathspec-from-file`, which keeps an earlier value (measured against stock); the set sense
                // returned above.
                "pathspec-from-file" => {}
                _ => unreachable!("resolve_long only returns LONG_OPTS entries"),
            }
            i += 1;
            continue;
        }
        if a.len() > 1 && a.starts_with('-') {
            for c in a[1..].chars() {
                match c {
                    'f' => opts.force = true,
                    'r' => opts.recursive = true,
                    // parse_options_step() tests `internal_help` inside the
                    // short-option loop: `-h` prints the block on stdout at exit 0
                    // and stops, with no `error:` line.
                    'h' => return Ok(super::show_usage(USAGE)),
                    'n' => opts.dry_run = true,
                    'q' => opts.quiet = true,
                    _ => return Ok(usage_err(format!("unknown switch `{c}'"))),
                }
            }
            i += 1;
            continue;
        }
        // A bare `-` or any non-option token is a pathspec.
        pathspecs.push(a.clone());
        i += 1;
    }

    // 2. `rm` is `RUN_SETUP` (git.c), so the repository is found before anything
    //    below can die, and every pathspec is parsed before the work tree is
    //    required:
    //
    // ```c
    // parse_pathspec(&pathspec, 0, PATHSPEC_PREFER_CWD, prefix, argv);
    //
    // if (pathspec_from_file) {
    //         if (pathspec.nr)
    //                 die(_("'%s' and pathspec arguments cannot be used together"), "--pathspec-from-file");
    //         parse_pathspec_file(&pathspec, 0, PATHSPEC_PREFER_CWD, prefix, pathspec_from_file, pathspec_file_nul);
    // } else if (pathspec_file_nul) {
    //         die(_("the option '%s' requires '%s'"), "--pathspec-file-nul", "--pathspec-from-file");
    // }
    //
    // if (!pathspec.nr)
    //         die(_("No pathspec was given. Which files should I remove?"));
    //
    // if (!index_only)
    //         setup_work_tree(the_repository);
    // ```
    //
    // (builtin/rm.c:280-299.) So bad magic or an element outside the repository
    // outranks the conflicting-options check and, in a bare repository, the
    // missing work tree. `git rm --cached` edits the index alone, so a bare
    // repository with an index answers it like any other.
    let repo = crate::setup::discover()?;
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &pathspecs) {
        return Ok(fatal(msg));
    }
    if let Some(file) = &opts.pathspec_from_file {
        if !pathspecs.is_empty() {
            return Ok(fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        pathspecs = super::commit::read_pathspec_file(file, opts.pathspec_file_nul)?;
        if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &pathspecs) {
            return Ok(fatal(msg));
        }
    } else if opts.pathspec_file_nul {
        return Ok(fatal("the option '--pathspec-file-nul' requires '--pathspec-from-file'"));
    }

    // `PATHSPEC_PREFER_CWD`: with no pathspec argument, a command run from a subdirectory takes
    // that directory (its prefix) as the pathspec. The engine resolves a pattern against the
    // current directory, so it is handed `.`; messages still name the prefix, as git's
    // `item->original` does.
    let mut prefix_shown: Option<String> = None;
    if pathspecs.is_empty() && opts.pathspec_from_file.is_none() {
        if let Some(prefix) = crate::setup::startup_prefix(&repo).filter(|p| !p.is_empty()) {
            pathspecs.push(".".to_owned());
            prefix_shown = Some(prefix);
        }
    }
    if pathspecs.is_empty() {
        return Ok(fatal("No pathspec was given. Which files should I remove?"));
    }

    if !opts.cached {
        crate::dispatch::setup_work_tree()?;
    }
    let workdir = repo.workdir().map(std::path::Path::to_owned);

    // Serialize the whole read-modify-write of the index through the repo
    // coordinator so concurrent zvcs writers queue FCFS instead of racing
    // `index.lock`. Held for the rest of the function; a no-op with no daemon.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // 4. Record which specs are exclusions, since git's "did not match" report
    //    skips exclude specs. Every one of them parsed cleanly in step 2.
    let defaults = repo.pathspec_defaults_inherit_ignore_case(false)?;
    let mut is_exclude: Vec<bool> = Vec::with_capacity(pathspecs.len());
    let mut patterns: Vec<BString> = Vec::with_capacity(pathspecs.len());
    for raw in &pathspecs {
        let parsed = gix::pathspec::parse(raw.as_bytes(), defaults)?;
        is_exclude.push(parsed.is_excluded());
        patterns.push(BString::from(raw.as_str()));
    }

    // 5. Snapshot the index entries (owned) so matching/safety reads don't hold a
    //    borrow across the later mutation.
    // `repo_read_index()` (builtin/rm.c:305) reads a missing index as an empty
    // one, so an index-less bare repository reports the unmatched pathspec
    // instead of an I/O error.
    let snapshot = repo.index_or_empty()?;
    let index = gix::index::File::clone(&snapshot);
    // `ce_skip_worktree(ce) || !path_in_sparse_checkout(ce->name, the_repository->index)`
    // (builtin/rm.c:316-319, and pathspec.c:84 for the skip-worktree tally): an entry the
    // patterns exclude is out of scope even without the bit, as when `sparse-checkout set`
    // left a modified file behind.
    let in_sparse_checkout = crate::sparse_index::path_in_sparse_checkout_matcher(&repo);
    let targets_all: Vec<Target> = {
        let backing = index.path_backing();
        index
            .entries()
            .iter()
            .map(|e| Target {
                path: e.path_in(backing).to_owned(),
                id: e.id,
                mode: e.mode,
                stage: e.stage_raw(),
                sparse: e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)
                    || !in_sparse_checkout(e.path_in(backing)),
                intent_to_add: e.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD),
            })
            .collect()
    };

    // 6. Match pathspecs against the index via the shared pathspec engine. Track
    //    per-spec how each matched, mirroring git's `seen[]`: RECURSIVELY (a
    //    directory prefix), FNMATCH (wildcard), or EXACTLY (verbatim). A spec that
    //    only ever matched RECURSIVELY needs `-r`.
    const RECURSIVELY: u8 = 1;
    const FNMATCH: u8 = 3;
    const EXACTLY: u8 = 4;

    let mut ps = repo.pathspec(
        true,
        &patterns,
        false,
        &index,
        gix::worktree::stack::state::attributes::Source::IdMapping,
    )?
    .prefer_cwd();

    // `refresh_index(…, REFRESH_QUIET | REFRESH_UNMERGED, &pathspec, …)` (builtin/rm.c) hashes the first
    // matching entry whose stat data cannot vouch for it, which dies on an unreadable
    // `core.bigFileThreshold` or a bad `--attr-source`. `REFRESH_UNMERGED` keeps it from naming conflicts.
    if let Some(death) = super::read_tree::StatCtx::refresh_dies_on_attr_source(&repo, &index, |p| {
        ps.is_included(p, Some(false))
    })? {
        return death.die();
    }
    // That refresh hashes each matching entry `refresh_cache_ent()` cannot vouch for by its stat
    // (read-cache.c:1339-1437), and `index_fd()`'s `convert_attrs()` reads `.gitattributes` from
    // the index where the worktree has none, which loads the index's sparse patterns with the
    // warnings a cone file cone mode cannot read prints (attr.c:821, dir.c:798-936, :1557-1574).
    {
        let ctx = super::read_tree::StatCtx::new(&repo, &index)?;
        for e in index.entries() {
            let path = e.path(&index);
            if e.stage_raw() == 0 && ps.is_included(path, Some(false)) && ctx.refresh_compares_data(e, path) {
                crate::unpack_sparse::convert_attrs(
                    &repo,
                    path,
                    crate::unpack_sparse::Istate::Current,
                    crate::unpack_sparse::Direction::Checkin,
                );
            }
        }
    }
    // Without `--sparse` the cache loop asks `path_in_sparse_checkout()` of every entry that is
    // not `ce_skip_worktree()` (builtin/rm.c:316-319), and the first one loads the same patterns,
    // warnings included, if the refresh has not.
    if !opts.sparse && index.entries().iter().any(|e| !e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)) {
        crate::unpack_sparse::path_in_sparse_checkout(&repo);
    }
    // The refresh itself: every matching entry whose content still matches takes the file's stat
    // data, and `write_locked_index()` (builtin/rm.c:442) persists it with the removals, so a
    // stat-dirty entry the pathspec reached is clean in the index `rm` writes. Run on a copy:
    // the matching and `ie_modified()` below read the index as it was read, as their port expects.
    // Without a work tree every `lstat()` fails and `REFRESH_QUIET` reports nothing.
    let mut refreshed = gix::index::File::clone(&index);
    if workdir.is_some() {
        super::update_index::refresh_index(
            &repo,
            &mut refreshed,
            super::update_index::RefreshFlags {
                quiet: true,
                allow_unmerged: true,
                ..Default::default()
            },
            None,
            Some(&mut |p: &gix::bstr::BStr| ps.is_included(p, Some(false))),
        )?;
    }

    // `do_match_pathspec()` walks *every* item against a path, not just the first that matches, and
    // records the strongest match of each in `seen[]` — also for a path a later exclusion removes
    // (builtin/rm.c, dir.c:550-586). The engine above answers "included or not"; these answer which
    // positive items a path hit.
    let mut item_ps = Vec::with_capacity(patterns.len());
    for (idx, pattern) in patterns.iter().enumerate() {
        item_ps.push(match is_exclude[idx] {
            true => None,
            false => Some(repo.pathspec(
                false,
                [pattern],
                false,
                &index,
                gix::worktree::stack::state::attributes::Source::IdMapping,
            )?),
        });
    }
    let literal: Vec<bool> = pathspecs.iter().map(|p| !p.contains(['*', '?', '[', '\\'])).collect();
    let rank_of = |kind: MatchKind| match kind {
        MatchKind::Prefix | MatchKind::Always => RECURSIVELY,
        MatchKind::WildcardMatch => FNMATCH,
        MatchKind::Verbatim => EXACTLY,
    };
    let any_exclude = is_exclude.iter().any(|e| *e);
    let all_exclude = is_exclude.iter().all(|e| *e);

    let mut seen: Vec<u8> = vec![0; pathspecs.len()];
    // `find_pathspecs_matching_skip_worktree()` (pathspec.c): the parallel `seen[]`
    // built from the entries the sparse-checkout definition excludes, consulted
    // only when a pathspec matched nothing else.
    let mut sparse_seen: Vec<bool> = vec![false; pathspecs.len()];
    // The synthetic "matched because nothing excludes it" case (all specs are
    // exclusions) reports sequence_number == pathspecs.len(); track it apart.
    let mut synthetic_seen: u8 = 0;
    let mut selected: Vec<Target> = Vec::new();
    let mut selected_paths: HashSet<BString> = HashSet::new();
    // Which pathspec items have already matched a path letter for letter — git's
    // `seen[i] == MATCHED_EXACTLY`.
    let mut matched_verbatim: HashSet<usize> = HashSet::new();

    for t in &targets_all {
        // The items this path hits, strongest rank each. With nothing but exclusions the item
        // `parse_pathspec()` appends stands in, the current directory under `PATHSPEC_PREFER_CWD`
        // (builtin/rm.c:280-282, pathspec.c:671-678): a path outside it hits no item, so it
        // records no `seen[]` and is not removed.
        let implicit_hit = all_exclude && ps.search().implicit_item_matches(t.path.as_bstr(), false);
        let mut hits: Vec<(usize, u8)> = Vec::new();
        for (idx, item) in item_ps.iter_mut().enumerate() {
            if let Some(item) = item {
                if let Some(m) = item.pattern_matching_relative_path(t.path.as_bstr(), Some(false)) {
                    if !m.is_excluded() {
                        hits.push((idx, rank_of(m.kind)));
                    }
                }
            }
        }
        let positive = !hits.is_empty() || implicit_hit;
        // An entry outside the sparse-checkout definition is invisible to the removal (and to
        // `seen[]`) unless `--sparse` was given; it only feeds the separate skip-worktree tally
        // that turns "did not match any files" into the sparse-path report. That tally is
        // `ce_path_match()` over the skip-worktree entries with a fresh `seen[]`: every item the
        // path hits, and, once one did, every exclusion (`seen[i] = MATCHED_FNMATCH` before the
        // exclusion pass, dir.c:564-565) — whether or not the path ends up excluded.
        if t.sparse && !opts.sparse {
            for (idx, _) in &hits {
                sparse_seen[*idx] = true;
            }
            if positive {
                for (idx, excluded) in is_exclude.iter().enumerate() {
                    if *excluded {
                        sparse_seen[idx] = true;
                    }
                }
            }
            continue;
        }
        // The same for the entries that are visible: a path that hit an item marks it, and the
        // exclusions, even if an exclusion then removes the path.
        for (idx, rank) in &hits {
            if !(seen[*idx] == EXACTLY && literal[*idx]) && seen[*idx] < *rank {
                seen[*idx] = *rank;
            }
        }
        if positive && any_exclude {
            for (idx, excluded) in is_exclude.iter().enumerate() {
                if *excluded {
                    seen[idx] = seen[idx].max(FNMATCH);
                }
            }
        }
        let m = ps.pattern_matching_relative_path(t.path.as_bstr(), Some(false));
        // The `.` item `parse_pathspec()` appends to an all-exclusion pathspec
        // (pathspec.c:671-678) is a positive one: it records `seen[]` on the first pass,
        // before the exclusion pass drops the path (dir.c:578-593), so `git rm -- ':!t'`
        // over an index of `t` alone still matched `.` recursively.
        if implicit_hit {
            synthetic_seen = synthetic_seen.max(RECURSIVELY);
        }
        let Some(m) = m else {
            continue;
        };
        if m.is_excluded() {
            continue;
        }
        let rank = match m.kind {
            MatchKind::Prefix => RECURSIVELY,
            MatchKind::WildcardMatch => FNMATCH,
            MatchKind::Verbatim => EXACTLY,
            // A whole-tree match (empty/synthetic pattern) is a recursive match.
            MatchKind::Always => RECURSIVELY,
        };
        if m.sequence_number < seen.len() {
            if seen[m.sequence_number] < rank {
                seen[m.sequence_number] = rank;
            }
        } else if synthetic_seen < rank {
            synthetic_seen = rank;
        }
        // ```c
        // for (unsigned int i = 0; i < the_repository->index->cache_nr; i++) {
        //         const struct cache_entry *ce = the_repository->index->cache[i];
        //         …
        //         list.entry[list.nr].name = xstrdup(ce->name);
        // ```
        //
        // (builtin/rm.c:315-326.) The list is built per *cache entry*, not per path, so an
        // unmerged path with three stages is listed — and reported — three times.
        //
        // Except when a *literal* pathspec named it. `do_match_pathspec()` skips an item
        // that has already matched exactly:
        //
        // ```c
        // if ((!(ps->items[i].magic & PATHSPEC_EXCLUDE) && seen && seen[i] == MATCHED_EXACTLY))
        //         continue;
        // ```
        //
        // so `git rm conflict.txt` lists the path once while `git rm -r .` — which matches
        // recursively, never exactly — lists it once per stage. gix's `MatchKind::Verbatim`
        // is that `MATCHED_EXACTLY`. (git would then let a *different* item pick the entry
        // up; selecting per item is not something the vendored matcher exposes, and no
        // spec set that would distinguish the two is reachable from `rm`'s own arguments.)
        if m.kind == gix::pathspec::search::MatchKind::Verbatim
            && !matched_verbatim.insert(m.sequence_number)
        {
            continue;
        }
        selected_paths.insert(t.path.clone());
        selected.push(Target {
            path: t.path.clone(),
            id: t.id,
            mode: t.mode,
            stage: t.stage,
            sparse: t.sparse,
            intent_to_add: t.intent_to_add,
        });
    }

    // 7. Per-spec validation loop, in argument order, exactly like git: excludes
    //    are skipped; an unmatched positive spec is fatal unless --ignore-unmatch;
    //    a spec that matched only recursively is fatal without -r.
    let mut seen_any = false;
    let mut only_match_skip_worktree: Vec<String> = Vec::new();
    for (idx, raw) in pathspecs.iter().enumerate() {
        let shown = prefix_shown.as_deref().unwrap_or(raw);
        // Exclusions are judged like every other item: `seen[]` holds them as matched once
        // anything hit a positive item (dir.c:557-563), which is what makes them optional —
        // and, with no name to match at all, leaves them unmatched, so `git rm -- ':!x'` over
        // an empty index dies naming `:!x`.
        let how = seen[idx];
        if how != 0 {
            seen_any = true;
        } else if opts.ignore_unmatch {
            continue;
        } else if sparse_seen[idx] {
            // Matched only entries the sparse-checkout definition excludes: git
            // defers to `advise_on_updating_sparse_paths()` instead of dying.
            only_match_skip_worktree.push(shown.to_owned());
        } else {
            return Ok(fatal(format!("pathspec '{shown}' did not match any files")));
        }
        if !opts.recursive && how == RECURSIVELY {
            return Ok(fatal(format!("not removing '{shown}' recursively without -r")));
        }
    }
    // The all-exclusions case: git treats the implicit whole-tree match as `.`, the last
    // item its loop visits. Unmatched, it is reached only past `--ignore-unmatch` or as
    // part of the sparse-path report, since the exclusions before it died otherwise.
    if all_exclude {
        if synthetic_seen == 0 {
            if !opts.ignore_unmatch && sparse_seen.first().copied().unwrap_or(false) {
                only_match_skip_worktree.push(".".to_owned());
            }
        } else if synthetic_seen == RECURSIVELY && !opts.recursive {
            return Ok(fatal("not removing '.' recursively without -r"));
        }
    }
    // That implicit whole-tree match is still a match, so it counts toward
    // git's `seen_any` even though no numbered pathspec recorded it.
    seen_any |= synthetic_seen != 0;

    // `ret` in `cmd_rm()`: the sparse-path report is the command's only non-fatal
    // failure, and it survives to the final `return ret` — so a run that removed
    // other paths still exits 1. `--dry-run` returns before that (git's
    // `if (show_only) return 0;`), which is why `-n` always exits 0 here.
    let sparse_report = !only_match_skip_worktree.is_empty();
    if sparse_report {
        crate::advice::on_updating_sparse_paths(&repo, &only_match_skip_worktree);
    }
    let ret = if sparse_report {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    };

    if !seen_any || selected.is_empty() {
        // git: `if (!seen_any) exit(ret);` — nothing to remove, but the sparse
        // report (if any) still decides the status.
        return Ok(ret);
    }

    // 8. Submodule removals need `.gitmodules` in a clean staging state, and the
    //    section for each removed submodule stripped and restaged. Resolve the
    //    path→name map (from the current config) before any mutation.
    let has_submodule = selected.iter().any(|t| t.mode == Mode::COMMIT);
    let mut submodule_name_by_path: HashMap<BString, BString> = HashMap::new();
    if has_submodule {
        if let Some(modules) = repo.submodules()? {
            for sm in modules {
                if let Ok(p) = sm.path() {
                    submodule_name_by_path.insert(p, sm.name().to_owned());
                }
            }
        }
        // git refuses to proceed with unstaged `.gitmodules` edits.
        if gitmodules_has_unstaged_changes(&repo, &index)? {
            return Ok(fatal(
                "please stage your changes to .gitmodules or stash them to proceed",
            ));
        }
    }

    // `if (!index_only) submodules_absorb_gitdir_if_needed();` (builtin/rm.c:368-369):
    // ahead of the up-to-date check and of `-n`'s early return, and with `-f` too, a
    // submodule whose repository is not behind a gitfile is moved into the superproject
    // so that removing its work tree loses nothing.
    if let (false, Some(wd)) = (opts.cached, &workdir) {
        submodules_absorb_gitdir_if_needed(&repo, &index, &selected, wd)?;
    }

    // 9. Up-to-date safety check (skipped with -f). Unmerged (stage != 0) paths are
    //    always removable and bypass it. Per stage-0 path:
    //      staged = index blob differs from HEAD blob
    //      local  = worktree content differs from index blob (missing == no change);
    //               for a submodule, "local" means the submodule worktree is dirty.
    //    Full removal refuses on staged OR local; --cached refuses only when the
    //    staged content matches neither HEAD nor the worktree (staged AND local).
    if !opts.force {
        // `if (repo_get_oid(the_repository, "HEAD", &oid)) oidclr(&oid, …)`
        // (builtin/rm.c:382-384): the name goes through `get_oid_basic()`, so its
        // `core.warnAmbiguousRefs` read and ambiguity warning happen here, and only
        // when the command is not forced.
        let head_tree = crate::objname::resolve(&repo, "HEAD")
            .and_then(|id| repo.find_object(id).ok())
            .and_then(|object| object.peel_to_tree().ok());

        let mut both: Vec<String> = Vec::new();
        let mut staged_only: Vec<String> = Vec::new();
        let mut local_only: Vec<String> = Vec::new();
        // The `convert_to_git()` pipeline `ce_compare_data()` hashes through, built on first use.
        let mut filter: Option<super::convert_to_git::WorktreeFilter> = None;

        for t in &selected {
            if t.stage != 0 {
                continue; // unmerged: always removable
            }
            let path_str = t.path.to_str_lossy().into_owned();

            // `lstat(ce->name, &st)` comes first (builtin/rm.c:142-157): a path
            // gone from the worktree, or a file that became a directory, is
            // skipped before either kind of change is asked about.
            let Some(st) = worktree_lstat(&repo, &t.path) else {
                continue;
            };
            if st.is_dir() && t.mode != Mode::COMMIT {
                continue;
            }

            let local = if t.mode == Mode::COMMIT {
                if let Some(wd) = &workdir {
                    die_on_broken_submodule_gitfile(wd, &path_str)?;
                }
                // `ce_match_stat_basic()`'s gitlink arm: anything but a
                // directory is TYPE_CHANGED (read-cache.c:331-337).
                !st.is_dir() || submodule_is_dirty(&repo, &t.path)
            } else {
                let entry = index
                    .entry_by_path_and_stage(t.path.as_ref(), gix::index::entry::Stage::Unconflicted)
                    .expect("a selected stage-0 path is in the index");
                ie_modified(&repo, &index, entry, &t.path, &st, &mut filter)?
            };

            // `no_head || get_tree_entry(…) || ce->ce_mode != create_ce_mode(mode)
            // || !oideq(&ce->oid, &oid)` (builtin/rm.c:191-195).
            let head_entry = match &head_tree {
                Some(tree) => tree.lookup_entry_by_path(std::path::Path::new(&path_str))?,
                None => None,
            };
            let staged = match head_entry {
                Some(e) => e.id() != t.id || create_ce_mode(u32::from(e.mode().value())) != t.mode.bits(),
                None => true,
            };

            match (staged, local) {
                // ```c
                // if (local_changes && staged_changes) {
                //         if (!index_only || !ce_intent_to_add(ce))
                //                 string_list_append(&files_staged, name);
                // }
                // ```
                // (builtin/rm.c:305-309.) `git rm --cached` on an intent-to-add
                // entry loses nothing: the index holds a placeholder, never
                // content, so there is no staged content to lose.
                (true, true) if opts.cached && t.intent_to_add => {}
                (true, true) => both.push(path_str),
                (true, false) => staged_only.push(path_str),
                (false, true) => local_only.push(path_str),
                (false, false) => {}
            }
        }

        // ```c
        // print_error_files(&files_staged, …, _("\n(use -f to force removal)"), &errs);
        // print_error_files(&files_cached, …,
        //                   _("\n(use --cached to keep the file, or -f to force removal)"), &errs);
        // print_error_files(&files_local,  …,
        //                   _("\n(use --cached to keep the file, or -f to force removal)"), &errs);
        // ```
        //
        // (builtin/rm.c:215-241.) Three separate `error()` calls, each carrying its own
        // hint under `advice.rmHints` — not one block with a single trailing hint. The
        // first category's hint is `-f` alone, because `--cached` is what put those files
        // in it.
        let advice = crate::advice::Advice::RmHints.enabled();
        let plural = |v: &[String]| if v.len() == 1 { ("file", "has") } else { ("files", "have") };
        let mut errs = false;
        let mut report = |files: &[String], main: String, hint: &str| {
            if files.is_empty() {
                return;
            }
            errs = true;
            let body = format!("{main}\n    {}", files.join("\n    "));
            match advice {
                true => eprintln!("error: {body}\n{hint}"),
                false => eprintln!("error: {body}"),
            }
        };
        {
            let (f, h) = plural(&both);
            report(
                &both,
                format!("the following {f} {h} staged content different from both the\nfile and the HEAD:"),
                "(use -f to force removal)",
            );
        }
        if !opts.cached {
            let (f, h) = plural(&staged_only);
            report(
                &staged_only,
                format!("the following {f} {h} changes staged in the index:"),
                "(use --cached to keep the file, or -f to force removal)",
            );
            let (f, h) = plural(&local_only);
            report(
                &local_only,
                format!("the following {f} {h} local modifications:"),
                "(use --cached to keep the file, or -f to force removal)",
            );
        }
        if errs {
            return Ok(ExitCode::from(1));
        }
    }

    // 10. Print the removals (index order) unless quiet. Done before mutating so
    //     dry-run and real runs report identically. Paths are emitted as raw bytes
    //     in single quotes (git applies no quoting to `rm '%s'`).
    if !opts.quiet {
        let mut out = Vec::new();
        for t in &selected {
            out.extend_from_slice(b"rm '");
            out.extend_from_slice(t.path.as_bytes());
            out.extend_from_slice(b"'\n");
        }
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        lock.write_all(&out)?;
        lock.flush()?;
    }

    if opts.dry_run {
        return Ok(ExitCode::SUCCESS);
    }

    // 11. Remove the selected worktree files first (unless --cached), pruning any
    //     leading directories left empty. Submodule (gitlink) paths are directories
    //     and are removed recursively (their gitdir under .git/modules survives).
    if !opts.cached {
        // `cmd_rm()`'s own comment (builtin/rm.c:405-412): "If we fail to remove the
        // first one, we abort the `git rm` (but once we've successfully removed any
        // file at all, we'll go ahead and commit to it all: by then we've already
        // committed ourselves and can't fail in the middle)". The `removed` latch is
        // what makes the second and later failures silent — `git rm -f a b` where `b`
        // is a directory `unlink()` refuses still removes `a`, still drops both from
        // the index, and still exits 0.
        let mut removed = false;
        for t in &selected {
            let Some(abs) = repo.workdir_path(t.path.as_bstr()) else {
                continue;
            };
            let res = if t.mode == Mode::COMMIT {
                std::fs::remove_dir_all(&abs)
            } else {
                std::fs::remove_file(&abs)
            };
            match res {
                Ok(()) => removed = true,
                // `is_missing_file_error()` (dir.c): `ENOENT` and `ENOTDIR` are not
                // failures at all — `remove_path()` returns 0 and the path counts as
                // removed, because it is already gone.
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ENOTDIR) =>
                {
                    removed = true;
                }
                // `die_errno("git rm: '%s'", path)` (builtin/rm.c:435), reached only
                // while nothing has been removed yet.
                Err(e) if !removed => {
                    crate::git_fatal!("git rm: '{}': {}", t.path.to_str_lossy(), crate::errno_text(&e))
                }
                Err(_) => continue,
            }
            // `remove_path()` (dir.c:3520-3540) walks the parents up, `rmdir`ing each
            // until one is not empty — and stopping at `startup_info->original_cwd`, so a
            // `git rm -r .` run from inside a directory does not delete the directory the
            // caller is standing in. That guard is [`crate::worktree::prune_empty_dirs`]'s.
            if let Some(workdir) = &workdir {
                crate::worktree::prune_empty_dirs(workdir, &abs);
            }
        }
    }

    // 12. For removed submodules, strip their `.gitmodules` sections and restage
    //     the edited file. Only for full removal — `--cached` leaves `.gitmodules`
    //     untouched (the worktree submodule survives, now untracked), matching git.
    drop(index);
    let mut index = refreshed;
    // A full removal passed `setup_work_tree()` in step 3, so the work tree is there.
    let gitmodules_update = if let (true, Some(workdir)) = (has_submodule && !opts.cached, &workdir) {
        let removed_paths: Vec<&BString> = selected
            .iter()
            .filter(|t| t.mode == Mode::COMMIT)
            .map(|t| &t.path)
            .collect();
        update_gitmodules(&repo, workdir, &removed_paths, &submodule_name_by_path)?
    } else {
        None
    };

    // 13. Drop every selected path (all stages) from the owned index, apply any
    //     `.gitmodules` restage, and persist.
    //
    //     `cmd_rm()` drops each path with `remove_file_from_index()`
    //     (builtin/rm.c:398), and that function's *first* act is
    //     `cache_tree_invalidate_path(istate, path)` (read-cache.c:627-637) — the
    //     only cache-tree work `rm` does. Invalidating per path rather than
    //     dropping the whole extension is what keeps every directory the removal
    //     never touched at its cached tree id, and what lets a cache-tree stock
    //     git wrote survive a `zvcs rm` instead of being thrown away wholesale.
    for path in &selected_paths {
        index.invalidate_path_in_tree(path.as_bstr());
    }
    index.remove_entries(|_, path, _| selected_paths.contains(&path.to_owned()));
    if let Some((id, stat)) = gitmodules_update {
        // `stage_updated_gitmodules()` restages the rewritten file through
        // `add_file_to_index()`, whose `add_index_entry_with_check()` invalidates
        // the path it adds (read-cache.c:1273-1274).
        index.invalidate_path_in_tree(b".gitmodules".as_bstr());
        index.remove_entries(|_, path, _| path == b".gitmodules".as_bstr());
        index.dangerously_push_entry(
            stat,
            id,
            gix::index::entry::Flags::empty(),
            Mode::FILE,
            b".gitmodules".as_bstr(),
        );
        index.sort_entries();
    }
    // git's `rm` finishes with `write_locked_index()` (builtin/rm.c:442), whose
    // `do_write_index()` reads `skip_hash` out of the settings block
    // (read-cache.c:2830-2831) and decides the `IEOT` offset table from
    // `index.threads` / `index.recordOffsetTable` (read-cache.c:2874-2904) — so
    // this index gets the same trailer and the same extensions any other verb
    // would have written in this repository.
    super::write_tree::prepare_offset_table(&repo, &mut index);
    crate::index_racy::write(&repo, &mut index)?;

    Ok(ret)
}

/// `check_local_mod()`'s `lstat(ce->name, &st)` (builtin/rm.c:142-146), with the
/// path resolved against the cwd setup left: the top of the work tree when there
/// is one and wherever the command was started when there is not (`rm --cached`
/// in a bare repository, which never passed `setup_work_tree()`). `None` is the
/// `continue`: ENOENT and ENOTDIR are silent, any other failure warns first.
fn worktree_lstat(repo: &gix::Repository, path: &BString) -> Option<Lstat> {
    let abs = match repo.workdir_path(path.as_bstr()) {
        Some(abs) => abs,
        None => gix::path::from_bstr(path.as_bstr()).into_owned(),
    };
    match gix::index::fs::Metadata::from_path_no_follow(&abs) {
        Ok(meta) => Some(Lstat { abs, meta }),
        Err(e) => {
            use std::io::ErrorKind::{NotADirectory, NotFound};
            if !matches!(e.kind(), NotFound | NotADirectory) {
                eprintln!(
                    "warning: failed to stat '{}': {}",
                    path.to_str_lossy(),
                    crate::external::strerror(&e)
                );
            }
            None
        }
    }
}

/// One worktree path and its `lstat()`.
pub(super) struct Lstat {
    pub(super) abs: std::path::PathBuf,
    pub(super) meta: gix::index::fs::Metadata,
}

impl Lstat {
    fn is_dir(&self) -> bool {
        self.meta.is_dir()
    }
}

/// `create_ce_mode()` (read-cache.h): the index mode a tree entry's mode stands for.
fn create_ce_mode(mode: u32) -> u32 {
    match mode & 0o170000 {
        0o120000 => 0o120000,
        0o040000 | 0o160000 => 0o160000,
        _ if mode & 0o100 != 0 => 0o100755,
        _ => 0o100644,
    }
}

/// `ie_match_stat(the_repository->index, ce, &st, 0)` for a non-gitlink entry
/// (builtin/rm.c:178-183), asked of the index `refresh_index()` already walked
/// (builtin/rm.c:363-364). The refresh replaced the stat data of every entry
/// whose content `ie_modified()` (read-cache.c:445-494) found unchanged, so what
/// is left reads as `ie_modified()` on the entry as it was read:
///
/// * skip-worktree and assume-valid entries are unchanged, intent-to-add ones
///   changed (read-cache.c:400-412);
/// * a type change, or an owner-x-bit change under `core.fileMode`, is
///   changed whatever the content (`ce_match_stat_basic()`, :311-352);
/// * stat data that matches is trusted unless it is racy (:431-436);
/// * a size change is trusted unless the index recorded size 0 (:466-488);
/// * anything else goes to the file: `ce_modified_check_fs()` (:255-279).
pub(super) fn ie_modified(
    repo: &gix::Repository,
    index: &gix::index::File,
    entry: &gix::index::Entry,
    path: &BString,
    st: &Lstat,
    filter: &mut Option<super::convert_to_git::WorktreeFilter>,
) -> Result<bool> {
    use gix::index::entry::Flags;
    if entry.flags.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID) {
        return Ok(false);
    }
    if entry.flags.contains(Flags::INTENT_TO_ADD) {
        return Ok(true);
    }
    let snapshot = repo.config_snapshot();
    let trust_executable_bit = snapshot.boolean("core.fileMode").unwrap_or(true);
    let has_symlinks = snapshot.boolean("core.symlinks").unwrap_or(true);
    let meta = &st.meta;
    let type_or_mode_changed = if entry.mode == Mode::SYMLINK {
        !meta.is_symlink() && (has_symlinks || !meta.is_file())
    } else {
        !meta.is_file() || (trust_executable_bit && meta.is_executable() != (entry.mode == Mode::FILE_EXECUTABLE))
    };
    if type_or_mode_changed {
        return Ok(true);
    }
    let Ok(now) = gix::index::entry::Stat::from_fs(meta) else {
        return Ok(true);
    };
    // `match_stat_data()`'s DATA_CHANGED, plus "Racily smudged entry?".
    let data_changed =
        entry.stat.size != now.size || (entry.stat.size == 0 && entry.id != index.object_hash().empty_blob());
    let changed = data_changed || !entry.stat.matches(&now, repo.stat_options()?);
    if !changed {
        if !crate::index_racy::is_racy_stat(index, &entry.stat) {
            return Ok(false);
        }
    } else if data_changed && entry.stat.size != 0 {
        return Ok(true);
    } else if repo
        .workdir()
        .is_some_and(|top| super::check_ignore::has_symlink_leading_path(top, path.as_bstr()))
    {
        // `refresh_cache_ent()` leaves an entry behind a symlinked directory alone
        // (read-cache.c:1392-1398), so its stale stat data still says "changed".
        return Ok(true);
    }
    Ok(modified_check_fs(repo, entry, path, st, filter))
}

/// `ce_modified_check_fs()` (read-cache.c:255-279), switched on the type `lstat()`
/// saw: a regular file is `ce_compare_data()`, the blob `index_fd()` makes of it
/// through `convert_to_git()` (read-cache.c:231-245), so a clean filter or EOL
/// normalisation does not read as a change; a symlink is `ce_compare_link()`, its
/// target against the blob (:247-271); anything else is TYPE_CHANGED. A file that
/// cannot be read or converted is `match = -1`, a change.
fn modified_check_fs(
    repo: &gix::Repository,
    entry: &gix::index::Entry,
    path: &BString,
    st: &Lstat,
    filter: &mut Option<super::convert_to_git::WorktreeFilter>,
) -> bool {
    if st.meta.is_symlink() {
        let Ok(target) = std::fs::read_link(&st.abs) else {
            return true;
        };
        return match repo.find_object(entry.id) {
            Ok(blob) => gix::path::into_bstr(target).as_ref() != blob.data.as_slice(),
            Err(_) => true,
        };
    }
    if !st.meta.is_file() {
        return true;
    }
    let Ok(bytes) = std::fs::read(&st.abs) else {
        return true;
    };
    let filter = match filter {
        Some(f) => f,
        none => match super::convert_to_git::WorktreeFilter::new(repo, false, false) {
            Ok(f) => none.insert(f),
            Err(_) => return true,
        },
    };
    let rela = gix::path::from_bstr(path.as_bstr()).into_owned();
    match filter.convert(repo, &rela, &bytes) {
        Ok(stored) => gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &stored)
            .map_or(true, |id| id != entry.id),
        Err(_) => true,
    }
}

/// The `read_gitfile("<path>/.git")` that bad_to_remove_submodule() reaches through
/// submodule_uses_gitfile() for a submodule directory that exists and is not empty
/// (submodule.c:2013-2017, :1971-1972): with no error-code pointer it dies on a `.git`
/// file that is malformed or leads to no repository (setup.c:925-951), before any
/// `git status` child is asked about the work tree.
fn die_on_broken_submodule_gitfile(workdir: &std::path::Path, path: &str) -> Result<()> {
    use crate::porcelain::rev_parse::{gitfile_error_message, read_gitfile_gently};
    let dir = workdir.join(path);
    let populated = std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_some());
    if !populated {
        return Ok(());
    }
    let shown = format!("{path}/.git");
    match read_gitfile_gently(&dir.join(".git")) {
        Err(err) => crate::git_fatal!("{}", gitfile_error_message(std::path::Path::new(&shown), err)),
        Ok(_) => Ok(()),
    }
}

/// Whether the submodule rooted at `path` has changes that make it "modified" for
/// `git rm`'s safety check (worktree modifications, untracked files, or a checked
/// out HEAD that differs from the recorded gitlink). Missing/unopenable submodules
/// are treated as clean (nothing to lose).
fn submodule_is_dirty(repo: &gix::Repository, path: &BString) -> bool {
    let Ok(Some(modules)) = repo.submodules() else {
        return false;
    };
    for sm in modules {
        if sm.path().map(|p| &p == path).unwrap_or(false) {
            return match sm.status(gix::submodule::config::Ignore::None, true) {
                Ok(status) => status.is_dirty().unwrap_or(false),
                Err(_) => false,
            };
        }
    }
    false
}

/// True when the worktree `.gitmodules` differs from its staged (index) blob — the
/// condition under which git refuses to touch `.gitmodules` during `rm`.
fn gitmodules_has_unstaged_changes(
    repo: &gix::Repository,
    index: &gix::index::State,
) -> Result<bool> {
    let name = b".gitmodules".as_bstr();
    let Some(entry) = index.entry_by_path(name) else {
        return Ok(false); // not tracked → nothing to conflict with
    };
    let Some(abs) = repo.workdir_path(name) else {
        return Ok(false);
    };
    let content = match std::fs::read(&abs) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => crate::git_fatal!("failed to read .gitmodules: {e}"),
    };
    let id = gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &content)?;
    Ok(id != entry.id)
}

/// Strip the `[submodule "<name>"]` sections of every removed submodule from the
/// worktree `.gitmodules`, write it back, and return the staged blob id + stat.
/// Returns `None` when `.gitmodules` is absent or unchanged.
fn update_gitmodules(
    repo: &gix::Repository,
    workdir: &std::path::Path,
    removed_paths: &[&BString],
    name_by_path: &HashMap<BString, BString>,
) -> Result<Option<(ObjectId, gix::index::entry::Stat)>> {
    let gm_path = workdir.join(".gitmodules");
    let mut content = match std::fs::read(&gm_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => crate::git_fatal!("failed to read .gitmodules: {e}"),
    };

    let mut changed = false;
    for path in removed_paths {
        if let Some(name) = name_by_path.get(*path) {
            if remove_gitmodules_section(&mut content, name.as_bytes()) {
                changed = true;
            }
        }
    }
    if !changed {
        return Ok(None);
    }

    std::fs::write(&gm_path, &content)?;
    let id = repo.write_blob(&content)?.detach();
    let md = gix::index::fs::Metadata::from_path_no_follow(&gm_path)?;
    let stat = gix::index::entry::Stat::from_fs(&md).unwrap_or_default();
    Ok(Some((id, stat)))
}

/// Delete the `[submodule "<name>"]` section from git-config bytes, spanning from
/// the header line to the next section header (a line beginning with `[`) or EOF —
/// matching git's byte-range section removal for a git-generated `.gitmodules`.
/// Returns whether a section was removed.
fn remove_gitmodules_section(content: &mut Vec<u8>, name: &[u8]) -> bool {
    let mut header = Vec::with_capacity(name.len() + 16);
    header.extend_from_slice(b"[submodule \"");
    header.extend_from_slice(name);
    header.extend_from_slice(b"\"]");

    // Find the header line (its content, ignoring leading/trailing ASCII space).
    let mut line_start = 0usize;
    let mut section_start = None;
    while line_start <= content.len() {
        let line_end = content[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| line_start + p)
            .unwrap_or(content.len());
        let line = &content[line_start..line_end];
        let trimmed = trim_ascii(line);
        if trimmed == header.as_slice() {
            section_start = Some(line_start);
            break;
        }
        if line_end == content.len() {
            break;
        }
        line_start = line_end + 1;
    }
    let Some(start) = section_start else {
        return false;
    };

    // Find the next section header line at or after the following line.
    let mut cursor = content[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map(|p| start + p + 1)
        .unwrap_or(content.len());
    let mut end = content.len();
    while cursor < content.len() {
        let line_end = content[cursor..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| cursor + p)
            .unwrap_or(content.len());
        let trimmed = trim_ascii(&content[cursor..line_end]);
        if trimmed.first() == Some(&b'[') {
            end = cursor;
            break;
        }
        if line_end == content.len() {
            break;
        }
        cursor = line_end + 1;
    }

    content.drain(start..end);
    true
}

/// Trim leading/trailing ASCII whitespace from a byte slice.
fn trim_ascii(mut b: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = b {
        if first.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = b {
        if last.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    b
}

/// `submodules_absorb_gitdir_if_needed()` (builtin/rm.c:74-99): for each listed
/// gitlink whose directory exists and is not empty, `absorb_git_dir_into_superproject()`
/// unless `submodule_uses_gitfile()` says the repository already lives elsewhere. An
/// unmerged path is looked up by its "ours" entry (`get_ours_cache_pos()`, :59-72).
fn submodules_absorb_gitdir_if_needed(
    repo: &gix::Repository,
    index: &gix::index::File,
    selected: &[Target],
    workdir: &std::path::Path,
) -> Result<()> {
    use gix::index::entry::Stage;
    for t in selected {
        let Some(ce) = index
            .entry_by_path_and_stage(t.path.as_ref(), Stage::Unconflicted)
            .or_else(|| index.entry_by_path_and_stage(t.path.as_ref(), Stage::Ours))
        else {
            continue;
        };
        let dir = workdir.join(gix::path::from_bstr(t.path.as_bstr()));
        // `!file_exists(ce->name) || is_empty_dir(name)`: `is_empty_dir()` is false for
        // anything `opendir()` cannot open (dir.c:3337-3352).
        let empty_dir = std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none());
        if ce.mode != Mode::COMMIT || std::fs::symlink_metadata(&dir).is_err() || empty_dir {
            continue;
        }
        if !submodule_uses_gitfile(&dir, &t.path.to_str_lossy())? {
            super::submodule::absorb_one(repo, &t.path, None)?;
        }
    }
    Ok(())
}

/// `submodule_uses_gitfile()` (submodule.c:1962-1994): `read_gitfile()` on `<path>/.git`,
/// which dies on a `.git` file that is malformed or leads to no repository and answers no
/// gitfile for a directory or nothing, and then a `git submodule foreach --quiet
/// --recursive "test -f .git"` child run in the submodule under
/// `prepare_submodule_repo_env()`, with no stdin, stdout or stderr, so that a nested
/// submodule with a `.git` directory makes the answer no.
pub(super) fn submodule_uses_gitfile(dir: &std::path::Path, path: &str) -> Result<bool> {
    use crate::porcelain::rev_parse::{gitfile_error_message, read_gitfile_gently};
    let shown = format!("{path}/.git");
    match read_gitfile_gently(&dir.join(".git")) {
        Err(err) => crate::git_fatal!("{}", gitfile_error_message(std::path::Path::new(&shown), err)),
        Ok(None) => return Ok(false),
        Ok(Some(_)) => {}
    }
    let mut cp = std::process::Command::new(crate::hosted::git_exe()?);
    cp.args(["submodule", "foreach", "--quiet", "--recursive", "test -f .git"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // `prepare_submodule_repo_env()` → `sanitize_repo_env()` (run-command.c:1995-2010): every
    // `local_repo_env` variable but the two that carry `-c` configuration.
    for name in crate::alternate_refs::LOCAL_REPO_ENV {
        if *name != "GIT_CONFIG_PARAMETERS" && *name != "GIT_CONFIG_COUNT" {
            cp.env_remove(name);
        }
    }
    Ok(cp.status().is_ok_and(|status| status.success()))
}
