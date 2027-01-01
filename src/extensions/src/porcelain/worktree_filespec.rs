//! The three worktree-side rules `diff-lib.c` and `wt-status.c` share when they turn
//! an index entry into a diff filespec, kept in one place so the callers cannot drift.
//!
//! gix's index↔worktree comparison answers a slightly different question than git's:
//! it reports `Change::Removed` for *any* non-submodule entry whose path `lstat`s as a
//! directory (`gix-status/src/index_as_worktree/function.rs:379-394`), while
//! `check_removed()` (diff-lib.c:42) first asks whether that directory is a repository.
//! Every caller that consumes gix's verdict has to re-ask, so the lookup lives here:
//!
//! * [`gitlink_head`] — `repo_resolve_gitlink_ref()` (refs.c:2283).
//! * [`removed_became_gitlink`] — the `S_ISDIR(st->st_mode)` arm of `check_removed()`.
//! * [`set_absent_resource`] — the *invalid filespec* the blob platform has no state
//!   for, needed by every caller that renders a patch for a vanished path.
//! * [`subproject_image`] — `diff_populate_gitlink()` (diff.c:4475).
//!
//! [`super::diff`] carries its own copies of the last two, shaped around its private
//! `NewSide` enum; they should fold into this module the next time that file is
//! touched.

use anyhow::Result;
use gix::bstr::BStr;
use gix::diff::blob::ResourceKind;
use gix::objs::tree::EntryKind;
use gix::ObjectId;
use std::path::Path;

/// `repo_resolve_gitlink_ref(r, <rela_path>, "HEAD", &sub)` (refs.c:2283): the commit
/// the repository at `workdir/rela_path` has checked out, or `None` when the path is
/// not a repository at all or its `HEAD` is unborn.
///
/// The C returns `-1` both when `repo_get_submodule_ref_store()` finds no ref store and
/// when the resolved id is null, and `check_removed()` treats the two identically — so
/// one `Option` covers both.
pub(crate) fn gitlink_head(workdir: &Path, rela_path: &BStr) -> Option<ObjectId> {
    let abs = workdir.join(gix::path::from_bstr(rela_path).as_ref());
    gix::open(&abs)
        .ok()?
        .head_id()
        .ok()
        .map(gix::Id::detach)
        .filter(|id| !id.is_null())
}

/// `check_removed()` (diff-lib.c:42-78) for the entry `rela_path`, a gitlink when
/// `is_gitlink`: whether `run_diff_files()` calls it deleted.
///
/// ```c
/// if (lstat(ce->name, st) < 0) {
///         if (!is_missing_file_error(errno))
///                 return -1;
///         return 1;
/// }
/// if (has_symlink_leading_path(ce->name, ce_namelen(ce)))
///         return 1;
/// if (S_ISDIR(st->st_mode)) {
///         struct object_id sub;
///         if (!S_ISGITLINK(ce->ce_mode) &&
///             repo_resolve_gitlink_ref(the_repository, ce->name, "HEAD", &sub))
///                 return 1;
/// }
/// return 0;
/// ```
pub(crate) fn is_removed(workdir: &Path, rela_path: &BStr, is_gitlink: bool) -> bool {
    match std::fs::symlink_metadata(workdir.join(gix::path::from_bstr(rela_path).as_ref())) {
        Err(err) => is_missing_file_error(&err),
        Ok(_) if super::check_ignore::has_symlink_leading_path(workdir, rela_path) => true,
        Ok(md) => md.is_dir() && !is_gitlink && gitlink_head(workdir, rela_path).is_none(),
    }
}

/// `is_missing_file_error()` (wrapper.h): `ENOENT` or `ENOTDIR`.
fn is_missing_file_error(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// `check_removed()`'s directory arm (diff-lib.c:58):
///
/// ```c
/// if (S_ISDIR(st->st_mode)) {
///         struct object_id sub;
///         if (!S_ISGITLINK(ce->ce_mode) &&
///             repo_resolve_gitlink_ref(the_repository, ce->name, "HEAD", &sub))
///                 return 1;
/// }
/// return 0;
/// ```
///
/// gix has already decided the entry is `Change::Removed`; this re-asks git's question
/// for the one case where the two disagree. `Some(head)` means the vanished blob's name
/// was taken by a checked-out repository, so git reports a *type change* to `160000`
/// rather than a deletion — `T` in `--raw`, `mode change 100644 => 160000` in
/// `--summary`, `.T` with the `SC` submodule field in `status --porcelain=v2`. `None`
/// means the removal stands.
///
/// The `lstat` is deliberate: a symlink pointing at a repository is `S_IFLNK`, not
/// `S_IFDIR`, so the C never reaches the gitlink lookup for it — and neither does gix,
/// which uses `Metadata::from_path_no_follow` for the same decision.
pub(crate) fn removed_became_gitlink(workdir: &Path, rela_path: &BStr) -> Option<ObjectId> {
    let abs = workdir.join(gix::path::from_bstr(rela_path).as_ref());
    if !std::fs::symlink_metadata(&abs).is_ok_and(|md| md.is_dir()) {
        return None;
    }
    gitlink_head(workdir, rela_path)
}

/// Every stage-0 gitlink, in index order, whose `<path>/.git` makes
/// `is_submodule_modified()` die (submodule.c:1892-1899) when `run_diff_files()` or
/// `get_stat_data()` reaches it, as `(path, message)`; the message has no `fatal: `.
/// The first is the one git dies on.
///
/// The walk is the one both of those take to the call:
///
/// ```c
/// if (ce->ce_flags & (CE_VALID | CE_FSMONITOR_VALID)) { changed = 0; … }  /* diff-lib.c:246 */
/// changed = check_removed(ce, &st);                    /* lstat; leading symlink */
/// changed = match_stat_with_submodule(…);              /* diff-lib.c:88-107 */
///         changed = ie_match_stat(…);   /* skip-worktree, CE_VALID, i-t-a: read-cache.c:401-414 */
///         …
///         else if (!ignore_dirty_submodules && (!changed || dirty_submodules))
///                 *dirty_submodule = is_submodule_modified(ce->name, …);
/// ```
///
/// A gitlink's `ie_match_stat()` is `TYPE_CHANGED` over anything but a directory and
/// `ce_compare_gitlink()` over one (read-cache.c:331-337), which calls a `HEAD` that
/// does not resolve unchanged (read-cache.c:268-284); gitlinks are never racy
/// (`is_racy_timestamp()`, read-cache.c:368-373). Neither caller raises
/// `dirty_submodules`, so only an unchanged gitlink is asked. `consider` is the
/// caller's own gate: its pathspec, and the `ignore=dirty`/`ignore=all` that sets
/// `ignore_dirty_submodules` or `ignore_submodules` for the path.
pub(crate) fn unusable_gitlinks(
    repo: &gix::Repository,
    index: &gix::index::File,
    mut consider: impl FnMut(&BStr) -> bool,
) -> Vec<(gix::bstr::BString, String)> {
    use gix::index::entry::{Flags, Mode, Stage};
    let mut out = Vec::new();
    let Some(workdir) = repo.workdir() else {
        return out;
    };
    for e in index.entries() {
        if e.stage() != Stage::Unconflicted || e.mode != Mode::COMMIT {
            continue;
        }
        if e.flags.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID | Flags::INTENT_TO_ADD) {
            continue;
        }
        let path = e.path(index);
        if !consider(path) {
            continue;
        }
        let abs = workdir.join(gix::path::from_bstr(path).as_ref());
        if !std::fs::symlink_metadata(&abs).is_ok_and(|md| md.is_dir())
            || super::check_ignore::has_symlink_leading_path(workdir, path)
        {
            continue;
        }
        if gitlink_head(workdir, path).is_some_and(|head| head != e.id) {
            continue;
        }
        if let Err(gix::submodule::status::Error::NotAGitRepository(message)) =
            gix::submodule::status::is_submodule_populated_for_status(repo, path)
        {
            out.push((path.to_owned(), message));
        }
    }
    out
}

/// `diff_populate_gitlink()` (diff.c:4475): the one-line image git gives a gitlink
/// filespec, with `-dirty` glued on whenever any `dirty_submodule` bit is set.
pub(crate) fn subproject_image(id: ObjectId, dirty: bool) -> Vec<u8> {
    let mut v = b"Subproject commit ".to_vec();
    v.extend_from_slice(id.to_hex().to_string().as_bytes());
    if dirty {
        v.extend_from_slice(b"-dirty");
    }
    v.push(b'\n');
    v
}

/// Hand the blob platform git's *invalid filespec*: the side of a pair that does not
/// exist.
///
/// `diff_populate_filespec()` (diff.c:4062) returns immediately for a filespec whose
/// `oid_valid` and `is_stdin` are both clear and whose mode is zero — an absent side
/// never reaches the worktree, whichever side of the pair it is on. The blob platform
/// has no such state: it decides between "read this path off disk" and "resolve this id
/// in the odb" purely by whether a `WorktreeRoots` entry covers the side
/// (`gix-diff/src/blob/pipeline.rs:271`), and a null id only *looks* absent under a root
/// because the file is normally gone.
///
/// Two shapes break that assumption, and both are ordinary deletions to git:
///
/// * something else has taken the name — `rm f && mkdir f` — and the read fails with
///   `Is a directory (os error 21)`, killing the whole diff;
/// * the name is still readable through a *symlinked leading path* — `rm -rf d &&
///   ln -s elsewhere d` with `elsewhere/f` present — and the read silently succeeds,
///   so the deletion renders with a header and no hunk.
///
/// So the root is lifted for the one call. With `roots.by_kind(kind)` `None`, the
/// pipeline's `id.is_null()` arm (`pipeline.rs:399`) reports no data at all, which is
/// exactly the empty filespec. The lift also moves the platform's cache key from the
/// path to the (null) id, so an absent side shares one entry instead of shadowing the
/// worktree entry for that path.
pub(crate) fn set_absent_resource(
    cache: &mut gix::diff::blob::Platform,
    kind: ResourceKind,
    mode: EntryKind,
    rela_path: &BStr,
    objects: &gix::OdbHandle,
    null: ObjectId,
) -> Result<()> {
    let root = match kind {
        ResourceKind::OldOrSource => cache.filter.roots.old_root.take(),
        ResourceKind::NewOrDestination => cache.filter.roots.new_root.take(),
    };
    let res = cache.set_resource(null, mode, rela_path, kind, objects);
    match kind {
        ResourceKind::OldOrSource => cache.filter.roots.old_root = root,
        ResourceKind::NewOrDestination => cache.filter.roots.new_root = root,
    }
    res?;
    Ok(())
}

/// Hand the blob platform a side `reuse_worktree_file()` vouched for: `diff_populate_filespec()`
/// then reads the checked-out file at `rela_path` instead of the blob `id` (diff.c:4505-4560).
///
/// The inverse of [`set_absent_resource`]'s lift: `workdir` is put in as the root of `kind` for
/// the one call, so the pipeline reads the path off disk (`gix-diff/src/blob/pipeline.rs:276`)
/// and keys the entry by that path.
pub(crate) fn set_reused_resource(
    cache: &mut gix::diff::blob::Platform,
    (id, mode): (ObjectId, EntryKind),
    rela_path: &BStr,
    kind: ResourceKind,
    objects: &gix::OdbHandle,
    workdir: &std::path::Path,
) -> std::result::Result<(), gix::diff::blob::platform::set_resource::Error> {
    let slot = match kind {
        ResourceKind::OldOrSource => &mut cache.filter.roots.old_root,
        ResourceKind::NewOrDestination => &mut cache.filter.roots.new_root,
    };
    let root = slot.replace(workdir.to_owned());
    let res = cache.set_resource(id, mode, rela_path, kind, objects);
    match kind {
        ResourceKind::OldOrSource => cache.filter.roots.old_root = root,
        ResourceKind::NewOrDestination => cache.filter.roots.new_root = root,
    }
    res
}
