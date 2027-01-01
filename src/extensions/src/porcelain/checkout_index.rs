//! `git checkout-index` — copy files from the index to the working tree.
//!
//! This is a port of `builtin/checkout-index.c` plus the parts of `entry.c`
//! (`checkout_entry_ca` / `write_entry`) that it drives. Every documented flag is
//! implemented: `-a/--all`, `-f/--force`, `-q/--quiet`, `-n/--no-create` and its
//! `--create` opposite, `-u/--index`, `-z`, `--stdin`, `--temp`,
//! `--prefix=<string>`, `--stage=<1|2|3|all>`, `--ignore-skip-worktree-bits`, and
//! the `--` terminator. Short flags may be grouped (`-fa`); the boolean long
//! flags accept their generated `--no-` forms.
//!
//! Reproduced byte-for-byte from stock git: the `--temp` listing on stdout (both
//! the one-name and the `--stage=all` three-name form, `-z` record separators,
//! path names made relative to the current directory and C-quoted), the stderr
//! diagnostics (`git checkout-index: <path> is not in the cache` / `is unmerged`
//! / `does not exist at stage <n>` / `has skip-worktree enabled; use
//! '--ignore-skip-worktree-bits' to checkout`, and
//! `<path> already exists, no checkout`), the `die()` messages, and the exit
//! codes: 0 on success, 1 when any path failed, 128 for a fatal argument error,
//! 129 for an unknown option (which also prints git's usage block).
//!
//! The "does this file need rewriting" test is git's `ie_match_stat`: entry mode
//! versus the file type and executable bit, then the configured stat comparison
//! (`core.trustctime`, `core.checkStat`), the racily-smudged zero-size rule, and
//! finally the racy-timestamp fallback which re-reads the file and compares its
//! blob id. Blob content passes through the repository's smudge pipeline
//! (`convert_to_worktree`), so `eol`, `working-tree-encoding`, `ident` and
//! external filter drivers apply exactly as they do for stock git.
//!
//! Not covered, each rejected rather than silently diverging:
//!   * sparse-directory index entries (cone-mode sparse checkout) — git expands
//!     them in place, which this port does not implement.
//!
//! A gitlink (submodule) entry only gets its directory created, which is what
//! git does here too: `checkout-index` never sets `recurse_submodules`, so git's
//! `submodule_from_ce()` always returns `NULL` and it also only calls `mkdir`.
//! Submodule content is populated by neither.
//!
//! Two known divergences from stock git, both narrow:
//!   * An existing submodule directory counts as unchanged here. git additionally
//!     compares the submodule's `HEAD` against the entry id, so for a populated
//!     submodule that has moved, git reports `already exists, no checkout` where
//!     this port stays silent.
//!   * The racy-timestamp content re-check reads the file at the `--prefix`ed
//!     destination; git reads the un-prefixed worktree path. This can only
//!     differ when `--prefix` is combined with a racy index entry.

use anyhow::{bail, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;
use gix::index::entry::stat::Options as StatOptions;
use gix::index::entry::{Mode, Stat};

use super::{Arg, LongOpt};

/// git's `CHECKOUT_ALL` sentinel for `--stage=all`.
const CHECKOUT_ALL: u32 = 4;

/// `cmd_checkout_index()`'s `struct option builtin_checkout_index_options[]`
/// (builtin/checkout-index.c:227-250), in table order, as
/// [`super::resolve_long`] reads it. `--stage` is
/// `OPT_CALLBACK_F(… PARSE_OPT_NONEG …)`; every other entry is an `OPT_BOOL` or
/// `OPT_STRING` and negates, including `--no-create`, whose name already carries
/// the `no-` (so `--create` is that same entry, unset). `-z` is short-only.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "all", neg: true, arg: Arg::None },
    LongOpt { name: "ignore-skip-worktree-bits", neg: true, arg: Arg::None },
    LongOpt { name: "force", neg: true, arg: Arg::None },
    LongOpt { name: "quiet", neg: true, arg: Arg::None },
    LongOpt { name: "no-create", neg: true, arg: Arg::None },
    LongOpt { name: "index", neg: true, arg: Arg::None },
    LongOpt { name: "stdin", neg: true, arg: Arg::None },
    LongOpt { name: "temp", neg: true, arg: Arg::None },
    LongOpt { name: "prefix", neg: true, arg: Arg::Required },
    LongOpt { name: "stage", neg: false, arg: Arg::Required },
];

/// git's usage block, printed verbatim alongside an unknown-option error.
const USAGE: &str = "usage: git checkout-index [<options>] [--] [<file>...]

    -a, --[no-]all        check out all files in the index
    --[no-]ignore-skip-worktree-bits
                          do not skip files with skip-worktree set
    -f, --[no-]force      force overwrite of existing files
    -q, --[no-]quiet      no warning for existing files and files not in index
    -n, --no-create       don't checkout new files
    --create              opposite of --no-create
    -u, --[no-]index      update stat information in the index file
    -z                    paths are separated with NUL character
    --[no-]stdin          read list of paths from the standard input
    --[no-]temp           write the content to temporary files
    --[no-]prefix <string>
                          when creating files, prepend <string>
    --stage (1|2|3|all)   copy out the files from named stage

";

/// Parsed command line for one invocation.
#[derive(Default)]
struct Opts {
    all: bool,                  // -a/--all
    force: bool,                // -f/--force
    quiet: bool,                // -q/--quiet
    not_new: bool,              // -n/--no-create
    refresh_cache: bool,        // -u/--index
    ignore_skip_worktree: bool, // --ignore-skip-worktree-bits
    to_tempfile: bool,          // --temp (implied by --stage=all), settled once the options are parsed
    temp_opt: Option<bool>,     // --temp / --no-temp as given; `None` is git's `to_tempfile = -1`
    nul_term: bool,             // -z
    from_stdin: bool,           // --stdin
    base_dir: String,           // --prefix=<string>
    stage: u32,                 // 0..=3, or CHECKOUT_ALL
}

/// One index entry, lifted out of the index so the index stays free to be
/// mutated for `-u` after all files have been written.
struct Ent {
    path: BString,
    mode: Mode,
    id: ObjectId,
    stat: Stat,
    stage: u32,
    skip_worktree: bool,
    /// git's `is_racy_timestamp()`: the entry's mtime is at or after the index
    /// timestamp, so a matching stat is not proof that the content matches.
    racy: bool,
}

/// Everything the per-entry checkout needs, gathered once.
struct Ctx<'repo> {
    repo: &'repo gix::Repository,
    pipeline: gix::filter::Pipeline<'repo>,
    /// The index the filter pipeline was configured against.
    filter_index: gix::index::File,
    workdir: PathBuf,
    /// Repo-relative directory of the current working directory, `""` or `"…/"`.
    cwd_prefix: String,
    fs: gix::fs::Capabilities,
    stat_opts: StatOptions,
    opts: Opts,
    /// `--temp` names for stages 0..=3, empty when nothing was written.
    topath: [String; 4],
    /// Stat updates to fold back into the index for `-u`.
    stat_updates: Vec<(usize, Stat)>,
    out: Vec<u8>,
}

/// `git checkout-index` — copy files from the index to the working tree.
///
/// With no paths and no `-a` this does nothing and exits 0, which is git's
/// documented "no arguments means no work" contract for scripted use.
pub fn checkout_index(args: &[String]) -> Result<ExitCode> {
    // `show_usage_with_options_if_asked()` (builtin/checkout-index.c:253) is the
    // first thing `cmd_checkout_index` does: a lone `-h` goes to stdout at exit 0,
    // ahead of the index read. Any other `-h` is an unknown switch, as before.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }

    let mut opts = Opts::default();
    let mut files: Vec<String> = Vec::new();

    let mut i = 0;
    let mut end_of_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if end_of_opts {
            files.push(a.to_string());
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
        // above and ahead of parse_long_opt(), so it neither abbreviates nor
        // takes an `=<value>`. This table has no `PARSE_OPT_HIDDEN` entry, so
        // `USAGE_FULL` renders the same block `-h` prints.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }
        if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
            return Ok(code);
        }
        let resolved = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, USAGE))
            }
        };
        let a = resolved.as_ref();
        if let Some(long) = a.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            // Pull `--opt <value>` from the next argument when no `=` was used —
            // git's `get_arg()`, whose refusal is an `error:` line and exit 129
            // with no usage block, not this port's `zvcs: <verb>:` at exit 1.
            let value = |i: &mut usize| -> Result<String> {
                match inline {
                    Some(v) => Ok(v.to_string()),
                    None => {
                        *i += 1;
                        Ok(crate::parseopt::value_at(
                            args,
                            *i,
                            crate::parseopt::OptName::Long(name),
                        )?
                        .to_string())
                    }
                }
            };
            match name {
                "all" => opts.all = true,
                "no-all" => opts.all = false,
                "force" => opts.force = true,
                "no-force" => opts.force = false,
                "quiet" => opts.quiet = true,
                "no-quiet" => opts.quiet = false,
                "no-create" => opts.not_new = true,
                "create" => opts.not_new = false,
                "index" => opts.refresh_cache = true,
                "no-index" => opts.refresh_cache = false,
                "stdin" => opts.from_stdin = true,
                "no-stdin" => opts.from_stdin = false,
                "temp" => opts.temp_opt = Some(true),
                "no-temp" => opts.temp_opt = Some(false),
                "ignore-skip-worktree-bits" => opts.ignore_skip_worktree = true,
                "no-ignore-skip-worktree-bits" => opts.ignore_skip_worktree = false,
                "prefix" => opts.base_dir = value(&mut i)?,
                "no-prefix" => opts.base_dir.clear(),
                "stage" => {
                    let v = value(&mut i)?;
                    if v == "all" {
                        opts.stage = CHECKOUT_ALL;
                    } else {
                        // git inspects only the first byte of the argument.
                        match v.as_bytes().first() {
                            Some(c @ b'1'..=b'3') => opts.stage = u32::from(c - b'0'),
                            _ => return die("stage should be between 1 and 3 or all"),
                        }
                    }
                }
                _ => return unknown_option(&format!("unknown option `{long}'")),
            }
            i += 1;
            continue;
        }
        if a.len() > 1 && a.starts_with('-') {
            for c in a[1..].chars() {
                match c {
                    'a' => opts.all = true,
                    'f' => opts.force = true,
                    'q' => opts.quiet = true,
                    'n' => opts.not_new = true,
                    'u' => opts.refresh_cache = true,
                    'z' => opts.nul_term = true,
                    // parse_options' `internal_help` inside the short-option
                    // loop, which `show_usage_with_options_if_asked()` above
                    // only covers for a lone `-h`.
                    'h' => return Ok(super::show_usage(USAGE)),
                    _ => return unknown_option(&format!("unknown switch `{c}'")),
                }
            }
            i += 1;
            continue;
        }
        files.push(a.to_string());
        i += 1;
    }

    // `if (to_tempfile < 0) to_tempfile = (checkout_stage == CHECKOUT_ALL);` and the refusal of
    // an explicit `--no-temp` beside `--stage=all` (builtin/checkout-index.c:277-281).
    opts.to_tempfile = opts.temp_opt.unwrap_or(opts.stage == CHECKOUT_ALL);
    if !opts.to_tempfile && opts.stage == CHECKOUT_ALL {
        return die("options '--stage=all' and '--no-temp' cannot be used together");
    }
    if opts.all && opts.from_stdin {
        return die("git checkout-index: don't mix '--all' and '--stdin'");
    }
    if opts.all && !files.is_empty() {
        return die("git checkout-index: don't mix '--all' and explicit filenames");
    }
    if opts.from_stdin && !files.is_empty() {
        return die("git checkout-index: don't mix '--stdin' and explicit filenames");
    }
    // git only holds the index lock when neither --prefix nor --temp is in play,
    // so `-u` is silently inert in those modes.
    if !opts.base_dir.is_empty() || opts.to_tempfile {
        opts.refresh_cache = false;
    }

    let repo = crate::setup::discover()?;
    let Some(workdir) = repo.workdir().map(Path::to_path_buf) else {
        return die("this operation must be run in a work tree");
    };
    let cwd_prefix = match repo.prefix()? {
        Some(p) if !p.as_os_str().is_empty() => {
            let mut s = gix::path::into_bstr(p).to_str_lossy().into_owned();
            s.push('/');
            s
        }
        _ => String::new(),
    };

    // `repo_read_index()` reads with `must_exist == 0` (read-cache.c:2216), so a
    // `GIT_INDEX_FILE` naming a file that is not there is an *empty* index and
    // not an error: `git checkout-index -a -f` against one is a silent exit 0.
    let mut index = crate::index_open::or_empty(&repo)?;
    let stat_opts = repo.stat_options()?;
    let index_timestamp = index.timestamp();
    let ents: Vec<Ent> = index
        .entries()
        .iter()
        .map(|e| Ent {
            path: e.path(&index).to_owned(),
            mode: e.mode,
            id: e.id,
            stat: e.stat,
            stage: e.stage_raw(),
            skip_worktree: e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE),
            racy: e.stat.is_racy(index_timestamp, stat_opts),
        })
        .collect();
    if let Some(e) = ents.iter().find(|e| e.mode == Mode::DIR) {
        bail!(
            "unsupported: sparse-directory index entry {:?} (cone-mode sparse checkout is not ported)",
            e.path.to_string()
        );
    }

    let cache = repo.attributes_only(
        &index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
    )?;
    // The only conversion *to* git this command performs is the racy-entry content compare in
    // [`worktree_blob_id`], which is `ce_compare_data()` -> `index_fd(..., flags = 0)`
    // (read-cache.c:210-221). `get_conv_flags(0)` answers a plain 0 (object-file.c:33-41): neither
    // `global_conv_flags_eol` nor `CONV_WRITE_OBJECT`, because nothing here is being stored. So the
    // `core.safecrlf` round-trip check must not run — `git checkout-index` never warns that a
    // working-copy file's line endings would change — and a `working-tree-encoding` that cannot be
    // decoded is reported rather than fatal.
    let mut pipeline = gix::filter::Pipeline::new(&repo, cache.detach())?;
    {
        let options = pipeline.options_mut();
        options.crlf_roundtrip_check = gix::filter::plumbing::pipeline::CrlfRoundTripCheck::Skip;
        options.write_object = gix::filter::plumbing::pipeline::WriteObject::No;
    }
    let mut ctx = Ctx {
        pipeline,
        filter_index: crate::index_open::or_empty(&repo)?,
        repo: &repo,
        workdir,
        cwd_prefix,
        fs: repo.filesystem_options()?,
        stat_opts,
        opts,
        topath: Default::default(),
        stat_updates: Vec::new(),
        out: Vec::new(),
    };

    let mut errs = false;
    if ctx.opts.all {
        errs |= checkout_all(&mut ctx, &ents)?;
    } else {
        let names: Vec<BString> = if ctx.opts.from_stdin {
            match read_stdin_paths(ctx.opts.nul_term)? {
                Some(names) => names,
                None => return die("line is badly quoted"),
            }
        } else {
            files.iter().map(|f| BString::from(crate::rawarg::to_bytes(f).into_owned())).collect()
        };
        for raw in names {
            let name = match crate::pathspec::prefix_path(&repo, raw.as_bstr()) {
                Ok(name) => name,
                Err(message) => {
                    std::io::stdout().write_all(&ctx.out)?;
                    return die(&message);
                }
            };
            errs |= checkout_file(&mut ctx, &ents, name.as_bstr())?;
        }
    }

    std::io::stdout().write_all(&ctx.out)?;

    if ctx.opts.refresh_cache && !ctx.stat_updates.is_empty() {
        let entries = index.entries_mut();
        for (idx, stat) in &ctx.stat_updates {
            entries[*idx].stat = *stat;
            // `fill_stat_cache_info()` (read-cache.c:197): `core.ignoreStat` marks what it records.
            if crate::default_config::assume_unchanged() {
                entries[*idx].flags.insert(gix::index::entry::Flags::ASSUME_VALID);
            }
        }
        // `-u` rewrites the index with the refreshed stat cache
        // (builtin/checkout-index.c:341-347, `write_locked_index()`), and that
        // write honours `index.skipHash` like any other (read-cache.c:2830-2831).
        crate::index_racy::write(ctx.repo, &mut index)?;
    }

    Ok(if errs {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// git's `die()`: `fatal: <msg>` on stderr, exit 128.
fn die(msg: &str) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    Ok(ExitCode::from(128))
}

/// git's parse-options failure: the error, then the usage block, exit 129.
fn unknown_option(msg: &str) -> Result<ExitCode> {
    eprint!("error: {msg}\n{USAGE}");
    Ok(ExitCode::from(129))
}

/// git's `checkout_all()`: walk the whole index, honouring the skip-worktree
/// bit, the requested stage, and the current directory as a path limiter.
fn checkout_all(ctx: &mut Ctx<'_>, ents: &[Ent]) -> Result<bool> {
    let mut errs = false;
    let mut last: Option<&BString> = None;

    for (idx, ent) in ents.iter().enumerate() {
        if !ctx.opts.ignore_skip_worktree && ent.skip_worktree {
            continue;
        }
        if !stage_selected(ent.stage, ctx.opts.stage) {
            continue;
        }
        if !ctx.cwd_prefix.is_empty() && !ent.path.starts_with_str(&ctx.cwd_prefix) {
            continue;
        }
        // A `--temp` listing line covers all stages of one path, so it is
        // flushed when the path changes.
        if ctx.opts.to_tempfile {
            if let Some(prev) = last {
                if prev != &ent.path {
                    let prev = prev.clone();
                    write_tempfile_record(ctx, prev.as_bstr());
                }
            }
        }
        errs |= !checkout_entry(ctx, ents, idx)?;
        last = Some(&ent.path);
    }

    if ctx.opts.to_tempfile {
        if let Some(prev) = last {
            let prev = prev.clone();
            write_tempfile_record(ctx, prev.as_bstr());
        }
    }
    Ok(errs)
}

/// git's `checkout_file()`: check out every stage of `name` that the requested
/// `--stage` selects, and diagnose the reason when nothing was checked out.
fn checkout_file(ctx: &mut Ctx<'_>, ents: &[Ent], name: &BStr) -> Result<bool> {
    let mut pos = ents.partition_point(|e| e.path.as_bstr() < name);
    let mut has_same_name = false;
    let mut is_skipped = true;
    let mut did_checkout = false;
    let mut errs = false;

    while pos < ents.len() {
        let ent = &ents[pos];
        if ent.path.as_bstr() != name {
            break;
        }
        has_same_name = true;
        pos += 1;
        if !ctx.opts.ignore_skip_worktree && ent.skip_worktree {
            break;
        }
        is_skipped = false;
        if !stage_selected(ent.stage, ctx.opts.stage) {
            continue;
        }
        did_checkout = true;
        errs |= !checkout_entry(ctx, ents, pos - 1)?;
    }

    if did_checkout {
        if ctx.opts.to_tempfile {
            write_tempfile_record(ctx, name);
        }
        return Ok(errs);
    }
    // Finding only a stage-0 entry while asking for all stages is not an error.
    if has_same_name && ctx.opts.stage == CHECKOUT_ALL {
        return Ok(false);
    }
    if !ctx.opts.quiet {
        let reason = if !has_same_name {
            "is not in the cache".to_string()
        } else if is_skipped {
            "has skip-worktree enabled; use '--ignore-skip-worktree-bits' to checkout".to_string()
        } else if ctx.opts.stage != 0 {
            format!("does not exist at stage {}", ctx.opts.stage)
        } else {
            "is unmerged".to_string()
        };
        let mut line = b"git checkout-index: ".to_vec();
        line.extend_from_slice(name);
        line.extend_from_slice(format!(" {reason}\n").as_bytes());
        let _ = std::io::stderr().write_all(&line);
    }
    Ok(true)
}

/// git's stage filter: keep an entry whose stage is the requested one, or any
/// conflicted stage when `--stage=all` was given.
fn stage_selected(entry_stage: u32, requested: u32) -> bool {
    entry_stage == requested || (requested == CHECKOUT_ALL && entry_stage != 0)
}

/// git's `checkout_entry_ca()`: decide whether the destination has to be
/// (re)written, then write it. Returns `false` when the entry failed, having
/// already reported why.
fn checkout_entry(ctx: &mut Ctx<'_>, ents: &[Ent], idx: usize) -> Result<bool> {
    // `--temp` never inspects the destination: it always creates a new file.
    if ctx.opts.to_tempfile {
        return write_entry(ctx, ents, idx, true);
    }

    let dest = dest_path(ctx, &ents[idx].path);
    // `check_path()` (entry.c:457-467): a destination that is not below real directories
    // is not there. What `lstat()` finds through a symbolic link is another path's file,
    // and unlinking it to make room lost it.
    let found = match has_dirs_only_path(ctx, &dest) {
        true => gix::index::fs::Metadata::from_path_no_follow(&dest),
        false => Err(std::io::ErrorKind::NotFound.into()),
    };
    match found {
        Ok(md) => {
            if !entry_changed(ctx, &ents[idx], &md, &dest)? {
                return Ok(true);
            }
            if !ctx.opts.force {
                if !ctx.opts.quiet {
                    eprintln!(
                        "{} already exists, no checkout",
                        display_path(ctx, &ents[idx].path)
                    );
                }
                return Ok(false);
            }
            // ```c
            // if (S_ISDIR(st.st_mode)) {
            //         /* If it is a gitlink, leave it alone! */
            //         if (S_ISGITLINK(ce->ce_mode))
            //                 return 0;
            //         …
            //         remove_subtree(&path);
            // } else if (unlink(path.buf))
            //         return error_errno("unable to unlink old '%s'", path.buf);
            // ```
            //
            // (entry.c:557-577.) A directory in the way is emptied *recursively*
            // — `remove_dir()` alone only ever removes an empty one, so a
            // `path0/` holding a file survived and the create below failed with
            // EEXIST where git overwrites. A gitlink entry keeps whatever
            // directory is there and is reported as done.
            if md.is_dir() {
                if ents[idx].mode == Mode::COMMIT {
                    return Ok(true);
                }
                remove_subtree(&dest)?;
            } else if let Err(e) = std::fs::remove_file(&dest) {
                eprintln!(
                    "error: unable to unlink old '{}': {}",
                    display_path(ctx, &ents[idx].path),
                    crate::external::strerror(&e)
                );
                return Ok(false);
            }
        }
        // Nothing there: `-n` means "refresh only", so skip creating it.
        Err(_) if ctx.opts.not_new => return Ok(true),
        Err(_) => {}
    }

    let ok = write_entry(ctx, ents, idx, false)?;
    if ok && ctx.opts.refresh_cache {
        if let Ok(md) = gix::index::fs::Metadata::from_path_no_follow(&dest) {
            if let Ok(stat) = Stat::from_fs(&md) {
                ctx.stat_updates.push((idx, stat));
            }
        }
    }
    Ok(ok)
}

/// git's `ie_match_stat()` restricted to what `checkout-index` asks of it:
/// mode/type change, the configured stat comparison, the racily-smudged
/// zero-size rule, and the racy-timestamp content fallback.
fn entry_changed(
    ctx: &mut Ctx<'_>,
    ent: &Ent,
    md: &gix::index::fs::Metadata,
    dest: &Path,
) -> Result<bool> {
    if ent
        .mode
        .change_to_match_fs(md, ctx.fs.symlink, ctx.fs.executable_bit)
        .is_some()
    {
        return Ok(true);
    }
    // A gitlink is only ever compared by type; its HEAD is not consulted here.
    if ent.mode == Mode::COMMIT {
        return Ok(false);
    }

    let fs_stat = Stat::from_fs(md)?;
    if !fs_stat.matches(&ent.stat, ctx.stat_opts) {
        return Ok(true);
    }
    // A zero recorded size marks an entry that was smudged by a previous racy
    // detection; only the empty blob may legitimately have one.
    if ent.stat.size == 0 && !ent.id.is_empty_blob() {
        return Ok(true);
    }
    if !ent.racy {
        return Ok(false);
    }
    // Racy: the stat cannot be trusted, so compare content like git's
    // `ce_modified_check_fs()` does.
    Ok(worktree_blob_id(ctx, ent, md, dest)? != ent.id)
}

/// The blob id the file at `dest` would have, with the clean pipeline applied to
/// regular files and a symlink's target taken verbatim.
fn worktree_blob_id(
    ctx: &mut Ctx<'_>,
    ent: &Ent,
    md: &gix::index::fs::Metadata,
    dest: &Path,
) -> Result<ObjectId> {
    let data = if md.is_symlink() {
        gix::path::into_bstr(std::fs::read_link(dest)?).into_owned()
    } else {
        let rela = gix::path::from_bstr(ent.path.as_bstr()).into_owned();
        let file = std::fs::File::open(dest)?;
        let mut converted = ctx
            .pipeline
            .convert_to_git(file, &rela, &ctx.filter_index)?;
        let mut buf = Vec::new();
        std::io::copy(&mut converted, &mut buf)?;
        buf.into()
    };
    Ok(gix::objs::compute_hash(
        ctx.repo.object_hash(),
        gix::objs::Kind::Blob,
        &data,
    )?)
}

/// git's `write_entry()`: materialise one index entry, either at its worktree
/// destination or, for `--temp`, as a fresh temporary file at the worktree root.
fn write_entry(ctx: &mut Ctx<'_>, ents: &[Ent], idx: usize, to_tempfile: bool) -> Result<bool> {
    let ent = &ents[idx];
    let dest = dest_path(ctx, &ent.path);

    match ent.mode {
        Mode::SYMLINK => {
            let target = ctx.repo.find_object(ent.id)?.data.clone();
            // Without `--temp` and with real symlink support, the blob content is
            // the link target; otherwise the content lands in a regular file.
            if !to_tempfile && ctx.fs.symlink {
                create_directories(ctx, &dest)?;
                if let Err(e) = create_symlink(&dest, &target) {
                    eprintln!(
                        "error: unable to create symlink {}: {}",
                        display_path(ctx, &ent.path),
                        crate::external::strerror(&e)
                    );
                    return Ok(false);
                }
                return Ok(true);
            }
            let name = ".merge_link_XXXXXX";
            write_regular(ctx, ents, idx, &dest, &target, to_tempfile, name)
        }
        Mode::FILE | Mode::FILE_EXECUTABLE => {
            let blob = ctx.repo.find_object(ent.id)?.data.clone();
            let rela = ent.path.clone();
            // `convert_to_working_tree()` reports a failed `required` smudge driver with
            // `die()` (convert.c:1517-1518), which is `fatal:` and exit 128 — not a per-entry
            // `error:` that lets the walk carry on, and not this command's own exit 1. git leaves
            // the entries it already wrote behind, so nothing is undone here either.
            let mut converted = match ctx.pipeline.convert_to_worktree(
                &blob,
                rela.as_bstr(),
                gix::filter::plumbing::driver::apply::Delay::Forbid,
            ) {
                Ok(converted) => converted,
                Err(err) => {
                    eprintln!("fatal: {err}");
                    std::process::exit(128);
                }
            };
            let mut data = Vec::new();
            std::io::copy(&mut converted, &mut data)?;
            drop(converted);
            let name = ".merge_file_XXXXXX";
            write_regular(ctx, ents, idx, &dest, &data, to_tempfile, name)
        }
        Mode::COMMIT => {
            if to_tempfile {
                eprintln!(
                    "error: cannot create temporary submodule {}",
                    ent.path.to_str_lossy()
                );
                return Ok(false);
            }
            create_directories(ctx, &dest)?;
            if std::fs::create_dir(&dest).is_err() {
                eprintln!(
                    "error: cannot create submodule directory {}",
                    display_path(ctx, &ent.path)
                );
                return Ok(false);
            }
            Ok(true)
        }
        _ => {
            eprintln!(
                "error: unknown file mode for {} in index",
                display_path(ctx, &ent.path)
            );
            Ok(false)
        }
    }
}

/// Create a regular file holding `data`, either at `dest` or, for `--temp`, at a
/// fresh `<template>` name in the worktree root whose name is recorded for the
/// listing. Temporary files always get mode 0666; real checkouts get 0777 when
/// the entry is executable, so the process umask decides the final bits.
fn write_regular(
    ctx: &mut Ctx<'_>,
    ents: &[Ent],
    idx: usize,
    dest: &Path,
    data: &[u8],
    to_tempfile: bool,
    template: &str,
) -> Result<bool> {
    if to_tempfile {
        match create_tempfile(&ctx.workdir, template, data) {
            Ok(name) => {
                ctx.topath[ents[idx].stage as usize] = name;
                Ok(true)
            }
            Err(e) => {
                eprintln!("error: unable to create temporary file: {e}");
                Ok(false)
            }
        }
    } else {
        let exec = ents[idx].mode == Mode::FILE_EXECUTABLE;
        create_directories(ctx, dest)?;
        match create_file(dest, exec, data) {
            Ok(()) => Ok(true),
            Err(e) => {
                eprintln!(
                    "error: unable to create file {}: {}",
                    display_path(ctx, &ents[idx].path),
                    crate::external::strerror(&e)
                );
                Ok(false)
            }
        }
    }
}

/// ```c
/// static void remove_subtree(struct strbuf *path)
/// {
///         DIR *dir = opendir(path->buf);
///         …
///         while ((de = readdir_skip_dot_and_dotdot(dir)) != NULL) {
///                 …
///                 if (S_ISDIR(st.st_mode))
///                         remove_subtree(path);
///                 else if (unlink(path->buf))
///                         die_errno("cannot unlink '%s'", path->buf);
///                 …
///         }
///         closedir(dir);
///         if (rmdir(path->buf))
///                 die_errno("cannot rmdir '%s'", path->buf);
/// }
/// ```
///
/// (entry.c:60-84.) Depth-first, symlinks unlinked rather than followed — which
/// `remove_dir_all()` also guarantees — and every failure is fatal.
fn remove_subtree(path: &Path) -> Result<()> {
    if let Err(e) = std::fs::remove_dir_all(path) {
        crate::git_fatal!("cannot rmdir '{}': {e}", path.display());
    }
    Ok(())
}

/// ```c
/// if (has_dirs_only_path(buf, len, state->base_dir_len))
///         continue; /* ok, it is already a directory. */
///
/// if (mkdir(buf, 0777)) {
///         if (errno == EEXIST && state->force &&
///             !unlink_or_warn(buf) && !mkdir(buf, 0777))
///                 continue;
///         die_errno("cannot create directory at '%s'", buf);
/// }
/// ```
///
/// (`create_directories()`, entry.c:19-58.) Each leading component is made in
/// turn, and under `--force` one that is *not* a directory — a symlink standing
/// where a directory belongs, which is how `path3 -> path2` gets in the way —
/// is unlinked and remade. `has_dirs_only_path()` tests the component with
/// `lstat()` beyond `base_dir_len`, so a symlink to a directory does not count
/// as one there; inside the `--prefix` it uses `stat()` and one does.
/// `create_dir_all()` alone was happy to follow such a symlink and wrote the
/// entry through it.
fn create_directories(ctx: &Ctx<'_>, dest: &Path) -> Result<()> {
    let Some(parent) = dest.parent() else {
        return Ok(());
    };
    // Everything at or above the worktree root is git's business, not ours: it
    // is `state->base_dir`'s own prefix, which git leaves to `mkdir` too.
    let Ok(rel) = parent.strip_prefix(&ctx.workdir) else {
        std::fs::create_dir_all(parent)?;
        return Ok(());
    };
    // `base_dir_len` is a *byte* length, not a component count: `--prefix=tmp-`
    // is four bytes, so the component `tmp-path1` (nine) lies beyond it and is
    // tested with `lstat()`. Measuring in components would have put that whole
    // component inside the prefix and followed the symlink standing there.
    let base_dir_len = ctx.opts.base_dir.len();

    let mut at = ctx.workdir.clone();
    let mut so_far = 0usize;
    for comp in rel.components() {
        at.push(comp);
        so_far += comp.as_os_str().len() + usize::from(so_far > 0);
        if is_leading_dir(&at, so_far <= base_dir_len) {
            continue;
        }
        let die = |e: std::io::Error| -> anyhow::Error {
            let shown = at.strip_prefix(&ctx.workdir).unwrap_or(&at).display();
            crate::fatal::die(format!("cannot create directory at '{shown}': {}", crate::external::strerror(&e)))
        };
        match std::fs::create_dir(&at) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && ctx.opts.force => {
                if std::fs::remove_file(&at).is_ok() && std::fs::create_dir(&at).is_ok() {
                    continue;
                }
                return Err(die(e));
            }
            Err(e) => return Err(die(e)),
        }
    }
    Ok(())
}

/// Whether `at` is a directory to `has_dirs_only_path()` (symlinks.c:267-290): a symbolic
/// link to one counts inside the `--prefix` alone.
fn is_leading_dir(at: &Path, within_prefix: bool) -> bool {
    match within_prefix {
        true => std::fs::metadata(at),
        false => std::fs::symlink_metadata(at),
    }
    .is_ok_and(|m| m.is_dir())
}

/// `has_dirs_only_path(path, slash - path, state->base_dir_len)` for the directories above
/// `dest`.
fn has_dirs_only_path(ctx: &Ctx<'_>, dest: &Path) -> bool {
    let Some(Ok(rel)) = dest.parent().map(|parent| parent.strip_prefix(&ctx.workdir)) else {
        return true;
    };
    let mut at = ctx.workdir.clone();
    let mut so_far = 0usize;
    rel.components().all(|comp| {
        at.push(comp);
        so_far += comp.as_os_str().len() + usize::from(so_far > 0);
        is_leading_dir(&at, so_far <= ctx.opts.base_dir.len())
    })
}

/// git's `create_file()`: `O_CREAT|O_EXCL` with 0777 or 0666 so the umask applies.
#[cfg(unix)]
fn create_file(path: &Path, executable: bool, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if executable { 0o777 } else { 0o666 })
        .open(path)?;
    f.write_all(data)
}

#[cfg(not(unix))]
fn create_file(path: &Path, _executable: bool, data: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(data)
}

#[cfg(unix)]
fn create_symlink(path: &Path, target: &[u8]) -> std::io::Result<()> {
    std::os::unix::fs::symlink(gix::path::from_byte_slice(target), path)
}

#[cfg(not(unix))]
fn create_symlink(path: &Path, target: &[u8]) -> std::io::Result<()> {
    create_file(path, false, target)
}

#[cfg(unix)]
fn create_owner_only_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)
}

#[cfg(not(unix))]
fn create_owner_only_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    create_file(path, false, data)
}

/// libc's `mkstemp()` on a `XXXXXX` template: replace the six trailing
/// `X`s with characters from git's alphabet until an exclusive create succeeds.
/// The file is created in `dir` and its bare name is returned.
fn create_tempfile(dir: &Path, template: &str, data: &[u8]) -> std::io::Result<String> {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let stem = template.trim_end_matches('X');

    let mut seed = seed();
    for _ in 0..1000 {
        let mut name = String::with_capacity(template.len());
        name.push_str(stem);
        for _ in 0..template.len() - stem.len() {
            // xorshift64: enough spread for a filename, no dependency needed.
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            name.push(LETTERS[(seed % LETTERS.len() as u64) as usize] as char);
        }
        // `open_output_fd()` makes the file with libc's `mkstemp()` (entry.c:109-112), which
        // creates it `0600`: a temporary checkout is readable by its owner alone.
        match create_owner_only_file(&dir.join(&name), data) {
            Ok(()) => return Ok(name),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not find an unused temporary file name",
    ))
}

/// A per-call seed for the temporary-name generator.
fn seed() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let n = nanos
        ^ (u64::from(std::process::id()) << 32)
        ^ COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    if n == 0 {
        0x2545_f491_4f6c_dd1d
    } else {
        n
    }
}

/// git's `write_tempfile_record()`: emit the `tempname TAB path RS` line (or the
/// three-name `--stage=all` form) and clear the recorded names.
fn write_tempfile_record(ctx: &mut Ctx<'_>, name: &BStr) {
    let mut have_tempname = false;
    let mut line: Vec<u8> = Vec::new();

    if ctx.opts.stage == CHECKOUT_ALL {
        have_tempname = ctx.topath[1..4].iter().any(|t| !t.is_empty());
        if have_tempname {
            for i in 1..4 {
                if i > 1 {
                    line.push(b' ');
                }
                if ctx.topath[i].is_empty() {
                    line.push(b'.');
                } else {
                    line.extend_from_slice(ctx.topath[i].as_bytes());
                }
            }
        }
    } else if !ctx.topath[ctx.opts.stage as usize].is_empty() {
        have_tempname = true;
        line.extend_from_slice(ctx.topath[ctx.opts.stage as usize].as_bytes());
    }

    if have_tempname {
        line.push(b'\t');
        let rel = relative_path(name, &ctx.cwd_prefix);
        line.extend_from_slice(quote_c_style(&rel).as_bytes());
        line.push(if ctx.opts.nul_term { b'\0' } else { b'\n' });
        ctx.out.extend_from_slice(&line);
    }
    ctx.topath = Default::default();
}

/// Where an entry is written: the worktree root, plus `--prefix`, plus the
/// repo-relative entry path.
fn dest_path(ctx: &Ctx<'_>, path: &BString) -> PathBuf {
    let mut joined = BString::from(ctx.opts.base_dir.as_str());
    joined.extend_from_slice(path);
    ctx.workdir.join(gix::path::from_bstr(joined.as_bstr()))
}

/// The path git names in its diagnostics: `--prefix` plus the entry path, always
/// relative to the worktree root (git runs with that as its current directory).
fn display_path(ctx: &Ctx<'_>, path: &BString) -> String {
    format!("{}{}", ctx.opts.base_dir, path.to_str_lossy())
}

/// git's `relative_path()`: express the repo-relative `path` relative to the
/// repo-relative directory `prefix`, using `../` to climb where needed.
fn relative_path(path: &BStr, prefix: &str) -> BString {
    if prefix.is_empty() {
        return path.to_owned();
    }
    let path_s = path.to_str_lossy();
    let path_parts: Vec<&str> = path_s.split('/').collect();
    let prefix_parts: Vec<&str> = prefix.trim_end_matches('/').split('/').collect();

    let common = path_parts
        .iter()
        .zip(prefix_parts.iter())
        // The last path component is the file name, never a directory to share.
        .take(path_parts.len().saturating_sub(1))
        .take_while(|(a, b)| a == b)
        .count();

    let mut out = String::new();
    for _ in common..prefix_parts.len() {
        out.push_str("../");
    }
    out.push_str(&path_parts[common..].join("/"));
    BString::from(out)
}

/// `quote_c_style()`: the name verbatim unless some byte needs escaping, in which
/// case the whole name double-quoted with C escapes. The table and the
/// `core.quotePath` flag it reads live in [`crate::quote`], shared with every
/// other verb that prints a path.
fn quote_c_style(bytes: &[u8]) -> String {
    crate::quote::quoted_name_string(bytes)
}

/// Read the `--stdin` path list the way `getline_fn = nul_term_line ?
/// strbuf_getline_nul : strbuf_getline_lf` does (builtin/checkout-index.c:319-331):
/// only the separator is stripped — a CRLF line names a path ending in `\r` —
/// and only EOF ends the loop, so an empty record in the middle is the empty
/// path (`git checkout-index:  is not in the cache`) while the piece after a
/// final separator is no record. Without `-z` a leading `"` marks a C-quoted
/// record; `None` reports one that git would reject as badly quoted.
fn read_stdin_paths(nul_term: bool) -> Result<Option<Vec<BString>>> {
    use std::io::Read;
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw)?;

    let sep = if nul_term { b'\0' } else { b'\n' };
    let mut out = Vec::new();
    let mut records: Vec<&[u8]> = raw.split(|&b| b == sep).collect();
    if records.last().is_some_and(|last| last.is_empty()) {
        records.pop();
    }
    for record in records {
        if nul_term {
            out.push(BString::from(record));
            continue;
        }
        // `strbuf_getline()` hands `prefix_path()` a `char *`, so every reader
        // below sees the record only as far as its first NUL — a NUL-separated
        // payload fed to this newline reader is one record that ends at the
        // first path, and the rest is silently dropped. Measured on stock
        // 2.55.0: `update-index --verbose --stdin` with
        // `with space.txt\0src/lib.rs\0` prints one `add` line at exit 0, and
        // `checkout-index --stdin -f` checks out one file. Keeping the NUL in
        // the record instead looks up a path no index can hold and reports
        // `is not in the cache`.
        let record = &record[..record.iter().position(|&b| b == 0).unwrap_or(record.len())];
        if record.first() == Some(&b'"') {
            match unquote_c_style(record) {
                Some(decoded) => out.push(decoded),
                None => return Ok(None),
            }
        } else {
            out.push(BString::from(record));
        }
    }
    Ok(Some(out))
}

/// git's `unquote_c_style()`: decode a `"`-delimited, backslash-escaped record.
fn unquote_c_style(input: &[u8]) -> Option<BString> {
    let mut out = Vec::new();
    let mut it = input.strip_prefix(b"\"")?.iter().copied();
    loop {
        let b = it.next()?;
        match b {
            b'"' => return Some(BString::from(out)),
            b'\\' => {
                let e = it.next()?;
                match e {
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'v' => out.push(0x0b),
                    b'"' | b'\\' => out.push(e),
                    b'0'..=b'7' => {
                        // One to three octal digits, as git's decoder accepts.
                        let mut v = u32::from(e - b'0');
                        let mut peek = it.clone();
                        for _ in 0..2 {
                            match peek.next() {
                                Some(d @ b'0'..=b'7') => {
                                    v = v * 8 + u32::from(d - b'0');
                                    it.next();
                                }
                                _ => break,
                            }
                        }
                        out.push(v as u8);
                    }
                    _ => return None,
                }
            }
            b => out.push(b),
        }
    }
}
