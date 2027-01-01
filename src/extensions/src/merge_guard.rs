//! The two dirty-worktree gates `git merge` runs — ported from the two places
//! git enforces them, which are *not* the same check and do not fire together.
//!
//! 1. [`index_changes_from_head`] is merge-ort's `merge_start()` sanity check
//!    (`merge-ort.c`), which calls `repo_index_has_changes()` and refuses the
//!    whole merge when the index differs from `HEAD` *anywhere*. It is a
//!    strategy-level gate: only `ort`, `ours` and `octopus` run it, so a plain
//!    fast-forward accepts a staged change (verified against git 2.50.1).
//! 2. [`verify_two_way`] is `unpack_trees.c`'s `twoway_merge()` together with
//!    `verify_uptodate()` / `verify_absent()`, the checkout that moves the
//!    worktree from one tree to another. It is *per path*: a path both trees
//!    agree on is `keep_entry()`d without ever being looked at, which is why a
//!    locally modified file outside the merge's footprint is not a reason to
//!    refuse anything.
//!
//! Collapsing the two into one "is the worktree dirty at all" test — which is
//! what this port did before — refuses merges git performs. The most visible
//! case is `git pull` into a tree with unrelated local edits: git fast-forwards
//! and leaves the edits alone.
//!
//! The buckets in [`Clobber`] are git's `unpack_trees_error_types`, kept apart
//! because `display_error_msgs()` emits one block per type, in enum order.

use anyhow::Result;
use std::collections::{BTreeSet, HashMap, HashSet};

use gix::bstr::{BString, ByteSlice};
use gix::hash::ObjectId;
use gix::index::entry::Mode;

/// A tree flattened to `path -> (id, mode)`. git's `same()` compares exactly
/// this pair, so the map doubles as the comparison unit.
type Flat = HashMap<BString, (ObjectId, Mode)>;

/// The paths that stop the worktree from moving onto a new tree, one bucket per
/// `unpack_trees_error_types` variant that a two-way merge can reach.
#[derive(Default)]
pub struct Clobber {
    /// `ERROR_WOULD_OVERWRITE` — `twoway_merge()`'s `reject_merge()`: the index
    /// entry matches neither the tree being left nor the one being entered, so
    /// the checkout would drop a staged change.
    pub would_overwrite: Vec<BString>,
    /// `ERROR_NOT_UPTODATE_FILE` — `verify_uptodate()`: the worktree file does
    /// not match the index entry the checkout is about to replace.
    pub not_uptodate: Vec<BString>,
    /// `ERROR_NOT_UPTODATE_DIR` — `verify_clean_subdirectory()`: a directory
    /// stands where the checkout wants a file (or wants nothing), and removing
    /// it would lose the untracked files inside.
    pub not_uptodate_dir: Vec<BString>,
    /// `ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN` — `verify_absent()`: an
    /// untracked file sits where the new tree wants to write.
    pub untracked_overwritten: Vec<BString>,
    /// `ERROR_WOULD_LOSE_UNTRACKED_REMOVED` — `verify_absent()` for a path the
    /// new tree drops that the index no longer carries either.
    pub untracked_removed: Vec<BString>,
    /// `ERROR_WOULD_LOSE_SUBMODULE` — `check_submodule_move_head()`: under
    /// `--recurse-submodules`, the dry-run move of a submodule the checkout
    /// touches was refused.
    pub lost_submodule: Vec<BString>,
}

impl Clobber {
    /// Whether the checkout may proceed.
    pub fn is_empty(&self) -> bool {
        self.would_overwrite.is_empty()
            && self.not_uptodate.is_empty()
            && self.not_uptodate_dir.is_empty()
            && self.untracked_overwritten.is_empty()
            && self.untracked_removed.is_empty()
            && self.lost_submodule.is_empty()
    }

    /// `display_error_msgs()`: one `error:` block per non-empty bucket in enum
    /// order — each path on its own tab-indented line, then the bucket's advice
    /// line — followed by a single `Aborting`. `cmd` is the verb
    /// `setup_unpack_trees_porcelain()` interpolates (`merge`, `checkout`, …).
    ///
    /// `ERROR_WOULD_OVERWRITE` and `ERROR_NOT_UPTODATE_FILE` carry the same
    /// wording in git's porcelain table, so a merge blocked by both prints the
    /// block twice — reproduced here rather than folded.
    pub fn report(&self, cmd: &str) {
        // `setup_unpack_trees_porcelain()` picks between two format strings per
        // bucket: with `advice_enabled(ADVICE_COMMIT_BEFORE_MERGE)` the advice
        // sentence is glued onto the end, without it the format stops after the
        // path list — which already ends in a newline, so `error()`'s own trailing
        // newline leaves the blank line git prints in its place
        // (unpack-trees.c:119-174).
        let hint = crate::advice::Advice::CommitBeforeMerge.enabled();
        let block = |paths: &[BString], headline: &str, advice: &str| {
            if paths.is_empty() {
                return;
            }
            eprintln!("error: {headline}");
            for path in paths {
                eprintln!("\t{}", quote_path(path));
            }
            match hint {
                true => eprintln!("{advice}"),
                false => eprintln!(),
            }
        };
        // `setup_unpack_trees_porcelain()` names the command twice: once as it is
        // for the headline, and once as the *action* the advice tells you to
        // finish first — where `checkout` reads `switch branches`.
        let action = match cmd {
            "checkout" => "switch branches",
            other => other,
        };
        let overwritten =
            format!("Your local changes to the following files would be overwritten by {cmd}:");
        let commit_advice = format!("Please commit your changes or stash them before you {action}.");
        let move_advice = format!("Please move or remove them before you {action}.");
        block(&self.would_overwrite, &overwritten, &commit_advice);
        block(&self.not_uptodate, &overwritten, &commit_advice);
        // The one porcelain message with no advice sentence, so `error()`'s
        // newline after the path list is always the blank line.
        if !self.not_uptodate_dir.is_empty() {
            eprintln!("error: Updating the following directories would lose untracked files in them:");
            for path in &self.not_uptodate_dir {
                eprintln!("\t{}", quote_path(path));
            }
            eprintln!();
        }
        block(
            &self.untracked_overwritten,
            &format!("The following untracked working tree files would be overwritten by {cmd}:"),
            &move_advice,
        );
        block(
            &self.untracked_removed,
            &format!("The following untracked working tree files would be removed by {cmd}:"),
            &move_advice,
        );
        // `msgs[ERROR_WOULD_LOSE_SUBMODULE] = _("Cannot update submodule:\n%s")`
        // (unpack-trees.c:194-195): no advice, so `error()`'s newline after the
        // path list is the blank line.
        if !self.lost_submodule.is_empty() {
            eprintln!("error: Cannot update submodule:");
            for path in &self.lost_submodule {
                eprintln!("\t{}", quote_path(path));
            }
            eprintln!();
        }
        if !self.is_empty() {
            eprintln!("Aborting");
        }
    }

    /// `add_rejected_path()` without `show_all_errors`: the plumbing message
    /// table (`unpack_plumbing_errors`), one `error:` line per path as it is
    /// rejected, and no `Aborting`. This is what a caller that reaches the
    /// checkout through `read-tree -u -m` prints — the octopus strategy's
    /// per-head merges, where `setup_unpack_trees_porcelain()` never ran.
    pub fn report_plumbing(&self) {
        let block = |paths: &[BString], msg: fn(&str) -> String| {
            for path in paths {
                eprintln!("error: {}", msg(&quote_path(path)));
            }
        };
        block(&self.would_overwrite, |p| {
            format!("Entry '{p}' would be overwritten by merge. Cannot merge.")
        });
        block(&self.not_uptodate, |p| {
            format!("Entry '{p}' not uptodate. Cannot merge.")
        });
        block(&self.not_uptodate_dir, |p| {
            format!("Updating '{p}' would lose untracked files in it")
        });
        block(&self.untracked_overwritten, |p| {
            format!("Untracked working tree file '{p}' would be overwritten by merge.")
        });
        block(&self.untracked_removed, |p| {
            format!("Untracked working tree file '{p}' would be removed by merge.")
        });
        block(&self.lost_submodule, |p| format!("Submodule '{p}' cannot checkout new HEAD."));
    }
}

/// git's `repo_index_has_changes()`: the paths where the index differs from
/// `head_tree`, in path order (git's diff order), unquoted — the exact list
/// merge-ort's `merge_start()` interpolates into its refusal.
pub fn index_changes_from_head(
    repo: &gix::Repository,
    head_tree: ObjectId,
    index: &gix::index::State,
) -> Result<Vec<BString>> {
    use gix::diff::index::ChangeRef;
    use gix::status::tree_index::TrackRenames;

    let mut paths: BTreeSet<BString> = BTreeSet::new();
    repo.tree_index_status(
        &head_tree,
        index,
        None,
        TrackRenames::Disabled,
        |change, _tree_index, _worktree_index| -> Result<_, std::convert::Infallible> {
            match change {
                ChangeRef::Addition { location, .. }
                | ChangeRef::Deletion { location, .. }
                | ChangeRef::Modification { location, .. } => {
                    paths.insert(location.into_owned());
                }
                // Rename tracking is disabled above, so this never fires.
                ChangeRef::Rewrite { .. } => {}
            }
            Ok(gix::diff::index::Action::Continue(()))
        },
    )?;
    Ok(paths.into_iter().collect())
}

/// The refusal merge-ort's `merge_start()` prints before any merging happens:
/// one line, the paths space-joined behind two spaces, unquoted.
pub fn report_index_changes(paths: &[BString]) {
    let joined = paths
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    eprintln!("error: Your local changes to the following files would be overwritten by merge:");
    eprintln!("  {joined}");
}

/// `unpack_trees()` with `fn = twoway_merge` over `old_tree -> new_tree`: which
/// paths refuse to be checked out over, given `index` and the worktree on disk.
///
/// Mirrors `twoway_merge()`'s case table. For every path the two trees disagree
/// on (the others are `keep_entry()`d untouched, and never checked):
///
/// * index already at the new entry — keep it, nothing to write.
/// * index at the old entry — `merged_entry()`/`deleted_entry()`, which run
///   `verify_uptodate()`: the worktree file must still match the index.
/// * path absent from the index but present in the old tree — the deletion was
///   staged, so the checkout would undo it: rejected.
/// * path absent from both index and old tree — an addition, so
///   `verify_absent()` requires nothing untracked in the way.
/// * a directory on disk where either check looks is `verify_clean_subdirectory()`'s:
///   it may go only when nothing tracked inside is modified and nothing
///   untracked is inside.
/// * anything else (index matching neither side) — rejected.
///
/// A worktree file that was *deleted* without staging is not dirt here: git's
/// `verify_uptodate_1()` returns 0 on `ENOENT` and simply rewrites the file.
pub fn verify_two_way(
    repo: &gix::Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    index: &gix::index::State,
) -> Result<Clobber> {
    verify_two_way_initial(repo, old_tree, new_tree, index, false)
}

/// [`verify_two_way`] with `o->initial_checkout`, which `checkout` sets to
/// `is_index_unborn()` (builtin/checkout.c:829). `twoway_merge()` then sends every
/// new-tree path the index lacks to `merged_entry()` instead of taking it for a
/// staged deletion (unpack-trees.c:2977-2987), so `verify_absent()` refuses each
/// one an untracked file stands in — the two trees agreeing on it or not.
pub fn verify_two_way_initial(
    repo: &gix::Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    index: &gix::index::State,
    initial_checkout: bool,
) -> Result<Clobber> {
    verify_two_way_recursing(repo, old_tree, new_tree, index, initial_checkout, false, None)
}

/// [`verify_two_way_initial`] under `--recurse-submodules`: `subs` is
/// `submodule_from_ce()`, and a gitlink naming a submodule is checked by dry-running
/// its move (`check_submodule_move_head()`, unpack-trees.c:315-333) where a file
/// would be checked by its stat data — in `verify_uptodate_1()` (:2244-2253),
/// `verify_absent_1()` (:2510-2531) and `merged_entry()` itself (:2592-2598,
/// :2621-2627). A gitlink is never `ce_uptodate()`: `refresh_cache_ent()` does
/// not mark one (read-cache.c:1425-1428), so every touched submodule is asked.
/// `preserve_ignored` is `o->preserve_ignored`, which leaves an ignored file in the way
/// protected like an untracked one (see [`scan`]).
pub(crate) fn verify_two_way_recursing(
    repo: &gix::Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    index: &gix::index::State,
    initial_checkout: bool,
    preserve_ignored: bool,
    subs: Option<&crate::porcelain::submodule_move::Recursion>,
) -> Result<Clobber> {
    verify_two_way_core(repo, old_tree, new_tree, index, initial_checkout, preserve_ignored, subs, None)
}

/// [`verify_two_way`] for the `checkout()` `merge_switch_to_result()` runs after a merge that
/// renormalized (merge-ort.c:4604-4645), which happens with the attribute direction merge-ort set,
/// `GIT_ATTR_CHECKOUT` (merge-ort.c:5084-5085), still in force.
///
/// `ie_match_stat()` hashes a racily clean file (read-cache.c:434-439) through `convert_to_git()`
/// with attr.c's stack as it stands: its root frame is `attr_root` when the merge built one, and
/// otherwise the first such comparison builds it from `o->src_index`, then the worktree
/// (attr.c:852-855). The second value is whether any file was compared, since a stack built here
/// is the one the checkout goes on to use.
pub(crate) fn verify_two_way_checkout_direction(
    repo: &gix::Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    index: &gix::index::File,
    attr_root: Option<Option<ObjectId>>,
) -> Result<(Clobber, bool)> {
    let compare = CheckoutCompare::new(repo, index, attr_root)?;
    let clobber = verify_two_way_core(repo, old_tree, new_tree, index, false, false, None, Some(&compare))?;
    Ok((clobber, compare.compared.get()))
}

/// The content comparison of [`verify_two_way_checkout_direction`].
pub(crate) struct CheckoutCompare<'a> {
    index: &'a gix::index::File,
    filter: std::cell::RefCell<Option<crate::porcelain::convert_to_git::WorktreeFilter>>,
    compared: std::cell::Cell<bool>,
}

impl<'a> CheckoutCompare<'a> {
    pub(crate) fn new(repo: &gix::Repository, index: &'a gix::index::File, attr_root: Option<Option<ObjectId>>) -> Result<Self> {
        let filter = crate::porcelain::convert_to_git::WorktreeFilter::with_attributes(
            repo,
            crate::merge_apply::checkout_attribute_stack(repo, index, attr_root)?,
        )?;
        Ok(CheckoutCompare {
            index,
            filter: std::cell::RefCell::new(Some(filter)),
            compared: std::cell::Cell::new(false),
        })
    }

    /// `verify_uptodate_1()` of the entry at `path` when `ie_match_stat()` has to read the file
    /// (unpack-trees.c:2240-2245, read-cache.c:434-439): `Some(true)` when it is up to date. `None`
    /// leaves the verdict to the stat comparison.
    pub(crate) fn uptodate(&self, repo: &gix::Repository, path: &BString) -> Option<bool> {
        use gix::index::entry::Flags;
        let entry = self.index.entry_by_path(path.as_bstr())?;
        if entry.flags.intersects(Flags::UPTODATE | Flags::SKIP_WORKTREE) {
            return None;
        }
        let full = repo.workdir_path(path.as_bstr())?;
        if !crate::index_racy::ie_match_stat_compares_data(repo, self.index, entry, &full) {
            return None;
        }
        self.compared.set(true);
        let mut filter = self.filter.borrow_mut();
        Some(!crate::index_racy::compare_data(repo, &mut filter, path.as_bstr(), &full, &entry.id))
    }

    /// Whether any file was hashed, which builds attr.c's stack when the merge did not.
    pub(crate) fn compared(&self) -> bool {
        self.compared.get()
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_two_way_core(
    repo: &gix::Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    index: &gix::index::State,
    initial_checkout: bool,
    preserve_ignored: bool,
    subs: Option<&crate::porcelain::submodule_move::Recursion>,
    checkout_compare: Option<&CheckoutCompare<'_>>,
) -> Result<Clobber> {
    let old = flatten(repo, old_tree)?;
    let new = flatten(repo, new_tree)?;
    let mut clobber = Clobber::default();
    let (cur, conflicted) = index_map(index);

    // The merge's footprint: every path the two trees disagree on, in path
    // order so the reported lists come out sorted like git's.
    let touched: BTreeSet<&BString> = old
        .keys()
        .chain(new.keys())
        .filter(|p| {
            old.get(*p) != new.get(*p) || (initial_checkout && !cur.contains_key(*p) && new.contains_key(*p))
        })
        .collect();
    if touched.is_empty() {
        return Ok(clobber);
    }

    // `merged_entry()` gives an entry with no index entry behind it `CE_NEW_SKIP_WORKTREE`
    // before it calls `verify_absent()` (unpack-trees.c:2569-2581), and in a sparse checkout
    // `verify_absent()` returns at once for such an entry (:2540-2541): the check waits for
    // the sparse loops, where a file in the way is a warning (`crate::unpack_sparse`).
    let sparse = sparse_patterns(repo).is_some();
    // What each path in the footprint asks of the disk, in traversal order.
    let mut checks: Vec<(&BString, Check)> = Vec::new();
    for path in touched {
        let (o, n) = (old.get(path), new.get(path));
        let check = match cur.get(path) {
            // An unmerged path cannot match any tree entry; git dies on a
            // conflicted index long before this, so treat it as a rejection.
            Some(_) if conflicted.contains(path) => Check::Reject,
            // Already at the target — `keep_entry()`, whatever the worktree holds.
            Some(c) if n == Some(c) => continue,
            // `merged_entry()` / `deleted_entry()` with the index at the old entry.
            Some(c) if o == Some(c) => match n {
                Some(_) => Check::Uptodate,
                None => Check::Deleted(o.expect("matched above").1),
            },
            Some(_) => Check::Reject,
            // Staged deletion of a path the merge changes: `twoway_merge()`
            // rejects rather than resurrect it.
            None if o.is_some() && n.is_some() && !initial_checkout => Check::Reject,
            None => match n {
                Some(_) if sparse => continue,
                Some(entry) => Check::Absent(entry.1, AbsentError::Overwritten),
                None => Check::Absent(o.expect("in the footprint").1, AbsentError::Removed),
            },
        };
        checks.push((path, check));
    }

    let is_dir = |path: &BString| {
        repo.workdir_path(path.as_bstr())
            .and_then(|full| full.symlink_metadata().ok())
            .is_some_and(|meta| meta.is_dir())
    };
    // Untracked files matter to `verify_absent()` and to every directory
    // `verify_clean_subdirectory()` would look into.
    let want_untracked = checks.iter().any(|(path, check)| match check {
        Check::Absent(..) => true,
        Check::Deleted(_) => is_dir(path),
        Check::Uptodate | Check::Reject => false,
    });
    let worktree = match checks.iter().all(|(_, check)| matches!(check, Check::Reject)) {
        true => Worktree::default(),
        false => scan(repo, want_untracked, preserve_ignored)?,
    };

    // `verify_uptodate()`: the file must still match the index. A directory
    // where the index has a file is not `ENOENT` and fails `ie_match_stat()`;
    // a gitlink is never in the way (see [`scan`]). The status pass passes over a
    // `CE_SKIP_WORKTREE` entry, whose file `verify_uptodate_1()` looks at all the same
    // (see [`SkipWorktreeUptodate`]).
    let skipped: HashMap<BString, &gix::index::Entry> = {
        let backing = index.path_backing();
        index
            .entries()
            .iter()
            .filter(|e| e.stage_raw() == 0 && e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE))
            .map(|e| (e.path_in(backing).to_owned(), e))
            .collect()
    };
    let skip_check = match skipped.is_empty() {
        true => None,
        false => Some(SkipWorktreeUptodate::new(repo, index, sparse_patterns(repo))?),
    };
    // The status pass calls an entry below a symbolic link removed (`check_removed()`), while
    // `verify_uptodate_1()` asks a bare `lstat()`, which finds the file the link leads to.
    let behind_link = |path: &BString| {
        repo.workdir()
            .is_some_and(|dir| crate::porcelain::check_ignore::has_symlink_leading_path(dir, path.as_bstr()))
    };
    let uptodate = |path: &BString, mode: Mode| {
        if let (Some(entry), Some(check)) = (skipped.get(path), &skip_check) {
            return !check.rejects(repo, entry, path.as_bstr());
        }
        if mode != Mode::COMMIT && behind_link(path) {
            let found = crate::porcelain::read_tree::StatCtx::new(repo, index)
                .ok()
                .zip(index.entry_by_path(path.as_bstr()))
                .map(|(stat, entry)| stat.probe(repo, entry, path.as_bstr()));
            return found != Some(crate::porcelain::read_tree::Probe::Changed);
        }
        if mode != Mode::COMMIT {
            if let Some(uptodate) = checkout_compare.and_then(|compare| compare.uptodate(repo, path)) {
                return uptodate;
            }
        }
        mode == Mode::COMMIT || !(is_dir(path) || worktree.modified.contains(path))
    };
    // `verify_clean_subdirectory()` (unpack-trees.c:2320-2393) for `path`, which
    // is a directory on disk while the checkout wants `mode` there or nothing:
    // a gitlink is left alone (this port never recurses into submodules, so
    // `verify_clean_submodule()` has no submodule to ask); every tracked entry
    // inside must be up to date, rejected under its own name otherwise; and
    // `read_directory()` must find no untracked file under `path/`.
    let clean_subdirectory = |clobber: &mut Clobber, path: &BString, mode: Mode| {
        if mode == Mode::COMMIT {
            return true;
        }
        let mut prefix = path.clone();
        prefix.push(b'/');
        let mut inside: Vec<(&BString, Mode)> = cur
            .iter()
            .filter(|(p, _)| p.starts_with(&prefix))
            .map(|(p, (_, mode))| (p, *mode))
            .collect();
        inside.sort_by(|a, b| a.0.cmp(b.0));
        if let Some((stale, _)) = inside.into_iter().find(|(p, mode)| !uptodate(p, *mode)) {
            clobber.not_uptodate.push(stale.clone());
            return false;
        }
        if worktree.untracked.iter().any(|p| p.starts_with(&prefix)) {
            clobber.not_uptodate_dir.push(path.clone());
            return false;
        }
        true
    };

    // `unpack_callback()` stops at a name whose non-directory entry is
    // rejected, so the subtree under it is never traversed.
    let mut rejected: Vec<&BString> = Vec::new();
    // The submodule `submodule_from_ce()` finds for an entry of `mode` at `path`.
    let submodule = |path: &BString, mode: Mode| subs.filter(|s| mode == Mode::COMMIT && s.is_submodule(path.as_bstr()));
    let present = |path: &BString| {
        repo.workdir_path(path.as_bstr())
            .is_some_and(|full| full.symlink_metadata().is_ok())
    };
    for (path, check) in checks {
        let under_rejected = rejected
            .iter()
            .any(|r| path.len() > r.len() && path.starts_with(r) && path[r.len()] == b'/');
        if under_rejected {
            continue;
        }
        let hex = |id: ObjectId| id.to_string();
        // `verify_uptodate()` on the index entry at `path`, when it names a submodule
        // that is there: the dry-run move from `HEAD` to it, refused as
        // `ERROR_WOULD_LOSE_SUBMODULE` and then as `ERROR_NOT_UPTODATE_FILE`.
        let submodule_uptodate = |clobber: &mut Clobber| -> Result<Option<bool>> {
            let (id, mode) = cur[path];
            let Some(subs) = submodule(path, mode).filter(|_| present(path)) else {
                return Ok(None);
            };
            if subs.check_move_head(path.as_bstr(), Some("HEAD"), Some(&hex(id)), false)? {
                clobber.lost_submodule.push(path.clone());
                clobber.not_uptodate.push(path.clone());
                return Ok(Some(false));
            }
            Ok(Some(true))
        };
        // `merged_entry()`'s own check of the new entry, from the entry it replaces.
        let merged_submodule = |clobber: &mut Clobber, from: Option<ObjectId>| -> Result<bool> {
            let Some((id, mode)) = new.get(path).copied() else { return Ok(true) };
            let Some(subs) = submodule(path, mode).filter(|s| s.exists(path.as_bstr())) else {
                return Ok(true);
            };
            if subs.check_move_head(path.as_bstr(), from.map(hex).as_deref(), Some(&hex(id)), false)? {
                clobber.lost_submodule.push(path.clone());
                return Ok(false);
            }
            Ok(true)
        };
        // `verify_absent_1()`'s submodule arm for the entry `ce` names.
        let absent_submodule = |clobber: &mut Clobber, ce: Option<(ObjectId, Mode)>| -> Result<Option<bool>> {
            let Some((id, mode)) = ce else { return Ok(None) };
            let Some(subs) = submodule(path, mode).filter(|_| present(path)) else {
                return Ok(None);
            };
            if subs.check_move_head(path.as_bstr(), Some(&hex(id)), None, false)? {
                clobber.lost_submodule.push(path.clone());
                return Ok(Some(false));
            }
            Ok(Some(true))
        };
        let special: Option<bool> = match &check {
            Check::Uptodate => {
                let replaces_sub = submodule(path, cur[path].1).is_some();
                let enters_sub = new.get(path).is_some_and(|(_, mode)| submodule(path, *mode).is_some());
                match replaces_sub || enters_sub {
                    false => None,
                    true => {
                        let ok = match submodule_uptodate(&mut clobber)? {
                            Some(ok) => ok,
                            None => {
                                let ok = uptodate(path, cur[path].1);
                                if !ok {
                                    clobber.not_uptodate.push(path.clone());
                                }
                                ok
                            }
                        };
                        Some(ok && merged_submodule(&mut clobber, Some(cur[path].0))?)
                    }
                }
            }
            // `deleted_entry()`: `verify_absent_if_directory()`, then `verify_uptodate()`.
            Check::Deleted(mode) if submodule(path, *mode).is_some() && present(path) => {
                match absent_submodule(&mut clobber, old.get(path).copied())? {
                    Some(false) => Some(false),
                    _ => Some(submodule_uptodate(&mut clobber)?.unwrap_or(true)),
                }
            }
            // `verify_absent()`, then for a new entry `merged_entry()`'s own check.
            Check::Absent(mode, error) if submodule(path, *mode).is_some() && present(path) => {
                let ce = match error {
                    AbsentError::Overwritten => new.get(path).copied(),
                    AbsentError::Removed => old.get(path).copied(),
                };
                match absent_submodule(&mut clobber, ce)? {
                    Some(false) => Some(false),
                    _ => Some(!matches!(error, AbsentError::Overwritten) || merged_submodule(&mut clobber, None)?),
                }
            }
            _ => None,
        };
        if let Some(ok) = special {
            if !ok {
                rejected.push(path);
            }
            continue;
        }
        let ok = match check {
            Check::Reject => {
                clobber.would_overwrite.push(path.clone());
                false
            }
            Check::Uptodate => {
                let ok = uptodate(path, cur[path].1);
                if !ok {
                    clobber.not_uptodate.push(path.clone());
                }
                ok
            }
            // `deleted_entry()`: `verify_absent_if_directory()`, then `verify_uptodate()`.
            Check::Deleted(mode) => {
                if is_dir(path) && !clean_subdirectory(&mut clobber, path, mode) {
                    false
                } else {
                    let ok = uptodate(path, cur[path].1);
                    if !ok {
                        clobber.not_uptodate.push(path.clone());
                    }
                    ok
                }
            }
            // `verify_absent()`: an untracked file is rejected outright, a
            // directory goes to `verify_clean_subdirectory()`.
            Check::Absent(mode, error) => {
                if is_dir(path) {
                    clean_subdirectory(&mut clobber, path, mode)
                } else if worktree.untracked.contains(path) {
                    match error {
                        AbsentError::Overwritten => clobber.untracked_overwritten.push(path.clone()),
                        AbsentError::Removed => clobber.untracked_removed.push(path.clone()),
                    }
                    false
                } else {
                    true
                }
            }
        };
        if !ok {
            rejected.push(path);
        }
    }
    Ok(clobber)
}

/// `verify_uptodate()` for an entry carrying `CE_SKIP_WORKTREE` (unpack-trees.c:2224-2280).
///
/// The status pass a gate otherwise relies on takes such an entry for clean, the way
/// `refresh_index()` does, but `verify_uptodate_1()` does not trust the bit: "CE_VALID and
/// CE_SKIP_WORKTREE cheat, we better check again", so the entry is `lstat()`ed and run
/// through `ie_match_stat(..., CE_MATCH_IGNORE_VALID|CE_MATCH_IGNORE_SKIP_WORKTREE)` even
/// under `o->reset`. The only way out is `verify_uptodate()`'s own:
///
/// ```c
/// if (!o->skip_sparse_checkout &&
///     (ce->ce_flags & CE_SKIP_WORKTREE) &&
///     (ce->ce_flags & CE_NEW_SKIP_WORKTREE))
///         return 0;
/// ```
///
/// `o->skip_sparse_checkout` is set whenever `core.sparseCheckout` is off or the run does
/// not update the worktree (unpack-trees.c:1931-1932), or no pattern file can be read
/// (:1836); otherwise `CE_NEW_SKIP_WORKTREE` is the pattern list's verdict on the path
/// (`mark_new_skip_worktree()`, :1977-1979). In a repository that is not a sparse
/// checkout, a file `update-index --skip-worktree` hides is therefore checked like any other.
pub(crate) struct SkipWorktreeUptodate {
    stat: crate::porcelain::read_tree::StatCtx,
    /// The pattern list when `o->skip_sparse_checkout` is clear.
    patterns: Option<crate::porcelain::sparse_checkout::UnpackPatterns>,
}

impl SkipWorktreeUptodate {
    /// `patterns` is the list `unpack_trees()` read, `None` when it left
    /// `o->skip_sparse_checkout` set ([`sparse_patterns`] for a run that updates the worktree).
    pub(crate) fn new(
        repo: &gix::Repository,
        index: &gix::index::State,
        patterns: Option<crate::porcelain::sparse_checkout::UnpackPatterns>,
    ) -> Result<Self> {
        Ok(Self {
            stat: crate::porcelain::read_tree::StatCtx::new(repo, index)?,
            patterns,
        })
    }

    /// Whether `verify_uptodate()` rejects `entry`, a `CE_SKIP_WORKTREE` one named `path`.
    /// `lstat()` failing is `ENOENT`, which is never a rejection.
    pub(crate) fn rejects(&self, repo: &gix::Repository, entry: &gix::index::Entry, path: &gix::bstr::BStr) -> bool {
        if self.patterns.as_ref().is_some_and(|p| !p.path_in_sparse_checkout(path)) {
            return false;
        }
        self.stat.probe(repo, entry, path) == crate::porcelain::read_tree::Probe::Changed
    }
}

/// The pattern list `unpack_trees()` reads when `core.sparseCheckout` is on
/// (unpack-trees.c:1931-1936), `None` when it leaves `o->skip_sparse_checkout` set.
pub(crate) fn sparse_patterns(repo: &gix::Repository) -> Option<crate::porcelain::sparse_checkout::UnpackPatterns> {
    let config = repo.config_snapshot();
    if !config.boolean("core.sparseCheckout").unwrap_or(false) {
        return None;
    }
    let cone = config.boolean("core.sparseCheckoutCone").unwrap_or(false);
    crate::porcelain::sparse_checkout::UnpackPatterns::load(repo, cone)
}

/// What `twoway_merge()` asks of the disk for one path of the footprint.
enum Check {
    /// `reject_merge()`: the index matches neither tree.
    Reject,
    /// `merged_entry()` over the index's old entry: `verify_uptodate()`.
    Uptodate,
    /// `deleted_entry()` over the index's old entry, whose tree mode is given.
    Deleted(Mode),
    /// A path the index does not have: `verify_absent()` for the entry of this
    /// mode, failing with the given error.
    Absent(Mode, AbsentError),
}

/// The `verify_absent()` error a file in the way is reported under.
enum AbsentError {
    /// `ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN`
    Overwritten,
    /// `ERROR_WOULD_LOSE_UNTRACKED_REMOVED`
    Removed,
}

/// `unpack_trees()` with `fn = threeway_merge` and `o->aggressive` — that is,
/// `git read-tree -u -m --aggressive <base> <ours> <theirs>`, the one gate the
/// octopus strategy runs per head before it ever calls `git write-tree`.
///
/// This has to be a *separate* check from [`verify_two_way`] rather than a
/// post-hoc look at the merged tree, because the ordering is observable: git's
/// `read-tree` refuses without having written anything, so a refused octopus
/// leaves no merged tree (and no merged blobs) behind in the object database.
///
/// `threeway_merge()`'s case table is transcribed below, with `stages[0]` the
/// index, `stages[1]` the base, `stages[2]` (`head`) ours and `stages[3]`
/// (`remote`) theirs. The D/F-conflict entries have no counterpart in this
/// flattened path map, so `df_conflict_head`/`df_conflict_remote` are always 0
/// and the branches they guard collapse to their taken side.
pub fn verify_three_way(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    index: &gix::index::State,
) -> Result<Clobber> {
    let base = flatten(repo, base_tree)?;
    let ours = flatten(repo, ours_tree)?;
    let theirs = flatten(repo, theirs_tree)?;
    let (cur, conflicted) = index_map(index);
    let mut clobber = Clobber::default();

    // Deferred so the worktree is scanned once, and only when it can matter.
    let mut uptodate: Vec<&BString> = Vec::new();
    let mut absent_overwritten: Vec<&BString> = Vec::new();
    let mut absent_removed: Vec<&BString> = Vec::new();

    let paths: BTreeSet<&BString> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .chain(cur.keys())
        .collect();

    for path in paths {
        let anc = base.get(path);
        let head = ours.get(path);
        let remote = theirs.get(path);
        let idx = cur.get(path);
        // An unmerged index entry never reaches `read-tree -m`: git refuses the
        // whole command with "you need to resolve your current index first".
        if conflicted.contains(path) {
            clobber.would_overwrite.push(path.clone());
            continue;
        }

        // `merged_entry(ce, old)` reduced to the two checks it can fail: an
        // addition must find nothing untracked in the way, and a replacement
        // must find the worktree still matching the index entry it replaces.
        let mut merged_entry = |ce: Option<&(ObjectId, Mode)>, old: Option<&(ObjectId, Mode)>| {
            match old {
                None => absent_overwritten.push(path),
                Some(old) if Some(old) == ce => {}
                Some(_) => uptodate.push(path),
            }
        };

        // `if (!same(remote, head))` guards both matches, so they stay 0 when
        // the two sides agree.
        let (head_match, remote_match) = if remote == head {
            (false, false)
        } else {
            (anc == head, anc == remote)
        };

        // #14, #14ALT, #2ALT: ours reverted to the base, so theirs wins and the
        // index is allowed to already hold the result.
        if remote.is_some() && head_match && !remote_match {
            if idx.is_some() && idx != remote && idx != head {
                clobber.would_overwrite.push(path.clone());
            } else {
                merged_entry(remote, idx);
            }
            continue;
        }
        // Outside that one exception the index must match ours.
        if idx.is_some() && idx != head {
            clobber.would_overwrite.push(path.clone());
            continue;
        }
        if head.is_some() {
            // #5ALT, #15 (both sides identical) and #13, #3ALT (theirs reverted
            // to the base): ours wins, which the index already holds.
            if head == remote || (remote_match && !head_match) {
                merged_entry(head, idx);
                continue;
            }
        }
        // #1: absent from both sides and from at least one base.
        if head.is_none() && remote.is_none() && anc.is_none() {
            continue;
        }

        // `if (o->aggressive)`: deleted on both sides, or deleted on one and
        // untouched on the other.
        let (head_deleted, remote_deleted) = (head.is_none(), remote.is_none());
        if (head_deleted && remote_deleted)
            || (head_deleted && remote.is_some() && remote_match)
            || (remote_deleted && head.is_some() && head_match)
        {
            // `deleted_entry(index, index)` — `old` is the index entry itself,
            // so the branch that runs is `verify_uptodate`.
            match idx {
                Some(_) => uptodate.push(path),
                // `ce` falls back to head/remote/base, and only a live `head`
                // reaches the untracked check.
                None if !head_deleted => absent_removed.push(path),
                None => {}
            }
            continue;
        }
        // "Added in both, identically" is already covered by `head == remote`
        // above, so the aggressive block has nothing left to resolve.

        // The "no merge" cases keep all three stages, and git demands an
        // up-to-date index first so the conflict markers do not land on top of
        // unsaved work.
        if idx.is_some() {
            uptodate.push(path);
        }
    }

    if uptodate.is_empty() && absent_overwritten.is_empty() && absent_removed.is_empty() {
        return Ok(clobber);
    }
    let want_untracked = !absent_overwritten.is_empty() || !absent_removed.is_empty();
    let worktree = scan(repo, want_untracked, false)?;
    for path in uptodate {
        if worktree.modified.contains(path) {
            clobber.not_uptodate.push(path.clone());
        }
    }
    for path in absent_overwritten {
        if worktree.untracked.contains(path) && is_plain_file(repo, path) {
            clobber.untracked_overwritten.push(path.clone());
        }
    }
    for path in absent_removed {
        if worktree.untracked.contains(path) && is_plain_file(repo, path) {
            clobber.untracked_removed.push(path.clone());
        }
    }
    Ok(clobber)
}

/// Whether the path in the way is a plain file rather than a directory.
///
/// `check_ok_to_remove()` rejects a file outright, but hands a directory to
/// `verify_clean_subdirectory()`, which lets through a gitlink whose submodule
/// already sits at the target commit and otherwise counts the untracked files
/// inside. [`verify_two_way`] ports that walk; the three-way gate does not yet,
/// and leaves a directory in the way to the checkout, which keeps meta-repo
/// merges that add a submodule already present on disk working, as they do
/// under git.
fn is_plain_file(repo: &gix::Repository, path: &BString) -> bool {
    repo.workdir_path(path.as_bstr())
        .and_then(|full| full.symlink_metadata().ok())
        .is_some_and(|meta| !meta.is_dir())
}

/// Flatten a tree into `path -> (id, mode)` through its index representation,
/// which already expands nested trees into slash-separated paths.
fn flatten(repo: &gix::Repository, tree: ObjectId) -> Result<Flat> {
    let index = repo.index_from_tree(&tree)?;
    let backing = index.path_backing();
    Ok(index
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode)))
        .collect())
}

/// The index in the same shape as a flattened tree, plus the paths carrying
/// conflict stages (which no tree entry can match).
fn index_map(index: &gix::index::State) -> (Flat, HashSet<BString>) {
    let backing = index.path_backing();
    let mut flat = Flat::with_capacity(index.entries().len());
    let mut conflicted = HashSet::new();
    for e in index.entries() {
        let path = e.path_in(backing).to_owned();
        if e.stage_raw() != 0 {
            conflicted.insert(path.clone());
            continue;
        }
        flat.insert(path, (e.id, e.mode));
    }
    (flat, conflicted)
}

/// The two facts the gate needs from the worktree, from a single status pass.
#[derive(Default)]
struct Worktree {
    /// Tracked paths whose worktree content differs from the index — git's
    /// `ie_match_stat()` mismatch. A path deleted from the worktree is left out:
    /// `verify_uptodate_1()` accepts `ENOENT` and rewrites the file.
    modified: HashSet<BString>,
    /// Untracked (and not ignored) worktree files. Empty unless the caller asked
    /// for them, since collecting them means walking the directory tree.
    untracked: HashSet<BString>,
}

fn scan(repo: &gix::Repository, want_untracked: bool, preserve_ignored: bool) -> Result<Worktree> {
    use gix::status::index_worktree::Item as IndexWorktreeItem;
    use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};

    let mut state = Worktree {
        modified: HashSet::new(),
        untracked: HashSet::new(),
    };
    let untracked_files = if want_untracked {
        // One entry per file: the default collapses an untracked directory into
        // a single record, which would hide `dir/file` from the lookup below.
        gix::status::UntrackedFiles::Files
    } else {
        gix::status::UntrackedFiles::None
    };
    let patterns: Vec<BString> = Vec::new();
    // `o->preserve_ignored` leaves `o->internal.dir` unset (unpack-trees.c:1922-1926), so
    // `verify_absent_1()` has no `is_excluded()` to consult (:2437-2443) and
    // `verify_clean_subdirectory()` reads the directory without the standard excludes
    // (:2382-2384): an ignored file stands in the way like any untracked one, each file
    // under an ignored directory included.
    let iter = repo
        .status(gix::progress::Discard)?
        .untracked_files(untracked_files)
        .dirwalk_options(|opts| match preserve_ignored {
            true => opts
                .emit_ignored(Some(gix::dir::walk::EmissionMode::Matching))
                .recurse_ignored_directories(true),
            false => opts,
        })
        .into_iter(patterns)?;
    for item in iter {
        let gix::status::Item::IndexWorktree(iw) = item? else {
            continue;
        };
        match iw {
            IndexWorktreeItem::Modification {
                rela_path, status, ..
            } => match status {
                // A file gone from disk is rewritten, not a refusal.
                EntryStatus::Change(Change::Removed) => {}
                // Racily clean: the content still matches.
                EntryStatus::NeedsUpdate(_) => {}
                // A submodule is never in the way: `verify_uptodate_1()` hands a
                // gitlink to `check_submodule_move_head()` — a no-op unless the
                // command recurses into submodules — and returns 0 without ever
                // consulting `ie_match_stat`'s verdict. Dirty content inside the
                // submodule, or a submodule `HEAD` that has moved away from the
                // recorded gitlink, therefore does not stop a checkout or a
                // merge that changes that gitlink: the superproject's index is
                // updated and the submodule worktree is left exactly as it is.
                EntryStatus::Change(Change::SubmoduleModification(_)) => {}
                EntryStatus::Change(_) | EntryStatus::Conflict { .. } | EntryStatus::IntentToAdd => {
                    state.modified.insert(rela_path);
                }
            },
            IndexWorktreeItem::DirectoryContents { entry, .. } => match entry.status {
                gix::dir::entry::Status::Untracked => {
                    state.untracked.insert(entry.rela_path);
                }
                // The ignored directory itself is walked into, so only what is in it counts.
                gix::dir::entry::Status::Ignored(_) if entry.disk_kind != Some(gix::dir::entry::Kind::Directory) => {
                    state.untracked.insert(entry.rela_path);
                }
                _ => {}
            },
            IndexWorktreeItem::Rewrite { .. } => {}
        }
    }
    Ok(state)
}

/// `quote_c_style()`: the name verbatim unless some byte needs escaping, in which
/// case the whole name double-quoted with C escapes. The table and the
/// `core.quotePath` flag it reads live in [`crate::quote`], shared with every
/// other verb that prints a path.
fn quote_path(path: &BString) -> String {
    crate::quote::quoted_name_string(path.as_slice())
}
