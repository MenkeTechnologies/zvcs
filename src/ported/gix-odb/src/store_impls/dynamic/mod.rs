//! The standard object store which should fit all needs.
use std::{cell::RefCell, ops::Deref};

use crate::Store;

/// This effectively acts like a handle but exists to be usable from the actual `crate::Handle` implementation which adds caches on top.
/// Each store is quickly cloned and contains thread-local state for shared packs.
pub struct Handle<S>
where
    S: Deref<Target = Store> + Clone,
{
    pub(crate) store: S,
    /// Defines what happens when there is no more indices to load.
    pub refresh: RefreshMode,
    /// The maximum recursion depth for resolving ref-delta base objects, that is objects referring to other objects within
    /// a pack.
    /// Recursive loops are possible only in purposefully crafted packs.
    /// This value doesn't have to be huge as in typical scenarios, these kind of objects are rare and chains supposedly are
    /// even more rare.
    pub max_recursion_depth: usize,

    /// If true, replacements will not be performed even if these are available.
    pub ignore_replacements: bool,

    /// The compression level to use when this handle causes a loose object database to be opened.
    ///
    /// Changing this value does not affect loose object databases that are already open or change the value in other handles.
    pub loose_compression: gix_zlib::Compression,

    pub(crate) token: Option<handle::Mode>,
    snapshot: RefCell<load_index::Snapshot>,
    inflate: RefCell<gix_zlib::Inflate>,
    packed_object_count: RefCell<Option<u64>>,
}

/// Context for [`Store::load_one_index()`].
///
/// It is typically created by [`Handle::index_ctx()`] from handle-local settings and the marker of its current
/// snapshot. [`Store::load_all_indices()`] creates it directly as that operation has no handle.
#[derive(Clone, Copy)]
pub(crate) struct IndexCtx {
    refresh_mode: RefreshMode,
    marker: types::SlotIndexMarker,
    loose_compression: gix_zlib::Compression,
}

/// Decide what happens when all indices are loaded.
#[derive(Default, Clone, Copy)]
pub enum RefreshMode {
    /// Check for new or changed pack indices (and pack data files) when the last known index is loaded.
    /// During runtime we will keep pack indices stable by never reusing them, however, there is the option for
    /// clearing internal caches which is likely to change pack ids and it will trigger unloading of packs as they are missing on disk.
    #[default]
    AfterAllIndicesLoaded,
    /// Use this if you expect a lot of missing objects that shouldn't trigger refreshes even after all packs are loaded.
    /// This comes at the risk of not learning that the packs have changed in the mean time.
    Never,
}

impl RefreshMode {
    /// Set this refresh mode to never refresh.
    pub fn never(&mut self) {
        *self = RefreshMode::Never;
    }
}

/// A hook that obtains the objects named by `ids` from a *promisor remote* and places them in this store,
/// returning `true` if it made progress and the lookup that triggered it should be retried.
///
/// This is how a *partial clone* stays usable: the clone deliberately left objects behind, and any read of
/// one of them has to go back to the remote first. `git` implements the same hook in `promisor-remote.c`,
/// where a missing object makes `oid_object_info_extended()` call `promisor_remote_get_direct()`.
///
/// The hook must not read objects through the store that installed it, as it is called while that store is
/// resolving a lookup.
pub type PromisorFetchFn = Box<dyn Fn(&[gix_hash::ObjectId]) -> bool + Send + Sync>;

thread_local! {
    /// Set while a [`PromisorFetchFn`] runs, so a store consulted *by the fetch itself* reports objects as
    /// missing instead of recursing into another fetch. `git` gets this for free by running its promisor
    /// fetch in a subprocess that has `fetch_if_missing` turned off.
    static PROMISOR_FETCH_IN_PROGRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// git's `fetch_if_missing` global (environment.c), which every command that must
/// *observe* an absence rather than repair it turns off before it reads anything:
/// `rev-list --missing=(allow-any|print|print-info|allow-promisor)`, anything with
/// `--exclude-promisor-objects`, `fsck` and `index-pack`. It is a process-wide
/// variable in git and a process-wide variable here, so a lookup on any thread
/// sees the same answer.
static FETCH_IF_MISSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Turn the promisor hook off (or back on) for this process.
///
/// A command that reports on what the repository holds must not change what it
/// holds while looking; git spells that `fetch_if_missing = 0` and so does this.
pub fn set_fetch_if_missing(enabled: bool) {
    FETCH_IF_MISSING.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Run `f` with the promisor hook off, restoring what it was before: a lookup git makes with
/// `OBJECT_INFO_SKIP_FETCH_OBJECT`, as `odb_has_object()` does without `ODB_HAS_OBJECT_FETCH_PROMISOR`
/// (odb.c).
pub fn without_fetch<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_fetch_if_missing(self.0);
        }
    }
    let _restore = Restore(FETCH_IF_MISSING.swap(false, std::sync::atomic::Ordering::Relaxed));
    f()
}

/// Whether a missing object may still be fetched from a promisor remote.
pub fn fetch_if_missing() -> bool {
    FETCH_IF_MISSING.load(std::sync::atomic::Ordering::Relaxed)
}

/// A callback run every time a store is about to read its directories from disk.
///
/// git prepares an object source lazily, on the first lookup, write or count that
/// reaches it, and that preparation is where per-repository settings are first
/// read: `odb_source_packed_prepare()` opens with `prepare_multi_pack_index_one()`
/// (odb/source-packed.c:832-842, v2.56.0), which starts with
/// `prepare_repo_settings(r)` (midx.c:741-745) — and every read, freshen and
/// count asks the packed source before the loose one (odb/source-files.c:79-107,
/// :151, :201). A store here exists from the moment a repository is opened and
/// loads its directories on the first use instead, so a host that needs git's
/// timing installs this hook and makes its decision there. It runs on every
/// (re)load so the host, not this crate, decides what "first" means; it must be
/// cheap.
static FIRST_USE_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Install the [`FIRST_USE_HOOK`]. Only the first installation takes effect.
pub fn set_first_use_hook(hook: fn()) {
    let _ = FIRST_USE_HOOK.set(hook);
}

/// Run the installed hook, if any.
pub(crate) fn first_use() {
    if let Some(hook) = FIRST_USE_HOOK.get() {
        hook();
    }
}

impl Store {
    /// Install `fetch` as the hook consulted when an object is not present locally, unless one is installed
    /// already, in which case this does nothing.
    ///
    /// Every handle of this store, including ones cloned later, observes the hook.
    pub fn set_promisor(&self, fetch: PromisorFetchFn) {
        let _keep_the_first_hook = self.promisor.set(fetch);
    }

    /// Return `true` if a promisor hook is installed, meaning missing objects may still be obtainable.
    pub fn has_promisor(&self) -> bool {
        self.promisor.get().is_some()
    }

    /// Ask the promisor hook for `ids`, returning `true` if it claims to have placed them in this store.
    ///
    /// Returns `false` without calling out if no hook is installed or if we are already inside one.
    ///
    /// Handles pick the objects up on their next disk refresh; call this ahead of a bulk read to spare
    /// it one round trip per object, which is what `git`'s `check_updates()` does before a checkout.
    pub fn fetch_from_promisor(&self, ids: &[gix_hash::ObjectId]) -> bool {
        let Some(fetch) = self.promisor.get() else {
            return false;
        };
        if ids.is_empty() || PROMISOR_FETCH_IN_PROGRESS.get() || !fetch_if_missing() {
            return false;
        }
        PROMISOR_FETCH_IN_PROGRESS.set(true);
        let _reset = ResetPromisorFlagOnDrop;
        if !fetch(ids) {
            return false;
        }
        // The hook wrote a pack behind the store's back. Fold it into the slot map here, once, so that
        // every handle - including ones cloned afterwards, as the worktree checkout does per thread -
        // starts from an index that already knows about it. Leaving this to each handle's own refresh
        // makes them race, and a handle that loses re-fetches an object that is already on disk.
        self.consolidate_with_disk_state(
            false, /* needs init */
            true,  /* load one new index */
            self.loose_compression,
        )
        .ok();
        true
    }

    /// Spell `p->pack_name` relative to `root`, the working tree git chdir()s to before it reads an
    /// object, as `setup_git_directory()` leaves the object directory `.git/objects` there. The first
    /// call wins; without one a pack is named by its full path.
    pub fn set_pack_name_root(&self, root: std::path::PathBuf) {
        let _keep_the_first_root = self.pack_name_root.set(root);
    }

    /// `p->pack_name` for the pack at `path`.
    pub(crate) fn pack_name(&self, path: &std::path::Path) -> String {
        self.pack_name_root
            .get()
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path)
            .display()
            .to_string()
    }

    /// Whether `mark_bad_packed_object()` gave up on `id` in the pack at `pack`.
    pub(crate) fn is_bad_packed_object(&self, pack: &std::path::Path, id: &gix_hash::oid) -> bool {
        let bad = self.bad_objects.lock();
        !bad.is_empty() && bad.get(pack).is_some_and(|set| set.contains(id))
    }

    /// `mark_bad_packed_object()` (packfile.c:981-984): every later read through this store passes over
    /// `id` in the pack at `pack`.
    pub fn mark_bad_packed_object(&self, pack: &std::path::Path, id: &gix_hash::oid) {
        self.bad_objects
            .lock()
            .entry(pack.to_owned())
            .or_default()
            .insert(id.to_owned());
    }
}

/// Clears [`PROMISOR_FETCH_IN_PROGRESS`] even if the hook unwinds, so one failed fetch doesn't leave every
/// later lookup in this thread convinced it is nested inside a fetch.
struct ResetPromisorFlagOnDrop;

impl Drop for ResetPromisorFlagOnDrop {
    fn drop(&mut self) {
        PROMISOR_FETCH_IN_PROGRESS.set(false);
    }
}

///
pub mod find;

///
pub mod prefix;

mod header;

mod packed_read;
pub use packed_read::{Odb as PackedReadOdb, capture_errors, catch_die, defer_die, die, patch_delta, patch_delta_quiet, verify_unpack_entry};

///
pub mod iter;

///
pub mod write;

///
pub mod init;

pub(crate) mod types;
pub use types::Metrics;

pub(crate) mod handle;

///
pub mod load_index;

///
pub mod verify;

mod load_one;

mod metrics;

mod access;

///
pub mod structure;
