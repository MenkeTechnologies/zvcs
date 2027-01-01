use crate::{
    config::{cache::util::ApplyLeniencyDefault, tree::Index},
    worktree,
    worktree::IndexPersistedOrInMemory,
};

/// Index access
impl crate::Repository {
    /// Open a new copy of the index file and decode it entirely.
    ///
    /// It will use the `index.threads` configuration key to learn how many threads to use.
    /// Note that it may fail if there is no index.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// # mod doctest { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/doctest.rs")); }
    /// # let repo = doctest::open_repo(doctest::basic_repo_dir()?)?;
    /// let index = repo.open_index()?;
    ///
    /// assert_eq!(index.entries().len(), 1);
    /// # Ok(()) }
    /// ```
    pub fn open_index(&self) -> Result<gix_index::File, worktree::open_index::Error> {
        let thread_limit = self
            .config
            .resolved
            .string(Index::THREADS)
            .map(|value| crate::config::tree::Index::THREADS.try_into_index_threads(value))
            .transpose()
            .with_lenient_default(self.config.lenient_config)?;
        // git's `verify_hdr()` (read-cache.c:1827) leaves after the signature and
        // version checks unless `verify_index_checksum` is set, and the only
        // place that ever sets it is `builtin/fsck.c:959`. So no ordinary read
        // of `.git/index` hashes the file — `git status`, `git ls-files` and
        // `git submodule status` all parse whatever bytes are there and report
        // on what they find.
        //
        // Reading `index.skipHash` here instead made every one of them refuse a
        // file git reads: a repository that declares `extensions.objectFormat =
        // sha256` over a SHA-1 index parses into nonsense on both sides, and
        // stock carries on (exit 0, no output) where this died with `Shared
        // index checksum mismatch`. `index.skipHash` is a *write* setting in git
        // — `do_write_index()` decides whether to put a null trailer down — and
        // has no say over reads.
        //
        // The shared half of a split index is still identified by its checksum:
        // that comparison is `decode::Options::expected_checksum` against the
        // `link` extension's recorded id, which is git's `read_link_extension()`
        // check and is unaffected by this.
        let skip_hash = true;

        // The git directory is what git resolves a split index's `sharedindex.<id>`
        // against (read-cache.c:1893); the index file's own directory is only the
        // fallback (read-cache.c:1901-1902) and is a different place whenever
        // `GIT_INDEX_FILE` points outside `$GIT_DIR`.
        let index = gix_index::File::at_with_git_dir(
            self.index_path(),
            Some(self.git_dir()),
            self.object_hash(),
            skip_hash,
            gix_index::decode::Options {
                thread_limit,
                min_extension_block_in_bytes_for_threading: 0,
                expected_checksum: None,
                alloc_limit_bytes: self.config.alloc_limit_bytes,
            },
        )?;
        let mut index = index;
        self.tweak_untracked_cache(&mut index);
        run_post_read_index_hook(self, &mut index, false);
        self.tweak_split_index(&mut index);

        Ok(index)
    }

    /// Return a shared worktree index which is updated automatically if the in-memory snapshot has become stale as the underlying file
    /// on disk has changed.
    ///
    /// ### Notes
    ///
    /// * This will fail if the file doesn't exist, like in a newly initialized repository. If that is the case, use
    ///   [index_or_empty()](Self::index_or_empty) or [try_index()](Self::try_index) instead.
    ///
    /// The index file is shared across all clones of this repository.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// # mod doctest { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/doctest.rs")); }
    /// # let repo = doctest::open_repo(doctest::basic_repo_dir()?)?;
    /// let index = repo.index()?;
    ///
    /// assert_eq!(index.entries().len(), 1);
    /// # Ok(()) }
    /// ```
    pub fn index(&self) -> Result<worktree::Index, worktree::open_index::Error> {
        self.try_index().and_then(|opt| match opt {
            Some(index) => Ok(index),
            None => Err(worktree::open_index::Error::IndexFile(
                gix_index::file::init::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "Could not find index file at '{index_path}' for opening.",
                        index_path = self.index_path().display()
                    ),
                )),
            )),
        })
    }

    /// Return the shared worktree index if present, or return a new empty one which has an association to the place where the index would be.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// # mod doctest { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/doctest.rs")); }
    /// # let repo = doctest::open_repo(doctest::basic_subrepo_dir("unborn")?)?;
    /// let index = repo.index_or_empty()?;
    ///
    /// assert!(repo.try_index()?.is_none());
    /// assert!(index.entries().is_empty());
    /// # Ok(()) }
    /// ```
    pub fn index_or_empty(&self) -> Result<worktree::Index, worktree::open_index::Error> {
        Ok(self.try_index()?.unwrap_or_else(|| {
            worktree::Index::new(gix_fs::FileSnapshot::new(self.missing_index()))
        }))
    }

    /// Return a shared worktree index which is updated automatically if the in-memory snapshot has become stale as the underlying file
    /// on disk has changed, or `None` if no such file exists.
    ///
    /// The index file is shared across all clones of this repository.
    pub fn try_index(&self) -> Result<Option<worktree::Index>, worktree::open_index::Error> {
        self.index.recent_snapshot(
            || self.index_path().metadata().and_then(|m| m.modified()).ok(),
            || {
                self.open_index().map(Some).or_else(|err| match err {
                    worktree::open_index::Error::IndexFile(gix_index::file::init::Error::Io(err))
                        if err.kind() == std::io::ErrorKind::NotFound =>
                    {
                        Ok(None)
                    }
                    err => Err(err),
                })
            },
        )
    }

    /// Open the persisted worktree index or generate it from the current `HEAD^{tree}` to live in-memory only.
    ///
    /// Use this method to get an index in any repository, even bare ones that don't have one naturally.
    ///
    /// ### Note
    ///
    /// * The locally stored index is not guaranteed to represent `HEAD^{tree}` if this repository is bare - bare repos
    ///   don't naturally have an index and if an index is present it must have been generated by hand.
    /// * This method will fail on unborn repositories as `HEAD` doesn't point to a reference yet, which is needed to resolve
    ///   the revspec. If that is a concern, use [`Self::index_or_load_from_head_or_empty()`] instead.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// # mod doctest { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/doctest.rs")); }
    /// # let repo = doctest::open_repo(doctest::basic_subrepo_dir("non-bare-repo-without-index")?)?;
    /// let index = repo.index_or_load_from_head()?;
    ///
    /// assert!(repo.try_index()?.is_none());
    /// assert_eq!(index.entries().len(), 1);
    /// # Ok(()) }
    /// ```
    pub fn index_or_load_from_head(
        &self,
    ) -> Result<IndexPersistedOrInMemory, crate::repository::index_or_load_from_head::Error> {
        Ok(match self.try_index()? {
            Some(index) => IndexPersistedOrInMemory::Persisted(index),
            None => {
                let tree = self.head_commit()?.tree_id()?;
                IndexPersistedOrInMemory::InMemory(self.index_from_tree(&tree)?)
            }
        })
    }

    /// Open the persisted worktree index or generate it from the current `HEAD^{tree}` to live in-memory only,
    /// or resort to an empty index if `HEAD` is unborn.
    ///
    /// Use this method to get an index in any repository, even bare ones that don't have one naturally, or those
    /// that are in a state where `HEAD` is invalid or points to an unborn reference.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// # mod doctest { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/doctest.rs")); }
    /// # let repo = doctest::open_repo(doctest::basic_subrepo_dir("unborn")?)?;
    /// let index = repo.index_or_load_from_head_or_empty()?;
    ///
    /// assert!(repo.head()?.is_unborn());
    /// assert!(index.entries().is_empty());
    /// # Ok(()) }
    /// ```
    pub fn index_or_load_from_head_or_empty(
        &self,
    ) -> Result<IndexPersistedOrInMemory, crate::repository::index_or_load_from_head_or_empty::Error> {
        Ok(match self.try_index()? {
            Some(index) => IndexPersistedOrInMemory::Persisted(index),
            None => match self.head()?.id() {
                Some(id) => {
                    let head_tree_id = id.object()?.peel_to_commit()?.tree_id()?;
                    IndexPersistedOrInMemory::InMemory(self.index_from_tree(&head_tree_id)?)
                }
                None => IndexPersistedOrInMemory::InMemory(self.missing_index()),
            },
        })
    }

    /// Create new index-file, which would live at the correct location, in memory from the given `tree`.
    ///
    /// Note that this is an expensive operation as it requires recursively traversing the entire tree to unpack it into the index.
    pub fn index_from_tree(&self, tree: &gix_hash::oid) -> Result<gix_index::File, super::index_from_tree::Error> {
        Ok(gix_index::File::from_state(
            gix_index::State::from_tree(tree, self, self.config.protect_options()?).map_err(|err| {
                super::index_from_tree::Error::IndexFromTree {
                    id: tree.into(),
                    source: err,
                }
            })?,
            self.index_path(),
        ))
    }

    /// git's `ensure_full_index()` — `expand_index(istate, NULL)` (sparse-index.c:330-474):
    /// replace every sparse-directory entry of `index` with the entries of the tree it names,
    /// and mark the index expanded, so it is a full index from here on and is written without
    /// the `sdir` extension. An index holding no sparse-directory entry is left as it is,
    /// marker included: git would re-collapse it on write, and this port writes the marker
    /// back instead (`index_racy::convert_to_sparse`).
    ///
    /// Each expanded entry is `add_path_to_index()`'s (sparse-index.c:275-328): the tree's
    /// mode and id at the directory's path, `CE_SKIP_WORKTREE | CE_EXTENDED`, and no stat data.
    /// The advice git gives on expansion and the cache-tree it recomputes afterwards are the
    /// caller's to decide.
    ///
    /// Returns whether any sparse-directory entry was expanded.
    pub fn ensure_full_index(&self, index: &mut gix_index::State) -> Result<bool, super::index_from_tree::Error> {
        use gix_index::entry::{Flags, Mode};
        let sparse: Vec<(crate::bstr::BString, gix_hash::ObjectId)> = index
            .entries()
            .iter()
            .filter(|e| e.mode == Mode::DIR)
            .map(|e| (e.path(index).to_owned(), e.id))
            .collect();
        if sparse.is_empty() {
            return Ok(false);
        }
        index.remove_entries(|_, _, e| e.mode == Mode::DIR);
        for (dir, tree_id) in &sparse {
            // `read_tree_at()`'s result is not looked at (sparse-index.c:438-439): a tree that
            // cannot be read leaves its directory out, and the expansion goes on.
            let Ok(subtree) = self.index_from_tree(tree_id) else {
                continue;
            };
            for e in subtree.entries() {
                let mut path = dir.clone();
                path.extend_from_slice(e.path(&subtree));
                index.dangerously_push_entry(
                    gix_index::entry::Stat::default(),
                    e.id,
                    Flags::SKIP_WORKTREE | Flags::EXTENDED,
                    e.mode,
                    path.as_ref(),
                );
            }
        }
        index.sort_entries();
        index.set_expanded();
        Ok(true)
    }

    /// The index git's `do_read_index()` produces when `.git/index` does not exist: empty,
    /// and — because `read_index_from()` runs `post_read_index_from()` whatever the read found
    /// (read-cache.c:2365-2371) — already tweaked by `core.untrackedCache` and
    /// `core.splitIndex`.
    pub fn missing_index(&self) -> gix_index::File {
        let mut index = gix_index::File::from_state(gix_index::State::new(self.object_hash()), self.index_path());
        self.tweak_untracked_cache(&mut index);
        run_post_read_index_hook(self, &mut index, true);
        self.tweak_split_index(&mut index);
        index
    }

    /// `r->settings.core_untracked_cache` (repo-settings.c:59-63 and :107-118): `Some(true)` for
    /// `UNTRACKED_CACHE_WRITE`, `Some(false)` for `UNTRACKED_CACHE_REMOVE` and `None` for
    /// `UNTRACKED_CACHE_KEEP`.
    ///
    /// `feature.manyFiles` defaults it to write; an explicit `core.untrackedCache` that parses as
    /// a boolean overrides that, and anything else — `keep`, or a value that is no boolean at
    /// all — leaves the default standing.
    pub fn core_untracked_cache(&self) -> Option<bool> {
        let config = self.config_snapshot();
        let many_files = config.boolean("feature.manyFiles").unwrap_or(false);
        config
            .boolean("core.untrackedCache")
            .or_else(|| many_files.then_some(true))
    }

    /// `get_ident_string()` for this repository: the location its untracked cache must name.
    ///
    /// `repo_get_work_tree()` is the real path of the worktree, which is what makes a cache built
    /// through `/tmp` valid when read through `/private/tmp`.
    pub fn untracked_cache_ident(&self) -> crate::bstr::BString {
        let worktree = self
            .workdir()
            .map(|dir| gix_path::realpath(dir).unwrap_or_else(|_| dir.to_owned()));
        gix_index::extension::untracked_cache::ident(worktree.as_deref())
    }

    /// `new_untracked_cache_flags()` (dir.c:2919-2939): `status.showUntrackedFiles=all` builds the
    /// cache for a walk that lists every file, anything else for `normal`'s directory summaries.
    pub fn new_untracked_cache_flags(&self) -> u32 {
        use gix_index::extension::untracked_cache::{DIR_HIDE_EMPTY_DIRECTORIES, DIR_SHOW_OTHER_DIRECTORIES};
        match self.config_snapshot().string("status.showuntrackedfiles") {
            Some(value) if value.as_slice() == b"all" => 0,
            _ => DIR_SHOW_OTHER_DIRECTORIES | DIR_HIDE_EMPTY_DIRECTORIES,
        }
    }

    /// `add_untracked_cache()` (dir.c:2952-2962) for this repository's location.
    pub fn add_untracked_cache(&self, index: &mut gix_index::State) {
        index.add_untracked_cache(self.untracked_cache_ident().as_ref(), || self.new_untracked_cache_flags());
    }

    /// `tweak_untracked_cache()` (read-cache.c:1908-1930), which `post_read_index_from()` runs on
    /// every index git reads.
    fn tweak_untracked_cache(&self, index: &mut gix_index::State) {
        match self.core_untracked_cache() {
            Some(false) => index.remove_untracked_cache(),
            Some(true) => self.add_untracked_cache(index),
            None => {}
        }
    }

    /// The `core.splitIndex=true` half of `tweak_split_index()` (read-cache.c:1946-1960), which
    /// `post_read_index_from()` runs on every index git reads. The `false` half is a decision the
    /// write can make on its own, so it is left to the writer.
    fn tweak_split_index(&self, index: &mut gix_index::State) {
        if self.config_snapshot().boolean("core.splitIndex") == Some(true) {
            index.add_split_index();
        }
    }
}

impl std::ops::Deref for IndexPersistedOrInMemory {
    type Target = gix_index::File;

    fn deref(&self) -> &Self::Target {
        match self {
            IndexPersistedOrInMemory::Persisted(i) => i,
            IndexPersistedOrInMemory::InMemory(i) => i,
        }
    }
}

impl IndexPersistedOrInMemory {
    /// Consume this instance and turn it into an owned index file.
    ///
    /// Note that this will cause the persisted index to be cloned, which would happen whenever the repository has a worktree.
    pub fn into_owned(self) -> gix_index::File {
        match self {
            IndexPersistedOrInMemory::Persisted(i) => gix_index::File::clone(&i),
            IndexPersistedOrInMemory::InMemory(i) => i,
        }
    }
}

/// What the binary built on this crate runs at the end of every index read — git's tail of
/// `do_read_index()` (read-cache.c:2335-2341), which settles the index's sparsity for the
/// running command:
///
/// ```c
/// if (istate->repo->settings.command_requires_full_index)
///         ensure_full_index(istate);
/// else
///         ensure_correct_sparsity(istate);
/// ```
///
/// and, for an index that did not exist, `set_new_index_sparsity()` (read-cache.c:2198-2208).
/// The decision needs the sparse-checkout patterns, the command being run and the ability to
/// write tree objects, none of which this crate has, so the binary registers it here once at
/// start-up. The `bool` is `true` for a state made up because no index file existed.
pub type PostReadIndexHook = fn(&crate::Repository, &mut gix_index::File, bool);

static POST_READ_INDEX_HOOK: std::sync::OnceLock<PostReadIndexHook> = std::sync::OnceLock::new();

/// Register the [`PostReadIndexHook`]. Only the first registration takes effect.
pub fn set_post_read_index_hook(hook: PostReadIndexHook) {
    let _ = POST_READ_INDEX_HOOK.set(hook);
}

fn run_post_read_index_hook(repo: &crate::Repository, index: &mut gix_index::File, fresh: bool) {
    if let Some(hook) = POST_READ_INDEX_HOOK.get() {
        hook(repo, index, fresh);
    }
}
