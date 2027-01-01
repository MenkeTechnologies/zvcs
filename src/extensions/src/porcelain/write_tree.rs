//! `git write-tree` — create a tree object from the current index.
//!
//! Covered: the whole documented surface — `--missing-ok` / `--no-missing-ok`,
//! `--prefix=<prefix>/` (and the separate-argument `--prefix <prefix>/`) /
//! `--no-prefix`, and `-h`. Stdout is the 40-hex tree id plus a newline, exactly
//! as stock git prints it. The failure paths (unmerged index, missing object,
//! unknown prefix, bad usage) reproduce git's stderr text and exit codes.
//!
//! The tree itself comes from the index's `TREE` (cache-tree) extension, exactly
//! as `write_index_as_tree()` (cache-tree.c:797-831) builds it: unchanged
//! directories are reused from the extension and only the invalidated ones are
//! re-serialised, and the refreshed extension is written back to the index
//! afterwards — "Not being able to write is fine -- we are only interested in
//! updating the cache-tree part" (cache-tree.c:820-825).
//!
//! This module also owns the object-database glue
//! ([`RepoOdb`], [`refresh_cache_tree`]) that the other index-writing verbs use,
//! because it is the one whose whole job is turning an index into a tree.

use anyhow::Result;
use std::process::ExitCode;

use gix::bstr::ByteSlice;
use gix::index::entry::Stage;
use gix::index::extension::tree::update as cache_tree;
use gix::objs::tree::EntryMode;

/// Stock git's `write-tree` usage block, byte-for-byte (208 bytes), including
/// the trailing blank line. Printed on `-h` (stdout) and after the `error:`
/// line for a usage error (stderr).
/// `cmd_write_tree()`'s `struct option write_tree_options[]`
/// (builtin/write-tree.c), in table order, as [`super::resolve_long`] reads it.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "missing-ok",                  neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "prefix",                      neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "ignore-cache-tree",           neg: true,  arg: super::Arg::None },
];

const USAGE: &str = "usage: git write-tree [--missing-ok] [--prefix=<prefix>/]\n\
                     \n\
                     \x20   --[no-]missing-ok     allow missing objects\n\
                     \x20   --[no-]prefix <prefix>/\n\
                     \x20                         write tree object for a subdirectory <prefix>\n\
                     \n";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]ignore-cache-tree`.
/// Captured byte-for-byte from stock git 2.55.0's `git write-tree --help-all`.
const USAGE_ALL: &str = r#"usage: git write-tree [--missing-ok] [--prefix=<prefix>/]

    --[no-]missing-ok     allow missing objects
    --[no-]prefix <prefix>/
                          write tree object for a subdirectory <prefix>
    --[no-]ignore-cache-tree
                          only useful for debugging

"#;

/// git reports at most this many unmerged index entries before printing `...`
/// and giving up (`cache-tree.c`'s counter is global across directories, which
/// a flat walk of the index in path order reproduces).
const MAX_UNMERGED_REPORTED: usize = 10;

/// `git write-tree` — build a tree object from the index and print its id.
///
/// Supported forms (matching stock git byte-for-byte, including exit codes):
///   * `git write-tree`                       → id of the tree the index names
///   * `--missing-ok` / `--no-missing-ok`     → skip/perform the odb presence check
///   * `--prefix=<prefix>/`, `--prefix <p>/`, `--no-prefix` → id of a sub-tree
///   * `-h`                                   → usage on stdout, exit 0
///
/// Extra positional arguments are ignored, as stock git ignores them.
pub fn write_tree(args: &[String]) -> Result<ExitCode> {
    // Dispatch may or may not include the verb itself at index 0; `write-tree`
    // has no positional of its own, so dropping a leading copy is unambiguous.
    let args = match args.first().map(String::as_str) {
        Some("write-tree") => &args[1..],
        _ => args,
    };

    let mut missing_ok = false;
    let mut ignore_cache_tree = false;
    let mut prefix: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        // Respell a unique abbreviation as the name it resolves to, so an
        // abbreviation lands on the arm its full spelling lands on.
        let canonical;
        if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
            return Ok(code);
        }
        let a = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, USAGE))
            }
        };
        match a {
            "-h" => {
                return Ok(super::show_usage(USAGE));
            }
            // `if (internal_help && !strcmp(arg + 2, "help-all"))`
            // (parse-options.c:1122): an exact match, never an abbreviation and
            // never with an `=<value>`, rendering `USAGE_FULL`.
            "--help-all" => {
                return Ok(super::show_usage(USAGE_ALL));
            }
            // `--ignore-cache-tree` (builtin/write-tree.c:37, "only useful for
            // debugging") makes git recompute every tree instead of reusing the
            // index's `TREE` extension: `write_index_as_tree_internal()` frees the
            // cache-tree outright and declares it invalid (cache-tree.c:751-754), so
            // every directory is re-serialised from the entries.
            "--ignore-cache-tree" => ignore_cache_tree = true,
            "--no-ignore-cache-tree" => ignore_cache_tree = false,
            "--missing-ok" => missing_ok = true,
            "--no-missing-ok" => missing_ok = false,
            "--no-prefix" => prefix = None,
            // End-of-options: everything after `--` or `--end-of-options`
            // (parse-options.c:1112-1124) is a positional, which write-tree
            // ignores. Options seen before it still apply.
            "--" | "--end-of-options" => break,
            "--prefix" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    // `get_arg()`'s `error()` is a plain `PARSE_OPT_ERROR`, which
                    // `parse_options()` turns into `exit(129)` without the usage
                    // block (parse-options.c:60, :1210-1211).
                    eprintln!("error: option `prefix' requires a value");
                    return Ok(ExitCode::from(129));
                };
                prefix = Some(v.clone());
            }
            s if s.starts_with("--prefix=") => {
                prefix = Some(s["--prefix=".len()..].to_string());
            }
            s if s.starts_with("--") => {
                return Ok(usage_error(&format!("unknown option `{}'", &s[2..])));
            }
            s if s.starts_with('-') && s.len() > 1 => {
                // git's parse-options reports the first unrecognised short switch.
                let c = s[1..].chars().next().unwrap_or('-');
                return Ok(usage_error(&format!("unknown switch `{c}'")));
            }
            // Stock git accepts and ignores stray positionals here.
            _ => {}
        }
        i += 1;
    }

    let repo = crate::setup::discover()?;
    // Serialize against other zvcs writers: this appends tree objects to the odb
    // while reading the index, exactly like the tree-build phase of `commit`.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // `hold_lock_file_for_update(&lock_file, index_path, LOCK_DIE_ON_ERROR)`
    // comes before the index is read (cache-tree.c:816), so a lock git cannot
    // create is `unable_to_lock_die()`'s message at 128 whatever the index
    // holds. The lock is committed by the write below and rolled back on every
    // other way out (cache-tree.c:832, :842).
    let index_path = repo.index_path();
    let held = match gix::lock::File::acquire_to_update_resource(&index_path, gix::lock::acquire::Fail::Immediately, None)
    {
        Ok(held) => held,
        Err(err) => {
            let errno = match err {
                gix::lock::acquire::Error::Io(e) => {
                    let mut lock_path = index_path.clone().into_os_string();
                    lock_path.push(".lock");
                    lock_errno(std::path::Path::new(&lock_path), &e)
                }
                gix::lock::acquire::Error::PermanentlyLocked { .. } => super::pack_refs::eexist(),
            };
            eprintln!("fatal: {}", gix::lock::pid::unable_to_lock_message(&index_path, &errno));
            return Ok(ExitCode::from(128));
        }
    };

    // An absent index file is an empty index, and yields git's empty-tree id.
    let mut index = open_index_for_update(&repo)?;
    if ignore_cache_tree {
        index.remove_tree();
    }

    let (tree_id, changed) = match update_cache_tree(&repo, &mut index, missing_ok)? {
        Ok(updated) => updated,
        Err(err) => {
            report_tree_build_failure(&err);
            eprintln!("fatal: git-write-tree: error building trees");
            return Ok(ExitCode::from(128));
        }
    };

    // `--prefix` is looked up in the cache-tree that was just brought up to
    // date, not in the tree objects (cache-tree.c:772-776): a directory a sparse
    // index keeps collapsed has no cache-tree node below it, so `out/deep/` is
    // `not found` there even though the tree object holds it. The trees are on
    // disk either way, exactly as with stock git when the prefix does not exist.
    let out_id = match prefix.as_deref() {
        None => tree_id,
        Some(p) => match cache_tree_find(&index, p.as_bytes()) {
            Some(subtree) => subtree.id,
            None => {
                eprintln!("fatal: git-write-tree: prefix {p} not found");
                return Ok(ExitCode::from(128));
            }
        },
    };
    if changed {
        write_refreshed_cache_tree_holding(&repo, &mut index, held)?;
    }

    println!("{out_id}");
    Ok(ExitCode::SUCCESS)
}

/// The two object-database operations `cache_tree_update()` performs, bound to a
/// repository: `odb_has_object()` (cache-tree.c:337, :445) and
/// `odb_write_object_ext(..., OBJ_TREE, ...)` (cache-tree.c:501).
///
/// `gix-index` deliberately has no repository handle, so it names these as a trait
/// and lets its caller supply them; this is that supply for every verb in this
/// binary.
pub(crate) struct RepoOdb<'repo> {
    /// The repository whose odb answers the presence checks and takes the trees.
    pub(crate) repo: &'repo gix::Repository,
}

impl cache_tree::Odb for RepoOdb<'_> {
    fn has_object(&self, id: &gix::hash::oid) -> bool {
        use gix::objs::Exists;
        // The empty tree is present in every repository whether or not anyone ever
        // stored it: git's object database always carries a synthetic in-memory
        // source holding exactly that object (`odb/source-inmemory.c:18-31`), so
        // `odb_has_object()` answers yes for it in a repository with no objects at
        // all. gitoxide synthesises it when *reading* but not when asked whether it
        // exists, which would otherwise make the cache-tree of an empty index
        // permanently invalid.
        id == gix::ObjectId::empty_tree(self.repo.object_hash()) || self.repo.objects.exists(id)
    }

    fn write_tree(
        &self,
        tree: &[u8],
    ) -> std::result::Result<gix::ObjectId, Box<dyn std::error::Error + Send + Sync + 'static>> {
        // `odb_write_object_ext()` returns early for a tree some source already
        // holds (odb/source-loose.c:614-619), so re-serialising an existing tree
        // never needs a writable object directory.
        crate::odb_write::write_object(self.repo, gix::object::Kind::Tree, tree).map_err(Into::into)
    }
}

/// `index.threads` as `repo_config_get_index_threads()` resolves it (config.c:2533-2552):
/// the `GIT_TEST_INDEX_THREADS` override first, then the key read as bool-or-int, where
/// `true` is `0` ("one thread per core"), `false` is `1`, and a number is itself. `None`
/// is git's "not configured", which every caller turns into one thread.
fn index_threads(repo: &gix::Repository) -> Option<u32> {
    // `val = git_env_ulong("GIT_TEST_INDEX_THREADS", 0); if (val) ...` — a zero or unparsable
    // value falls through to the config, which is what `git_env_ulong`'s default does.
    if let Some(val) = std::env::var("GIT_TEST_INDEX_THREADS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v != 0)
    {
        return Some(val);
    }
    let snap = repo.config_snapshot();
    let raw = snap.string("index.threads")?;
    let raw = raw.to_str().ok()?.trim().to_owned();
    Some(match raw.to_ascii_lowercase().as_str() {
        // `git_parse_maybe_bool_text()` (parse.c:166-181), which compares with
        // `strcasecmp` and returns *false* for an empty value (`if (!*value) return 0`).
        // A bare `[index] threads` with no value at all is git's `true`, but gix reports
        // no string for such a key, so it arrives here as "unset" — one thread instead of
        // one per core. The two only differ above 20 000 entries, below which the
        // per-core path produces no offset table either (`cache_nr / THREAD_COST`).
        "" | "false" | "no" | "off" => 1,
        "true" | "yes" | "on" => 0,
        other => other.parse::<u32>().ok()?,
    })
}

/// How many threads the next index write should size its `IEOT` extension for, or `None` when
/// git would write none at all.
///
/// This is `do_write_index()`'s gate, which needs the repository and so cannot live in
/// `gix-index`:
///
/// ```text
/// if (!HAVE_THREADS || repo_config_get_index_threads(the_repository, &nr_threads))
///         nr_threads = 1;
///
/// if (nr_threads != 1 && record_ieot()) {
/// ```
/// (read-cache.c:2874-2877), with `record_ieot()` (read-cache.c:2788-2801) being
/// `index.recordOffsetTable` when it is set, and otherwise "written by default if the user
/// explicitly requested threaded index reads" — i.e. `index.threads` set to anything but one
/// thread.
///
/// Both halves have to hold, which is why `index.recordOffsetTable=true` on its own writes no
/// offset table: `nr_threads` is still 1 there. Verified against stock git 2.55.0, which leaves
/// such an index at `TREE` alone.
///
/// The block count, and whether there are enough blocks to be worth writing at all, is decided
/// by `gix-index` at write time — see
/// [`gix::index::extension::index_entry_offset_table::entries_per_block()`].
pub(crate) fn offset_table_threads(repo: &gix::Repository) -> Option<u32> {
    let nr_threads = index_threads(repo).unwrap_or(1);
    if nr_threads == 1 {
        return None;
    }
    let record = repo
        .config_snapshot()
        .boolean("index.recordOffsetTable")
        // Unset: the default is "threading was asked for", which `nr_threads != 1` already is.
        .unwrap_or(true);
    record.then_some(nr_threads)
}

/// Attach the `IEOT` decision to `index` so its next write carries the extension exactly when
/// stock git's would — the one line every `do_write_index()` caller gets for free in C, because
/// there the decision is made inside the writer.
pub(crate) fn prepare_offset_table(repo: &gix::Repository, index: &mut gix::index::File) {
    index.set_offset_table_threads(offset_table_threads(repo));
}

/// Bring `index`'s cache-tree up to date with its entries and hand back the root
/// tree id, writing the index back when — and only when — that changed something.
///
/// This is `write_index_as_tree()` (cache-tree.c:797-831) with the lock handling
/// left to the caller:
///
/// * a cache-tree that is *fully valid* — every node has a count and its tree
///   object is still in the odb (`cache_tree_fully_valid()`, cache-tree.c:278-292)
///   — already names the answer, so nothing is written at all. This is what makes
///   a second `write-tree` over an untouched index free, and why it must not
///   rewrite the index file: `was_valid` gates the `write_locked_index()` call
///   (cache-tree.c:818).
/// * otherwise `cache_tree_update()` re-serialises exactly the invalidated
///   directories, and the index is rewritten so the refreshed extension is there
///   for the next reader — stock git included.
///
/// The returned `Err` is the raw failure so each verb can render git's own wording
/// for it; see [`report_tree_build_failure`] for the `write-tree` phrasing.
pub(super) fn refresh_cache_tree(
    repo: &gix::Repository,
    index: &mut gix::index::File,
    missing_ok: bool,
) -> Result<std::result::Result<gix::ObjectId, cache_tree::Error>> {
    match update_cache_tree(repo, index, missing_ok)? {
        Ok((id, changed)) => {
            if changed {
                write_refreshed_cache_tree(repo, index)?;
            }
            Ok(Ok(id))
        }
        Err(err) => Ok(Err(err)),
    }
}

/// `write_index_as_tree_internal()` (cache-tree.c:741-795) without the write that
/// follows it: the root tree id, and whether `cache_tree_update()` changed the
/// extension (`!was_valid`, cache-tree.c:818). `write-tree --prefix` looks its
/// subtree up between the two, and a prefix that is not there leaves the index
/// file as it was (`if (!ret && !was_valid)`).
pub(super) fn update_cache_tree(
    repo: &gix::Repository,
    index: &mut gix::index::File,
    missing_ok: bool,
) -> Result<std::result::Result<(gix::ObjectId, bool), cache_tree::Error>> {
    let odb = RepoOdb { repo };
    if index.cache_tree_fully_valid(&odb) {
        // `was_valid` — the id is already recorded, and the index stays untouched.
        let id = index
            .tree()
            .expect("a fully valid cache-tree is a present cache-tree")
            .id;
        return Ok(Ok((id, false)));
    }
    Ok(index
        .cache_tree_update(
            &odb,
            cache_tree::Options {
                missing_ok,
                repair: false,
            },
        )
        .map(|id| (id, true)))
}

/// `write_index_as_tree(&oid, &istate, index_path, 0, NULL)` (cache-tree.c:797-831) over the
/// index file at `index_path` rather than the repository's: read it (a missing file is an
/// empty index, `do_read_index()` with `must_exist == 0`), bring its cache-tree up to date,
/// and write it back when that changed something. `None` is a failure: an index that cannot
/// be read, or a tree build `cache_tree_update()` reports (its `flags` are 0, so not
/// `WRITE_TREE_SILENT`) before the caller adds its own words.
pub(super) fn write_index_file_as_tree(
    repo: &gix::Repository,
    index_path: &std::path::Path,
) -> Result<Option<gix::ObjectId>> {
    let mut index = match gix::index::File::at_with_git_dir(
        index_path,
        Some(repo.git_dir()),
        repo.object_hash(),
        true,
        gix::index::decode::Options::default(),
    ) {
        Ok(index) => index,
        Err(gix::index::file::init::Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            gix::index::File::from_state(gix::index::State::new(repo.object_hash()), index_path.to_owned())
        }
        Err(_) => return Ok(None),
    };
    match refresh_cache_tree(repo, &mut index, false)? {
        Ok(id) => Ok(Some(id)),
        Err(err) => {
            report_tree_build_failure(&err);
            Ok(None)
        }
    }
}

/// The `write_locked_index()` that ends `write_index_as_tree()` (cache-tree.c:818-824).
pub(super) fn write_refreshed_cache_tree(repo: &gix::Repository, index: &mut gix::index::File) -> Result<()> {
    prepare_offset_table(repo, index);
    crate::index_racy::write(repo, index)?;
    Ok(())
}

/// [`write_refreshed_cache_tree`] through `held`, the index lock `write-tree`
/// took before it read the index, as `write_index_as_tree()` writes through its
/// own `lock_file` (cache-tree.c:816, :832).
fn write_refreshed_cache_tree_holding(
    repo: &gix::Repository,
    index: &mut gix::index::File,
    held: gix::lock::File,
) -> Result<()> {
    prepare_offset_table(repo, index);
    crate::index_racy::write_holding(repo, index, held)?;
    Ok(())
}

/// The `errno` behind a lock gitoxide could not create, for
/// `unable_to_lock_message()`'s `strerror()`.
///
/// gitoxide creates the file through the `tempfile` crate, which wraps the
/// `open(2)` failure in a private error naming the path, and the raw code is not
/// reachable through it; rendering the kind alone gives Rust's wording
/// (`permission denied`) where git prints `Operation not permitted`. So the open
/// git makes, `open(path, O_RDWR | O_CREAT | O_EXCL, 0666)` (tempfile.c:141-146),
/// is made once more for its `errno`. Should it succeed this time, the file it
/// made is removed and the kind is all there is to go on.
fn lock_errno(lock_path: &std::path::Path, err: &std::io::Error) -> std::io::Error {
    if let Some(code) = err.raw_os_error() {
        return std::io::Error::from_raw_os_error(code);
    }
    match std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(lock_path) {
        Err(again) if again.raw_os_error().is_some() => again,
        Ok(_) => {
            let _ = std::fs::remove_file(lock_path);
            std::io::Error::from(err.kind())
        }
        Err(_) => std::io::Error::from(err.kind()),
    }
}

/// `cache_tree_find()` (cache-tree.c:733-756) over `index`'s cache-tree: walk
/// `path` one `/`-separated component at a time through the children, skipping
/// every run of slashes after a component. An empty component — a leading `/` —
/// names no child, and an empty path is the root itself.
///
/// A sparse-directory entry is a leaf of git's cache-tree (cache-tree.c:326-340),
/// so nothing below one can be found. This port expands such entries virtually on
/// read, and its cache-tree grows nodes under them that git's does not have.
fn cache_tree_find<'a>(index: &'a gix::index::File, mut path: &[u8]) -> Option<&'a gix::index::extension::Tree> {
    let mut it = index.tree()?;
    // The index name of `it`, with git's trailing `/`; empty at the root.
    let mut dir: Vec<u8> = Vec::new();
    while !path.is_empty() {
        if index.virtual_sparse_dirs().iter().any(|d| d.path.as_slice() == dir.as_slice()) {
            return None;
        }
        let end = path.iter().position(|&b| b == b'/').unwrap_or(path.len());
        it = it.children.iter().find(|sub| sub.name.as_slice() == &path[..end])?;
        dir.extend_from_slice(&path[..end]);
        dir.push(b'/');
        path = &path[end..];
        while path.first() == Some(&b'/') {
            path = &path[1..];
        }
    }
    Some(it)
}

/// The as-is `prepare_index()` step (builtin/commit.c:486-491): update the
/// cache-tree if it is not fully valid, and write the index back when that
/// happened. The root tree id is discarded — callers that need it use
/// [`refresh_cache_tree`], which is the same operation with the id kept.
/// `update_main_cache_tree(WRITE_TREE_SILENT)` on an index that is *not* going to be
/// written back: the tree objects it computes land in the object database, the index file
/// on disk is left alone.
///
/// This is `prepare_index()`'s ending for the branches whose prepared index lives in a lock
/// file git never commits — `commit --dry-run -a`, `-i`, or with a pathspec. The trees are
/// real (a later `commit` finds them already present); the staging is not.
///
/// Answers whether there was anything to bring up to date.
pub(super) fn write_cache_tree_only(repo: &gix::Repository, index: &mut gix::index::File) -> bool {
    let odb = RepoOdb { repo };
    if index.cache_tree_fully_valid(&odb) {
        return false;
    }
    let _ = index.cache_tree_update(
        &odb,
        cache_tree::Options {
            missing_ok: false,
            repair: false,
        },
    );
    true
}

pub(super) fn update_cache_tree_if_stale(repo: &gix::Repository, index: &mut gix::index::File) -> Result<()> {
    refresh_cache_tree(repo, index, false)?.ok();
    Ok(())
}

/// `unpack_trees()`'s parting cache-tree refresh: recompute the extension without
/// writing a single object, keeping only the nodes whose tree the repository
/// already has.
///
/// `unpack_trees()` ends with
/// `cache_tree_update(&o->internal.result, WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`,
/// which is why a `read-tree -m` or a merge leaves a partly-valid cache-tree behind
/// even though it never mints a tree object. `WRITE_TREE_REPAIR` accepts a node only
/// after hashing what it would serialise and finding that object present
/// (cache-tree.c:490-497), so nothing here can invent a tree id.
///
/// Failures — an unmerged result, most often — leave the index with no cache-tree,
/// which is what the callers want: git ignores the return value here too.
/// What every `unpack_trees()`-shaped verb must do to an index between "the entries are final"
/// and `write_locked_index()`: replace the cache-tree with one recomputed from the entries in
/// `WRITE_TREE_REPAIR` mode, and settle the `IEOT` decision.
///
/// This is the shared route for the whole class of verbs that arrive at an index by *reading a
/// tree* — checkout, switch, reset, restore, merge and its strategies, cherry-pick, revert,
/// rebase, stash, sparse-checkout, `read-tree`, `apply --index`. In git they all funnel through
/// `unpack_trees()`, which never discards the extension: it carries the source index's over with
/// `move_index_extensions()` and ends with
/// `cache_tree_update(&o->internal.result, WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`
/// (unpack-trees.c:2079-2093). An index this port writes without that step has no `TREE` at all,
/// which costs stock git a full rebuild — and a rewrite of the index file — on its next
/// `write-tree`, `commit` or `status`.
///
/// **The [`remove_tree()`](gix::index::File::remove_tree()) is not optional.** git can afford to
/// keep the old nodes because every entry it moves is invalidated as it moves
/// (`invalidate_ce_path()`, unpack-trees.c:2298-2304); the verbs routed here mutate entries
/// without doing that, so a surviving node could still be marked valid while the entries below
/// it have changed — and `update_one()` reuses exactly such a node without looking
/// (cache-tree.c:336-339). Dropping first costs a recomputation of directories git would have
/// skipped and buys the guarantee that no node can outlive the entries it describes.
///
/// Verbs that mutate *entries* rather than read a tree — `add`, `rm`, `mv`, `update-index` — must
/// **not** come here: git invalidates their paths and leaves the extension partly invalid, so
/// repairing it instead would write a fully valid cache-tree where stock wrote a stale-marked
/// one. Use [`gix::index::State::invalidate_path_in_tree()`] per touched path there.
/// Carry `old`'s cache-tree onto `new` and invalidate exactly the paths whose entry changed —
/// the shape a **`MIXED` reset** leaves behind, and the one thing that is *not* an
/// `unpack_trees()` repair.
///
/// `cmd_reset()` sends every `--mixed` through `read_from_tree()` (builtin/reset.c:494), not
/// through `reset_index()`: it diffs the index against the target tree with `oneway_diff()` and
/// stages the differences one entry at a time, so each one goes through
/// `add_index_entry_with_check()` (read-cache.c:1273-1274) or `remove_file_from_index()`
/// (read-cache.c:632) and invalidates only its own path. Nothing repairs the result afterwards,
/// which is why stock's index after `git reset` still shows the root invalid while the
/// directories the reset did not reach keep their ids.
///
/// `git stash push` inherits this exactly, because it performs its reset by running `git reset`
/// (builtin/stash.c's `do_push_stash`), and so does the autostash snapshot.
///
/// Repairing instead would produce a *fully valid* cache-tree where stock leaves a partly
/// invalid one — not unsafe, but a structure git would not have written, and one that costs the
/// next `write-tree` nothing while making the index file 19 bytes longer than git's.
///
/// A path counts as changed when its blob id, mode or stage differs, or when it exists on only
/// one side; comparing the two sorted entry lists in one pass is the same set `oneway_diff()`
/// would have produced.
pub(crate) fn carry_cache_tree_invalidating_changes(
    repo: &gix::Repository,
    old: &gix::index::File,
    new: &mut gix::index::File,
) {
    // The untracked cache moves along too. `read_from_tree()` stages entry by entry, so it
    // hears only about the names that came and went — which the write reconciles by itself
    // (`State::invalidate_untracked_for_changed_entries()`) once the cache is on `new`.
    if new.untracked().is_none() {
        new.inherit_untracked_cache(old);
    }
    let Some(tree) = old.tree().cloned() else {
        // No cache-tree to carry: git would have had one to invalidate into, this index
        // simply has nothing, and the next reader rebuilds. Never repair here — that would
        // mint the fully valid extension this function exists to avoid.
        prepare_offset_table(repo, new);
        return;
    };
    let (before, after) = (entry_states(old), entry_states(new));
    new.set_tree(Some(tree));
    for path in changed_paths(&before, &after) {
        new.invalidate_path_in_tree(path.as_ref());
    }
    prepare_offset_table(repo, new);
}

/// Every entry of an index as `path -> (id, mode, stage)`: what [`changed_paths`] compares.
pub(crate) type EntryStates = std::collections::HashMap<gix::bstr::BString, (gix::ObjectId, u32, u32)>;

/// `index`'s [`EntryStates`].
pub(crate) fn entry_states(index: &gix::index::File) -> EntryStates {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode.bits(), e.stage_raw())))
        .collect()
}

/// The paths whose entry differs between `before` and `after` in blob id, mode or stage, or that
/// exist on only one side — the paths `unpack_trees()` hands `invalidate_ce_path()`
/// (unpack-trees.c:2296-2303) from `merged_entry()`, `deleted_entry()` and a conflicted
/// `keep_entry()`, and the set `oneway_diff()` would have staged.
pub(crate) fn changed_paths<'a>(before: &'a EntryStates, after: &'a EntryStates) -> Vec<&'a gix::bstr::BString> {
    let moved = after
        .iter()
        .filter(|(path, state)| before.get(*path) != Some(*state))
        .map(|(path, _)| path);
    let gone = before.keys().filter(|path| !after.contains_key(*path));
    moved.chain(gone).collect()
}

/// `unpack_trees()`'s untracked-cache half: every path [`changed_paths`] names goes through
/// `untracked_cache_invalidate_path()` (unpack-trees.c:2302) and the source index's cache then
/// moves onto the result with `move_index_extensions()` (read-cache.c:3497-3503, called at
/// unpack-trees.c:2077).
///
/// Unlike `read_from_tree()`'s entry-by-entry staging this invalidates a path whose *content*
/// moved while its name stayed: the directory of every file a checkout rewrote loses its cached
/// listing, as stock's does. `old` is the source index as it was read, before the caller began
/// turning it into `new`; a `new` that already carries a cache keeps it.
pub(crate) fn carry_untracked_cache(old: &gix::index::File, new: &mut gix::index::File) {
    if new.untracked().is_none() {
        new.inherit_untracked_cache(old);
    }
    invalidate_untracked_changes(untracked_entry_states(old).as_ref(), new);
}

/// The source index's [`entry_states`] for [`invalidate_untracked_changes`], or `None` when it
/// carries no untracked cache and there is nothing to invalidate.
pub(crate) fn untracked_entry_states(index: &gix::index::File) -> Option<EntryStates> {
    index.untracked().is_some().then(|| entry_states(index))
}

/// The invalidation half of [`carry_untracked_cache`], for a verb that turns the source index
/// into its result in place and so snapshots it ([`untracked_entry_states`]) before it starts.
pub(crate) fn invalidate_untracked_changes(before: Option<&EntryStates>, index: &mut gix::index::File) {
    let Some(before) = before.filter(|_| index.untracked().is_some()) else {
        return;
    };
    for path in changed_paths(before, &entry_states(index)) {
        index.invalidate_untracked_path(path.as_ref());
    }
}

pub(crate) fn rebuild_cache_tree(repo: &gix::Repository, index: &mut gix::index::File) {
    index.remove_tree();
    repair_cache_tree(repo, index);
    prepare_offset_table(repo, index);
}

/// `unpack_trees()`'s cache-tree handling **in full**: carry the source index's extension over,
/// invalidate every path whose entry moved, and only then repair what is left.
///
/// This is the three steps git actually performs, in git's order:
///
/// 1. `invalidate_ce_path(ce, o)` → `cache_tree_invalidate_path(o->src_index, ce->name)`
///    (unpack-trees.c:190-197), called for every entry the merge adds, removes or replaces;
/// 2. `move_index_extensions(&o->internal.result, o->src_index)` — the *invalidated* cache-tree
///    is what moves onto the result;
/// 3. `if (!o->skip_cache_tree_update && !cache_tree_fully_valid(o->internal.result.cache_tree))
///    cache_tree_update(&o->internal.result, WRITE_TREE_SILENT | WRITE_TREE_REPAIR);`
///    (unpack-trees.c:2085-2093).
///
/// [`rebuild_cache_tree`] collapses 1+2 into "drop everything", which is safe but wrong in the
/// one case that matters: when the result is **unmerged**, step 3 fails at `verify_cache()`
/// (cache-tree.c:218-234) *before* touching `istate->cache_tree`, so git keeps the carried,
/// partly-invalidated structure while dropping first leaves nothing at all. Stock's index after
/// a conflicting `merge`/`cherry-pick`/`revert`/`rebase` therefore still carries `TREE` with the
/// touched nodes marked `-1` and the untouched ones still naming their tree; this reproduces it.
///
/// It is also *stricter* than dropping in the clean case rather than looser: a node survives
/// only when no entry below it changed, which is exactly what step 1 guarantees.
pub(crate) fn carry_and_repair_cache_tree(
    repo: &gix::Repository,
    old: &gix::index::File,
    new: &mut gix::index::File,
) {
    carry_untracked_cache(old, new);
    carry_cache_tree_invalidating_changes(repo, old, new);
    repair_cache_tree(repo, new);
    prepare_offset_table(repo, new);
}

/// `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)` with git's *failure*
/// behaviour: **the half-built structure is what gets written**.
///
/// `cache_tree_update()` ignores nothing on the way out — it returns `update_one()`'s `-1`
/// (cache-tree.c:499-500) — but `istate->cache_tree` still points at everything the walk
/// managed to build, and every caller of the repair form ignores the return value and writes
/// the index anyway (`unpack_trees()`, unpack-trees.c:2085-2093). So a failed repair is not
/// "no cache-tree", it is "the nodes the walk proved, with the rest marked invalid".
///
/// [`gix::index::State::cache_tree_update()`] cannot express that: it takes the extension out
/// of the state, hands `update_one()` a local, and drops the local on `Err`. On the paths where
/// git's walk *always* fails that turns a partly-valid extension into no extension at all:
///
/// ```text
/// git read-tree --prefix=src HEAD          (one commit over README.md and src/lib.rs)
///   stock  ""{-1, 1 subtree}  "src"{-1, 1 subtree}  "src"{1, 4b6a70c7…}   395 bytes
///   before no TREE extension at all                                       344 bytes
/// ```
///
/// The failure there is structural, not exceptional. `cmd_read_tree()` frees the extension
/// before unpacking (builtin/read-tree.c:268) and does *not* set `skip_cache_tree_update` for a
/// `--prefix` read (:265-266), so the repair runs over a from-scratch tree in which every fresh
/// node starts at `entry_count = -1` with a null oid (`cache_tree()`, cache-tree.c:28). When
/// `src`'s new content is not a tree the repository already has, `src` stays invalid, and the
/// root's second pass reads it as `contains_ita` → `expected_missing`, hits `is_null_oid(oid)`
/// and takes the `return -1` (cache-tree.c:386-407). Any rebuild in which an *intermediate*
/// directory goes invalid ends the same way.
///
/// Aborting costs nothing on disk, which is why git can afford it: the node that aborts and
/// every node above it end up invalid either way — `contains_ita` sets `to_invalidate` before
/// the check — and pass one has already built the subtrees, so the only thing the early return
/// skips is work whose result is discarded. That is what [`repair_one`] reproduces.
pub(crate) fn repair_cache_tree(repo: &gix::Repository, index: &mut gix::index::File) {
    let odb = RepoOdb { repo };
    let carried = index.tree().cloned();
    match index.cache_tree_update(
        &odb,
        cache_tree::Options {
            missing_ok: false,
            repair: true,
        },
    ) {
        Ok(_) => return,
        // `verify_cache()` fails *before* `istate->cache_tree` is created or touched
        // (cache-tree.c:480-483), so git keeps whatever was carried in — and so does
        // `gix-index`, which returns before taking the extension. This is the conflicted
        // merge's shape, and reconstructing anything here would overwrite it.
        Err(cache_tree::Error::Unmerged(_) | cache_tree::Error::DirectoryFileConflict(_)) => return,
        Err(_) => {}
    }

    let rebuilt = {
        let entries = index.entries();
        let backing = index.path_backing();
        let mut root = carried.unwrap_or_else(|| new_node(b"", repo.object_hash()));
        let mut skip = 0;
        let _ = repair_one(&odb, repo.object_hash(), &mut root, entries, backing, b"", &mut skip);
        root
    };
    index.set_tree(Some(rebuilt));
}

/// A fresh, invalid node — `cache_tree()` (cache-tree.c:26-31), which `xcalloc`s the struct and
/// sets `entry_count = -1`, leaving the oid all zeroes.
fn new_node(name: &[u8], object_hash: gix::hash::Kind) -> gix::index::extension::Tree {
    gix::index::extension::Tree {
        name: name.into(),
        id: gix::ObjectId::null(object_hash),
        num_entries: None,
        children: Vec::new(),
    }
}

/// `update_one()` (cache-tree.c:299-473) in `WRITE_TREE_REPAIR` mode, returning the number of
/// index entries this level consumed — or `Err(())` for git's `return -1`, which leaves `it`
/// exactly as the walk left it.
///
/// Repair never writes an object, so this cannot invent a tree id: a node is validated only
/// after the body it would serialise has been hashed and that object found present
/// (cache-tree.c:448-455).
///
/// The only reason this is not simply [`gix::index::State::cache_tree_update()`] is the `Err`
/// case — see [`repair_cache_tree`]. Everything it can decide, it decides the same way, and it
/// only runs after gix's copy has already returned `Err`.
fn repair_one(
    odb: &RepoOdb<'_>,
    object_hash: gix::hash::Kind,
    it: &mut gix::index::extension::Tree,
    cache: &[gix::index::Entry],
    backing: &[u8],
    base: &[u8],
    skip_count: &mut usize,
) -> std::result::Result<usize, ()> {
    use cache_tree::Odb as _;
    use gix::index::entry::Flags;

    let baselen = base.len();
    *skip_count = 0;

    // "If the first entry of this region is a sparse directory entry corresponding exactly to
    // 'base', then this cache_tree struct is a 'leaf' [...]" (cache-tree.c:318-334).
    if let Some(ce) = cache.first() {
        let name = ce.path_in(backing);
        if ce.mode.is_sparse() && name.len() == baselen && name.as_bytes() == base {
            it.num_entries = Some(1);
            it.id = ce.id;
            return Ok(1);
        }
    }

    // A node that is still valid and whose tree really is in the odb is reused as-is, and its
    // whole subtree is skipped (cache-tree.c:294-297).
    if let Some(count) = it.num_entries {
        if odb.has_object(&it.id) {
            return Ok(count as usize);
        }
    }

    // Pass one: find this level's subdirectories and update them, in index order.
    let mut previous = std::mem::take(&mut it.children);
    let mut children: Vec<(gix::index::extension::Tree, usize)> = Vec::new();
    let mut aborted_in_pass_one = false;
    let mut i = 0;
    while i < cache.len() {
        let path = cache[i].path_in(backing);
        // `if (pathlen <= baselen || memcmp(base, path, baselen)) break;` — end of this level.
        if path.len() <= baselen || path[..baselen] != *base {
            break;
        }
        let Some(sublen) = path[baselen..].find_byte(b'/') else {
            i += 1;
            continue;
        };
        let name: &[u8] = &path[baselen..baselen + sublen];
        let mut sub = match previous.iter().position(|c| c.name.as_slice() == name) {
            Some(pos) => previous.remove(pos),
            None => new_node(name, object_hash),
        };
        let mut sub_skip = 0;
        let consumed = repair_one(
            odb,
            object_hash,
            &mut sub,
            &cache[i..],
            backing,
            &path[..baselen + sublen + 1],
            &mut sub_skip,
        );
        // `if (subcnt < 0) return subcnt;` (cache-tree.c:342-343) and the
        // `die("index cache-tree records empty sub-tree")` next to it: either way this level
        // stops here, before `discard_unused_subtrees()`, so the children it had not reached
        // yet stay attached.
        match consumed {
            Ok(n) if n > 0 => {
                i += n;
                *skip_count += sub_skip;
                children.push((sub, n));
            }
            _ => {
                children.push((sub, 0));
                aborted_in_pass_one = true;
                break;
            }
        }
    }
    if aborted_in_pass_one {
        // No `discard_unused_subtrees()` ran, so nothing is dropped.
        children.extend(previous.into_iter().map(|node| (node, 0)));
        finish_children(it, children);
        return Err(());
    }
    drop(previous); // `discard_unused_subtrees(it)` (cache-tree.c:352).

    // Pass two: serialise this level's tree body. Both passes walk the entries identically, so
    // the n-th subtree met here is the n-th collected above.
    let mut buffer: Vec<u8> = Vec::new();
    let mut to_invalidate = false;
    let mut aborted = false;
    let mut sub_idx = 0;
    i = 0;
    while i < cache.len() {
        let ce = &cache[i];
        let path = ce.path_in(backing);
        if path.len() <= baselen || path[..baselen] != *base {
            break;
        }

        let (id, mode, entlen, is_subtree, contains_ita) = match path[baselen..].find_byte(b'/') {
            Some(sublen) => {
                let (sub, consumed) = &children[sub_idx];
                sub_idx += 1;
                i += consumed;
                // git names this `contains_ita`, but the test is just "the subtree node came
                // out invalid" — for a repair that failed to find its tree in the odb exactly
                // as much as for an intent-to-add entry below (cache-tree.c:386-390).
                let contains_ita = sub.num_entries.is_none();
                if contains_ita {
                    to_invalidate = true;
                }
                (sub.id, 0o040_000_u32, sublen, true, contains_ita)
            }
            None => {
                let mode = ce.mode.bits();
                i += 1;
                (ce.id, mode, path.len() - baselen, false, false)
            }
        };

        // `ce_missing_ok = mode == S_IFGITLINK || missing_ok || !must_check_existence(ce)`
        // (cache-tree.c:399-400); this walk only ever runs in repair mode, where `missing_ok`
        // is never set, and promisor remotes are not modelled.
        let ce_missing_ok = mode == 0o160_000;
        if id.is_null() || (!ce_missing_ok && !odb.has_object(&id)) {
            // `if (expected_missing) return -1;` and the `error()` return beside it
            // (cache-tree.c:401-410). `it` keeps the `entry_count` it came in with — `-1` for
            // a node this walk created — and so does every level above.
            aborted = true;
            break;
        }

        // "CE_REMOVE entries are removed before the index is written to disk" (cache-tree.c:412-420).
        if ce.flags.contains(Flags::REMOVE) {
            *skip_count += 1;
            continue;
        }
        // "CE_INTENT_TO_ADD entries [...] are not part of generated trees" (cache-tree.c:422-430).
        if !is_subtree && ce.flags.contains(Flags::INTENT_TO_ADD) {
            to_invalidate = true;
            continue;
        }
        // "'sub' can be an empty tree if all subentries are i-t-a." (cache-tree.c:432-436).
        if contains_ita && id == gix::ObjectId::empty_tree(object_hash) {
            continue;
        }

        write_octal(&mut buffer, mode);
        buffer.push(b' ');
        buffer.extend_from_slice(&path[baselen..baselen + entlen]);
        buffer.push(0);
        buffer.extend_from_slice(id.as_bytes());
    }

    if !aborted {
        // `hash_object_file(...); if (odb_has_object(&oid)) oidcpy(&it->oid, &oid); else
        // to_invalidate = 1;` (cache-tree.c:448-455). A hashing failure can only mean "not
        // proven", which is `to_invalidate` too.
        match gix::objs::compute_hash(object_hash, gix::object::Kind::Tree, &buffer) {
            Ok(id) if odb.has_object(&id) => it.id = id,
            _ => to_invalidate = true,
        }
        // `it->entry_count = to_invalidate ? -1 : i - *skip_count;` (cache-tree.c:466).
        it.num_entries = if to_invalidate {
            None
        } else {
            Some(u32::try_from(i - *skip_count).unwrap_or(u32::MAX))
        };
    }
    finish_children(it, children);
    if aborted { Err(()) } else { Ok(i) }
}

/// Attach `children` to `it` in the order `write_one()` insists on: git keeps `down[]` sorted by
/// `subtree_name_cmp` at all times (`find_subtree()` inserts at the binary-searched position,
/// cache-tree.c:59-104) and dies on an unsorted array when writing (cache-tree.c:535-540). The
/// walk collects them in index order, which is not the same: `subtree_name_cmp` compares length
/// first (cache-tree.c:49-57), so `z` sorts before `aa`.
fn finish_children(
    it: &mut gix::index::extension::Tree,
    mut children: Vec<(gix::index::extension::Tree, usize)>,
) {
    children.sort_by(|a, b| subtree_name_cmp(&a.0.name, &b.0.name));
    it.children = children.into_iter().map(|(node, _)| node).collect();
}

/// `subtree_name_cmp()` (cache-tree.c:49-57): shorter names first, then `memcmp` between names
/// of equal length.
///
/// Every place that builds a node's `down[]` has to order it this way, whether it walked the
/// index ([`finish_children`]) or read the committed tree back
/// (`merge::cache_tree_node`) — `write_one()` dies with "fatal - unsorted cache subtree"
/// on anything else (cache-tree.c:535-540), and a merge whose repository holds `sub/` beside
/// `other/` wrote them in the plain lexicographic order git does not use.
pub(crate) fn subtree_name_cmp(one: &[u8], two: &[u8]) -> std::cmp::Ordering {
    one.len().cmp(&two.len()).then_with(|| one.cmp(two))
}

/// Append `mode` in octal the way `strbuf_addf(..., "%o", mode)` renders it — no leading zero,
/// so `0o100644` becomes `100644` and a tree's `0o40000` becomes `40000` (cache-tree.c:439).
fn write_octal(out: &mut Vec<u8>, mode: u32) {
    let mut digits = [0u8; 12];
    let mut n = digits.len();
    let mut value = mode;
    loop {
        n -= 1;
        digits[n] = b'0' + u8::try_from(value & 0o7).expect("three bits");
        value >>= 3;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[n..]);
}

/// Recompute `index`'s cache-tree in place, discarding any failure — git's
/// `cache_tree_update(the_repository->index, WRITE_TREE_SILENT);` with the return
/// value ignored, as `prepare_index()` does before writing the real index on the
/// partial-commit path (builtin/commit.c:537) and the as-is path
/// (builtin/commit.c:488).
///
/// Ignoring the failure is safe because a failed update leaves *no* cache-tree
/// rather than a half-built one, so the index that gets written afterwards simply
/// has none — the same state this crate produced before cache-trees existed here.
pub(super) fn update_cache_tree_quietly(repo: &gix::Repository, index: &mut gix::index::File) {
    let odb = RepoOdb { repo };
    let _ = index.cache_tree_update(&odb, cache_tree::Options::default());
}

/// Print the diagnostics stock git prints for a failed `cache_tree_update()`,
/// leaving the verb-specific `fatal:`/`error:` summary line to the caller.
///
/// The unmerged report is `verify_cache()`'s (cache-tree.c:218-234): one line per
/// conflicted entry, at most ten of them and then a bare `...`. The D/F report is
/// the same function's second pass (cache-tree.c:240-255), with the same cap. The
/// `invalid object` line is `update_one()`'s (cache-tree.c:450-451) and is emitted
/// once, because git returns from the deepest level as soon as it prints it.
pub(crate) fn report_tree_build_failure(err: &cache_tree::Error) {
    match err {
        cache_tree::Error::Unmerged(entries) => {
            for (n, (path, id)) in entries.iter().enumerate() {
                if n >= MAX_UNMERGED_REPORTED {
                    eprintln!("...");
                    break;
                }
                eprintln!("{path}: unmerged ({id})");
            }
        }
        cache_tree::Error::DirectoryFileConflict(pairs) => {
            for (n, (path, conflict)) in pairs.iter().enumerate() {
                if n >= MAX_UNMERGED_REPORTED {
                    eprintln!("...");
                    break;
                }
                eprintln!("You have both {path} and {conflict}");
            }
        }
        // `error("invalid object %06o %s for '%.*s'", ...)` — the `Display` of this
        // variant is that format string, so it is printed verbatim behind `error: `.
        cache_tree::Error::InvalidObject { .. } => eprintln!("error: {err}"),
        // The remaining failures are git's silent ones: `return -1` under
        // `expected_missing` (cache-tree.c:448-449) and the `die()` for an empty
        // sub-tree (cache-tree.c:387), plus odb write errors, which git reports
        // through the odb layer itself.
        cache_tree::Error::IntentToAddSubtree | cache_tree::Error::EmptySubtree => {}
        cache_tree::Error::WriteTree(source) => eprintln!("error: {source}"),
    }
}

/// The repository's index, or an empty in-memory one bound to `.git/index` when no
/// index file exists yet.
///
/// `write_index_as_tree()` reads the index under a lock and treats a missing file
/// as zero entries (`read_index_from()` returns 0), which is how `git write-tree`
/// in a freshly-`init`ed repository prints the empty-tree id *and* leaves an index
/// file behind.
pub(super) fn open_index_for_update(repo: &gix::Repository) -> Result<gix::index::File> {
    Ok(if repo.index_path().exists() {
        repo.open_index()?
    } else {
        gix::index::File::from_state(gix::index::State::new(repo.object_hash()), repo.index_path())
    })
}

/// The tree `index` names, with every tree object beneath it written into
/// `repo`'s odb — `cmd_write_tree()`'s call into `write_index_as_tree()`, minus
/// the `--prefix` lookup and the printing, which are the caller's.
///
/// `Err(code)` is the exit status stock git leaves after printing the same
/// diagnostics this prints: the per-entry `unmerged` lines, or the `invalid
/// object` line for an entry whose blob is not in the odb.
///
/// Shared rather than duplicated because `filter-branch` needs exactly this and
/// nothing else — the script's `tree=$(git write-tree)` is a bare `write-tree`
/// over the scratch index — and it runs it once per rewritten commit, where a
/// re-execution of this binary is pure per-commit latency.
pub(super) fn tree_from_index(
    repo: &gix::Repository,
    index: &gix::index::State,
    missing_ok: bool,
) -> Result<std::result::Result<gix::ObjectId, u8>> {
    let backing = index.path_backing();

    // One pass in index (path) order, mirroring `cache_tree_update`: report
    // unmerged entries as they are met, bail immediately on a missing object,
    // and otherwise feed the entry to the tree editor.
    let mut editor = gix::objs::tree::Editor::new(
        gix::objs::Tree::empty(),
        &repo.objects,
        repo.object_hash(),
    );
    let mut unmerged = 0usize;

    for entry in index.entries() {
        let path = entry.path_in(backing);

        if entry.stage() != Stage::Unconflicted {
            unmerged += 1;
            if unmerged > MAX_UNMERGED_REPORTED {
                eprintln!("...");
                break;
            }
            eprintln!("{path}: unmerged ({})", entry.id);
            continue;
        }

        let mode = entry
            .mode
            .to_tree_entry_mode()
            .ok_or_else(|| anyhow::anyhow!("index entry `{path}` has an unrepresentable mode"))?;

        // git checks odb presence for everything but gitlinks, whose commits
        // legitimately live in the submodule's own object database.
        if !missing_ok && !entry.mode.is_submodule() && repo.try_find_header(entry.id)?.is_none() {
            eprintln!(
                "error: invalid object {} {} for '{path}'",
                octal(mode),
                entry.id
            );
            eprintln!("fatal: git-write-tree: error building trees");
            return Ok(Err(128));
        }

        editor.upsert(
            path.split(|&b| b == b'/').map(|c| c.as_bstr()),
            mode.kind(),
            entry.id,
        )?;
    }

    if unmerged > 0 {
        eprintln!("fatal: git-write-tree: error building trees");
        return Ok(Err(128));
    }

    // Writes the root tree and every sub-tree beneath it into the odb.
    Ok(Ok(editor.write(|tree| repo.write_object(tree).map(|id| id.detach()))?))
}

/// git's parse-options failure shape: `error: <msg>` then the usage block on
/// stderr, exit 129.
fn usage_error(msg: &str) -> ExitCode {
    eprint!("error: {msg}\n{USAGE}");
    ExitCode::from(129)
}

/// The git-internal octal representation of a tree entry mode, e.g. `100644`.
fn octal(mode: EntryMode) -> String {
    let mut buf = [0u8; 6];
    mode.as_bytes(&mut buf).to_string()
}
