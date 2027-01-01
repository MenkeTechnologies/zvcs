//! Worktree helpers shared by every command that materializes a tree.
//!
//! Lives outside `porcelain` on purpose: that module is generated from its
//! directory listing, where every file is taken to be a subcommand.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice};

/// `DEFAULT_NUM_WORKERS` (`parallel-checkout.c:41`).
const DEFAULT_NUM_WORKERS: i64 = 1;
/// `DEFAULT_THRESHOLD_FOR_PARALLELISM` (`parallel-checkout.c:40`).
const DEFAULT_THRESHOLD_FOR_PARALLELISM: i64 = 100;

/// Port of `get_parallel_checkout_configs()` (`parallel-checkout.c:44-67`):
///
/// ```c
/// if (repo_config_get_int(the_repository, "checkout.workers", num_workers))
///         *num_workers = DEFAULT_NUM_WORKERS;
/// else if (*num_workers < 1)
///         *num_workers = online_cpus();
///
/// if (repo_config_get_int(the_repository, "checkout.thresholdForParallelism", threshold))
///         *threshold = DEFAULT_THRESHOLD_FOR_PARALLELISM;
/// ```
///
/// Returns `(workers, threshold)`, or the `fatal:` line git dies with when either
/// value is unreadable. Both are `git_config_int`, so a bad value is
/// `bad numeric config value …` — and note that the *worker count* is read first,
/// so with both keys broken it is `checkout.workers` that reports.
///
/// # What is honored
///
/// The threshold decides how many entries a checkout must have before git hands
/// them to `checkout--worker` processes instead of writing them inline
/// (`unpack-trees.c:482` calls this from `check_updates()`, then
/// `run_parallel_checkout(&state, pc_workers, pc_threshold, …)` at `:504`). This
/// port writes every entry inline — `checkout_subset` below is a single-threaded
/// `gix_worktree_state::checkout`, and `porcelain::checkout__worker` implements
/// the helper's command line and pkt-line framing but not the item protocol — so
/// no value of either key changes which files appear or what is in them. What is
/// reproduced is the read itself and its rejection, which is observable: git
/// refuses the command outright, before any file is touched.
///
/// `GIT_TEST_CHECKOUT_WORKERS`, the environment escape hatch that short-circuits
/// both reads (`parallel-checkout.c:46-58`), is deliberately not honored: it exists
/// to force git's own test suite onto the parallel path this port does not have.
pub fn parallel_checkout_configs(repo: &gix::Repository) -> Result<(i64, i64), String> {
    let workers = match crate::config::config_int_named(repo, "checkout.workers", "checkout.workers")? {
        // `online_cpus()` for a count below one, which is how `checkout.workers=0`
        // asks for "one per core".
        Some(n) if n < 1 => {
            i64::try_from(std::thread::available_parallelism().map_or(1, |n| n.get())).unwrap_or(1)
        }
        Some(n) => n,
        None => DEFAULT_NUM_WORKERS,
    };
    let threshold = crate::config::config_int_named(
        repo,
        "checkout.thresholdForParallelism",
        "checkout.thresholdForParallelism",
    )?
    .unwrap_or(DEFAULT_THRESHOLD_FOR_PARALLELISM);
    Ok((workers, threshold))
}

/// [`checkout_subset`] with the `.gitattributes` files of `attr_source` carried
/// along, which is what makes the smudge pipeline fire on a *partial* checkout.
///
/// `convert_to_working_tree()` (convert.c:1467) asks `convert_attrs()` for the
/// path's `text`/`eol`/`ident`/`working-tree-encoding`/`filter` settings, and
/// `checkout_entry()` reaches it with `state->istate`:
///
/// ```c
/// state.istate = index;
/// [...]
/// git_attr_set_direction(GIT_ATTR_CHECKOUT);
/// ```
///
/// (`check_updates()`, unpack-trees.c:399/438; `checkout_paths()` passes
/// `the_repository->index` the same way.) That index is the **whole** one, never
/// the subset of paths being written — so `.gitattributes` governs a checkout of
/// `f.txt` even when the checkout touches nothing else.
///
/// This port has no such global: `gix_worktree_state::checkout` builds its
/// attribute stack out of exactly the entries it is handed
/// (`Stack::from_state_and_ignore_case()` → `State::id_mappings_from_index()`),
/// and every caller here hands it a subset. A `.gitattributes` outside that
/// subset was therefore invisible, and `checkout`/`restore` wrote raw blob bytes
/// where stock git wrote filtered ones.
///
/// The fix is to put the missing attribute files back into the entry list with
/// `SKIP_WORKTREE` set: `chunk::process()` (gix-worktree-state) skips writing
/// such an entry, while `id_mappings_from_index()` — which filters on mode and
/// stage only — still sees it. They are removed again before returning, so the
/// caller's view of the subset (and the fresh stat data it harvests from it) is
/// unchanged.
#[allow(clippy::result_large_err)] // mirrors `checkout_subset`
#[allow(clippy::too_many_arguments)]
pub fn checkout_subset_with_attributes<Find>(
    index: &mut gix::index::State,
    attr_source: &gix::index::State,
    dir: impl Into<PathBuf>,
    objects: Find,
    files: &dyn gix::features::progress::Count,
    bytes: &dyn gix::features::progress::Count,
    should_interrupt: &AtomicBool,
    options: gix::worktree::state::checkout::Options,
) -> Result<Vec<gix::worktree::state::checkout::ErrorRecord>, gix::worktree::state::checkout::Error>
where
    Find: gix::objs::Find + Send + Clone,
{
    if index.entries().is_empty() {
        return Ok(Vec::new());
    }
    let carried = carry_attribute_files(index, attr_source);
    let res = checkout_subset_errors(index, dir, objects, files, bytes, should_interrupt, options);
    if !carried.is_empty() {
        index.remove_entries(|_, path, _| carried.iter().any(|p| p[..] == path[..]));
    }
    res
}

/// Append every `.gitattributes` entry of `source` that `subset` lacks, marked
/// `SKIP_WORKTREE` so the checkout reads it but never writes it. Returns the
/// paths added, for the caller to drop again.
///
/// The selection is `id_mappings_from_index()`'s own: a blob entry at stage 0 or
/// stage 2 ("ours" during a merge), matched on the basename.
fn carry_attribute_files(subset: &mut gix::index::State, source: &gix::index::State) -> Vec<BString> {
    use gix::index::entry::{Flags, Mode, Stat};

    let have: HashSet<BString> = {
        let backing = subset.path_backing();
        subset.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
    };
    let missing: Vec<(BString, gix::hash::ObjectId, Mode)> = {
        let backing = source.path_backing();
        source
            .entries()
            .iter()
            .filter(|e| e.mode == Mode::FILE && matches!(e.stage_raw(), 0 | 2))
            .filter_map(|e| {
                let path = e.path_in(backing);
                let basename = path.rfind_byte(b'/').map_or(path, |pos| path[pos + 1..].as_bstr());
                (basename == ".gitattributes" && !have.contains(path.as_bstr()))
                    .then(|| (path.to_owned(), e.id, e.mode))
            })
            .collect()
    };
    for (path, id, mode) in &missing {
        subset.dangerously_push_entry(Stat::default(), *id, Flags::SKIP_WORKTREE, *mode, path.as_ref());
    }
    if !missing.is_empty() {
        // `id_mappings_from_index()` walks the entries in order and the lookup that
        // consumes the result is a binary search, so the appended entries have to be
        // sorted back into place.
        subset.sort_entries();
    }
    missing.into_iter().map(|(path, _, _)| path).collect()
}

/// Check out `index` into `dir`, skipping the call entirely when the index has
/// no entries and skipping each entry the work tree already holds.
///
/// The per-entry skip is git's, not an optimization either: `checkout_entry_ca()`
/// returns before it writes anything for a path whose file already matches its entry
/// (see [`is_up_to_date`]), and the difference shows up as soon as `refs/replace/`
/// maps an entry's blob to another object.
///
/// The guard is not an optimization. Commands that check out a *reduced* index
/// build it by cloning the target tree and calling `remove_entries` to drop
/// everything already present in the worktree. When the target tree matches the
/// current one, that removes every entry and leaves a state whose entry list is
/// empty while its path backing is not.
///
/// `gix_worktree_state::checkout` opens with an unconditional
/// `index.take_path_backing()`, and `State::take_path_backing` asserts that the
/// entry list and the path backing are empty together — so that state aborts
/// the process:
///
/// ```text
/// assertion `left == right` failed: BUG: cannot take out backing multiple times
/// ```
///
/// A no-op checkout is exactly what an empty subset means, so skipping is both
/// correct and what avoids the panic. Every call site routes through here so
/// the invariant holds in one place instead of thirteen.
#[allow(clippy::result_large_err)] // checkout::Error is large; boxing would churn all call sites
pub fn checkout_subset<Find>(
    index: &mut gix::index::State,
    dir: impl Into<PathBuf>,
    objects: Find,
    files: &dyn gix::features::progress::Count,
    bytes: &dyn gix::features::progress::Count,
    should_interrupt: &AtomicBool,
    options: gix::worktree::state::checkout::Options,
) -> Result<(), gix::worktree::state::checkout::Error>
where
    Find: gix::objs::Find + Send + Clone,
{
    checkout_subset_errors(index, dir, objects, files, bytes, should_interrupt, options).map(|_| ())
}

/// Print what `checkout_entry()` says about each entry it could not write, and answer its
/// `errs`: `error: unable to create file <path>: <strerror>` (entry.c:384),
/// `error: unable to unlink old '<path>': <strerror>` (entry.c:578) or
/// `error: unable to create symlink <path>: <strerror>` (entry.c:331).
pub fn report_write_errors(errors: &[gix::worktree::state::checkout::ErrorRecord]) -> bool {
    use gix::worktree::state::checkout::{Error, WriteStep};
    for record in errors {
        let message = match record.error.downcast_ref::<Error>() {
            Some(Error::Write { source, step, path }) => {
                let path = match step {
                    WriteStep::UnlinkOld => format!("'{path}'"),
                    WriteStep::CreateFile | WriteStep::CreateSymlink => path.to_string(),
                };
                format!("{} {path}: {}", step.describe(), crate::external::strerror(source))
            }
            _ => record.error.to_string(),
        };
        crate::fatal::write_report("error: ", &message);
    }
    !errors.is_empty()
}

/// [`checkout_subset`], answering the entries `Options::keep_going_on_write_error` let it go
/// on after, in index order. None of them is marked up to date.
pub fn checkout_subset_errors<Find>(
    index: &mut gix::index::State,
    dir: impl Into<PathBuf>,
    objects: Find,
    files: &dyn gix::features::progress::Count,
    bytes: &dyn gix::features::progress::Count,
    should_interrupt: &AtomicBool,
    options: gix::worktree::state::checkout::Options,
) -> Result<Vec<gix::worktree::state::checkout::ErrorRecord>, gix::worktree::state::checkout::Error>
where
    Find: gix::objs::Find + Send + Clone,
{
    if index.entries().is_empty() {
        return Ok(Vec::new());
    }
    let dir = dir.into();

    // ```c
    // if (!check_path(path.buf, path.len, &st, state->base_dir_len)) {
    //         [...]
    //         unsigned changed = ie_match_stat(state->istate, ce, &st,
    //                                          CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE);
    //         [...]
    //         if (!changed)
    //                 return 0;
    // ```
    //
    // (`checkout_entry_ca()`, entry.c.) The early return is ahead of the `state->force`
    // test, so *no* checkout writes a file that already matches its entry — not
    // `checkout -f`, not `reset --hard`, not `checkout-index -f`. This crate's checkout
    // has no such gate and writes every entry it is handed, which is invisible in the
    // ordinary case and not invisible at all when `refs/replace/` maps the entry's blob
    // to another one: re-materialising then puts the *replacement* bytes in the work tree
    // and leaves the file modified against the very index that named it. git materialises
    // through the replacement too when it materialises at all — the difference is that it
    // does not materialise a file it has no reason to touch.
    //
    // `check_updates()` still ticks its meter for every entry `checkout_entry()` returned
    // early on (unpack-trees.c:490-501), so those are reported to `on_entry` here, where
    // they are skipped; an entry kept out of the work tree is not one it counts.
    let mut up_to_date = 0usize;
    let stale: Vec<usize> = {
        let backing = index.path_backing();
        index
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                let fresh = is_up_to_date(entry, backing, &dir, options.stat_options, index.timestamp().unix_seconds());
                if fresh && !entry.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE) {
                    up_to_date += 1;
                }
                !fresh
            })
            .map(|(i, _)| i)
            .collect()
    };
    if let Some(on_entry) = &options.on_entry {
        (0..up_to_date).for_each(|_| on_entry());
    }
    // `checkout_entry_ca()` runs `convert_attrs()` on the first regular file it writes
    // (entry.c:584-587), whose attribute lookup loads the sparse patterns of the index being
    // checked out (attr.c:821, dir.c:1557-1574).
    let writes_a_file = stale.iter().any(|&i| {
        let e = &index.entries()[i];
        use gix::index::entry::{Flags, Mode};
        matches!(e.mode, Mode::FILE | Mode::FILE_EXECUTABLE) && !e.flags.contains(Flags::SKIP_WORKTREE)
    });
    if writes_a_file {
        crate::unpack_sparse::check_updates_writes();
    }
    if stale.len() == index.entries().len() {
        let errors = written_errors(gix::worktree::state::checkout(index, dir, objects, files, bytes, should_interrupt, options)?);
        mark_written_uptodate(index, &errors);
        return Ok(errors);
    }

    // Narrow the state to the entries that still need writing, check those out, then put
    // the full list back with the stat data the checkout recorded for each one it wrote.
    // The path storage is left alone throughout — `checkout()` takes it and returns it —
    // so every entry's path range stays valid on both sides of the call.
    let mut all = index.swap_entries(Vec::new());
    if stale.is_empty() {
        index.swap_entries(all);
        return Ok(Vec::new());
    }
    index.swap_entries(stale.iter().map(|&i| all[i].clone()).collect());
    let res = gix::worktree::state::checkout(index, dir, objects, files, bytes, should_interrupt, options).map(written_errors);
    if let Ok(errors) = &res {
        mark_written_uptodate(index, errors);
    }
    let written = index.swap_entries(Vec::new());
    for (slot, entry) in stale.into_iter().zip(written) {
        all[slot] = entry;
    }
    index.swap_entries(all);
    res
}

/// The entries a checkout could not write, in the order `check_updates()` and
/// `checkout_worktree()` reach them, whichever thread came upon each.
fn written_errors(
    outcome: gix::worktree::state::checkout::Outcome,
) -> Vec<gix::worktree::state::checkout::ErrorRecord> {
    let mut errors = outcome.errors;
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    errors
}

/// Put what a checkout of `written` recorded back onto `index`: the stat of each file it
/// wrote, and the up-to-date mark [`mark_written_uptodate`] gave it.
///
/// Only onto the entry naming the content that was written. A stat is true of the blob it
/// was measured from and of no other: stamped on an entry that names a different blob it
/// tells every later `status`, `diff` and `add` that the worktree matches the index when it
/// does not.
pub fn carry_written_stat(written: &gix::index::State, index: &mut gix::index::State) {
    use gix::index::entry::Flags;
    let fresh: std::collections::HashMap<BString, (gix::ObjectId, gix::index::entry::Mode, gix::index::entry::Stat, bool, bool)> = {
        let backing = written.path_backing();
        written
            .entries()
            .iter()
            .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode, e.stat, e.flags.contains(Flags::UPTODATE), e.flags.contains(Flags::ASSUME_VALID))))
            .collect()
    };
    let backing = index.path_backing().to_owned();
    for e in index.entries_mut() {
        if let Some((_, _, stat, uptodate, valid)) = fresh
            .get(e.path_in(&backing))
            .filter(|(id, mode, ..)| *id == e.id && *mode == e.mode)
        {
            e.stat = *stat;
            e.flags.set(Flags::UPTODATE, *uptodate);
            // `CE_VALID` from `fill_stat_cache_info()` under `core.ignoreStat`; an entry
            // already marked stays marked.
            if *valid {
                e.flags.insert(Flags::ASSUME_VALID);
            }
        }
    }
}

/// `update_ce_after_write()` (entry.c:270-279) under `state->refresh_cache`, which every
/// `unpack_trees()` checkout sets (unpack-trees.c:438): `fill_stat_cache_info()` records the
/// stat of the file just written and, for a regular file, `ce_mark_uptodate()`
/// (read-cache.c:193-204). The checkout recorded the stat; this is the mark.
///
/// It is what keeps a file written in the current second from counting as racily clean
/// against an index dated by the one it replaces: `is_racy_timestamp()` is only asked of
/// an entry that is `!ce_uptodate(ce)`, both in `do_write_index()`'s smudge and in
/// `prepare_to_write_split_index()`. An entry the checkout skipped — `SKIP_WORKTREE` — was
/// not written and is not marked.
fn mark_written_uptodate(
    index: &mut gix::index::State,
    failed: &[gix::worktree::state::checkout::ErrorRecord],
) {
    use gix::index::entry::{Flags, Mode};
    // `fill_stat_cache_info()` sets `CE_VALID` before it looks at the file type (read-cache.c:197),
    // so under `core.ignoreStat` every entry written carries it, symlinks included.
    let valid = crate::default_config::assume_unchanged();
    for (entry, path) in index.entries_mut_with_paths() {
        if failed.iter().any(|record| record.path == path) {
            continue;
        }
        if valid
            && !entry.flags.contains(Flags::SKIP_WORKTREE)
            && matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE | Mode::SYMLINK)
        {
            entry.flags.insert(Flags::ASSUME_VALID);
        }
        if !entry.flags.contains(Flags::SKIP_WORKTREE) && matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE) {
            entry.flags.insert(Flags::UPTODATE);
        }
    }
}

/// `ie_match_stat()` (read-cache.c) as `checkout_entry_ca()` asks it: does the work tree
/// already hold exactly what this entry names?
///
/// Three things have to agree, and the entry is written whenever any of them cannot be
/// established:
///
///  * the file exists and its **type** is the entry's — a gitlink is never skipped,
///    because a directory is not something a stat comparison can answer for;
///  * the recorded `stat` matches the file's under the repository's `core.checkStat` /
///    `core.trustCtime` settings, which is `ce_match_stat_basic()`;
///  * the file's **content** hashes to the entry's object id, which is git's
///    `ce_modified_check_fs()` — the branch it takes for a racily-clean entry, whose stat
///    cannot be trusted on its own.
///
/// The content is read only when the stat cannot answer alone: for an entry racy against
/// `indexed_at`, and for an index that has no timestamp, where nothing says which entries
/// are. It hashes the file raw, so there a path whose blob went through a clean filter
/// compares unequal and is rewritten, which can only write a file git would have left alone.
/// A non-racy match is taken at its word (read-cache.c:431-436), filter or not.
fn is_up_to_date(
    entry: &gix::index::Entry,
    backing: &gix::index::PathStorageRef,
    dir: &std::path::Path,
    stat_options: gix::index::entry::stat::Options,
    indexed_at: i64,
) -> bool {
    use gix::index::entry::Mode;
    // A `SKIP_WORKTREE` entry is never written — `chunk::process()` (gix-worktree-state)
    // skips it before it reaches `checkout_entry()` — but it still has to reach the
    // checkout, because the attribute id-mapping is built from exactly the entries handed
    // over. Calling it "up to date" here would drop the `.gitattributes` files
    // [`carry_attribute_files`] just carried in, which is the whole point of carrying them.
    if entry.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE) {
        return false;
    }
    if !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE | Mode::SYMLINK) {
        return false;
    }
    let path = entry.path_in(backing);
    // `check_path()` answers "not there" for a path that crosses a symlink (entry.c:429-440):
    // the checkout replaces the link with a directory, so a file seen through it does not count.
    if crate::porcelain::check_ignore::has_symlink_leading_path(dir, path) {
        return false;
    }
    let Ok(rela) = gix::path::try_from_bstr(path) else {
        return false;
    };
    let full = dir.join(rela);
    let Ok(md) = gix::index::fs::Metadata::from_path_no_follow(&full) else {
        return false;
    };
    // `ce_match_stat_basic()`'s type switch: a symlink entry needs a symlink on disk and a
    // blob entry needs a regular file, whatever the stat fields say.
    let type_matches = match entry.mode {
        Mode::SYMLINK => md.is_symlink(),
        _ => md.is_file(),
    };
    if !type_matches {
        return false;
    }
    // `ce_match_stat_basic()`'s `S_IFREG` arm: the executable bit is part of the mode git
    // compares, and no stat field carries it.
    if entry.mode == Mode::FILE_EXECUTABLE && !md.is_executable() {
        return false;
    }
    if entry.mode == Mode::FILE && md.is_executable() {
        return false;
    }
    let Ok(disk) = gix::index::entry::Stat::from_fs(&md) else {
        return false;
    };
    if !entry.stat.matches(&disk, stat_options) {
        return false;
    }
    if indexed_at != 0 && indexed_at > i64::from(entry.stat.mtime.secs) {
        return true;
    }
    let content = if md.is_symlink() {
        let Ok(target) = std::fs::read_link(&full) else {
            return false;
        };
        gix::path::into_bstr(target).into_owned().into()
    } else {
        let Ok(bytes) = std::fs::read(&full) else {
            return false;
        };
        bytes
    };
    gix::objs::compute_hash(entry.id.kind(), gix::objs::Kind::Blob, &content).is_ok_and(|id| id == entry.id)
}

/// Remove the now-empty ancestor directories of `full`, stopping at `workdir` or at the
/// first directory that still holds something.
///
/// ```c
/// if (remove_or_warn(ce->ce_mode, ce->name))
///         return;
/// schedule_dir_for_removal(ce->name, ce_namelen(ce));
/// ```
///
/// (`unlink_entry()`, unpack-trees.c.) Deleting the last file in a directory takes the
/// directory with it — `remove_scheduled_dirs()` walks back up as far as the emptiness
/// goes — so a checkout that drops `nested/deep/path.txt` leaves no `nested/` behind.
/// `check_updates()`'s `Updating files` meter (unpack-trees.c:361-377, 429-506).
///
/// `get_progress()` starts it only for an unpack that updates the work tree
/// and was asked to report (`o->update && o->verbose_update`), over every entry
/// marked `CE_UPDATE` or `CE_WT_REMOVE`; `display_progress(progress, ++cnt)`
/// follows each removal and each checked-out entry, and `stop_progress()` comes
/// once the writes are done. It is a delayed meter, so a prompt checkout draws
/// nothing at all.
pub struct UpdatingFiles(Option<std::sync::Arc<std::sync::Mutex<Option<crate::progress::Meter>>>>);

impl UpdatingFiles {
    /// `get_progress()`: `total` entries to remove or write, reported only when `on`.
    pub fn start(total: usize, on: bool) -> Result<Self, crate::progress::DelayError> {
        if !on {
            return Ok(UpdatingFiles(None));
        }
        let meter = crate::progress::Meter::delayed("Updating files", total, true)?;
        Ok(UpdatingFiles(Some(std::sync::Arc::new(std::sync::Mutex::new(Some(meter))))))
    }

    /// The `NULL` progress of an unpack that does not report.
    pub fn off() -> Self {
        UpdatingFiles(None)
    }

    /// One removal or checkout done.
    pub fn tick(&self) {
        if let Some(meter) = &self.0 {
            if let Some(meter) = meter.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
                meter.tick();
            }
        }
    }

    /// [`UpdatingFiles::tick`] as the per-entry hook the work-tree writer calls.
    pub fn hook(&self) -> Option<std::sync::Arc<dyn Fn() + Send + Sync>> {
        let meter = self.0.clone()?;
        Some(std::sync::Arc::new(move || UpdatingFiles(Some(meter.clone())).tick()))
    }

    /// `stop_progress(&progress)`.
    pub fn stop(self) {
        if let Some(meter) = self.0 {
            if let Some(meter) = meter.lock().unwrap_or_else(|p| p.into_inner()).take() {
                meter.stop("done");
            }
        }
    }
}

/// `check_leading_path(name, len, 1) >= 0` (symlinks.c:220-256), on which `unlink_entry()`
/// returns without removing anything (entry.c:602-603): a leading directory of `path` is
/// missing, or is something other than a real directory. Going on would unlink through a
/// symbolic link and take a file the entry does not name.
pub fn has_no_real_parent(workdir: &std::path::Path, path: &gix::bstr::BStr) -> bool {
    use gix::bstr::ByteSlice;
    path.find_iter(b"/").any(|at| {
        let dir = workdir.join(gix::path::from_bstr(path[..at].as_bstr()).as_ref());
        !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
    })
}

pub fn prune_empty_dirs(workdir: &std::path::Path, full: &std::path::Path) {
    let original: Option<&std::path::Path> = original_cwd();
    let mut cur = full.parent();
    while let Some(dir) = cur {
        if dir == workdir || !dir.starts_with(workdir) {
            break;
        }
        // ```c
        // if ((startup_info->original_cwd &&
        //      !strcmp(removal.buf, startup_info->original_cwd)) ||
        //     rmdir(removal.buf))
        //         break;
        // ```
        //
        // (`do_remove_scheduled_dirs()`, symlinks.c:288-291, and the same guard in
        // `remove_path()`, dir.c:3533-3535.) git never removes the directory the process
        // was started in — pulling the ground out from under the caller's shell is worse
        // than leaving one empty directory behind.
        // The caller's path may be relative (`../src` from inside it), so both sides are
        // resolved before they are compared.
        if original.is_some() && original == gix::path::realpath(dir).ok().as_deref() {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

/// `startup_info->original_cwd`: the directory this process was started in,
/// captured before anything can `chdir` away from it.
///
/// git normalises it against the work tree and drops it when it *is* the work
/// tree root (which is protected anyway); the comparison in
/// [`prune_empty_dirs`] is against an absolute path, so only the realpath is
/// needed here.
pub fn original_cwd() -> Option<&'static std::path::Path> {
    static ORIGINAL_CWD: std::sync::OnceLock<Option<std::path::PathBuf>> =
        std::sync::OnceLock::new();
    ORIGINAL_CWD
        .get_or_init(|| std::env::current_dir().ok().map(|dir| gix::path::realpath(&dir).unwrap_or(dir)))
        .as_deref()
}

/// The paths of `index` whose work-tree file already holds exactly what the entry
/// names — the entries [`checkout_subset`] would skip, asked *now*.
///
/// `unpack_trees()` settles `CE_UPDATE` while it merges, before `check_updates()`
/// unlinks anything (unpack-trees.c:455-469). A caller that removes files ahead of the
/// checkout takes this answer first, so a removal that happens to take an up-to-date
/// entry's file with it — `A` and `a` on a case-insensitive file system — does not turn
/// that entry into a write git never makes.
pub fn up_to_date_paths(
    index: &gix::index::State,
    dir: &std::path::Path,
    stat_options: gix::index::entry::stat::Options,
) -> std::collections::HashSet<gix::bstr::BString> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|entry| is_up_to_date(entry, backing, dir, stat_options, index.timestamp().unix_seconds()))
        .map(|entry| entry.path_in(backing).to_owned())
        .collect()
}
