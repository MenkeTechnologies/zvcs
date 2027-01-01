//! ## Feature Flags
#![cfg_attr(
    all(doc, feature = "document-features"),
    doc = ::document_features::document_features!()
)]
#![cfg_attr(all(doc, feature = "document-features"), feature(doc_cfg))]
#![deny(unsafe_code, missing_docs)]

use std::{ops::Range, path::PathBuf};

use bstr::{BStr, ByteSlice};
use filetime::FileTime;
/// `gix_hash` is made available as it's part of the public API in various places.
pub use gix_hash as hash;
/// A re-export to allow calling [`State::from_tree()`].
pub use gix_validate as validate;

///
pub mod file;

///
pub mod extension;

///
pub mod entry;

mod access;

///
pub mod init;

///
pub mod decode;

///
pub mod verify;

///
pub mod write;

/// What a *split* index remembers about its shared half.
pub mod split_index;
pub use split_index::SplitIndex;

/// A sparse index held expanded in memory while git would hold it collapsed.
pub mod sparse_index;
pub use sparse_index::VirtualSparseDir;

pub mod fs;

/// All known versions of a git index file.
#[derive(PartialEq, Eq, Debug, Hash, Ord, PartialOrd, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Version {
    /// Supports entries and various extensions.
    V2 = 2,
    /// Adds support for additional flags for each entry, called extended entries.
    V3 = 3,
    /// Supports deltified entry paths.
    V4 = 4,
}

/// An entry in the index, identifying a non-tree item on disk.
#[derive(Clone, Eq, PartialEq)]
pub struct Entry {
    /// The filesystem stat information for the file on disk.
    pub stat: entry::Stat,
    /// The object id for this entry's ODB representation (assuming it's up-to-date with it).
    pub id: gix_hash::ObjectId,
    /// Additional flags for use in algorithms and for efficiently storing stage information.
    pub flags: entry::Flags,
    /// The kind of item this entry represents - it's not all blobs in the index anymore.
    pub mode: entry::Mode,
    /// The range to lookup in the path backing to obtain the entry path relative to the repository.
    /// This costs additional memory but is probably worth it given that paths can stay in one big allocation.
    path: Range<usize>,
}

/// An index file whose state was read from a file on disk.
#[derive(Clone)]
pub struct File {
    /// The state containing the actual index data.
    pub(crate) state: State,
    /// The path from which the index was read or to which it is supposed to be written.
    pub(crate) path: PathBuf,
    /// The checksum of all bytes prior to the checksum itself.
    pub(crate) checksum: Option<gix_hash::ObjectId>,
}

/// The type to use and store paths to all entries.
pub type PathStorage = Vec<u8>;
/// The type to use and store paths to all entries, as reference
pub type PathStorageRef = [u8];

struct DirEntry<'a> {
    /// The first entry in the directory
    entry: &'a Entry,
    /// One past the last byte of the directory in the path-backing
    dir_end: usize,
}

impl DirEntry<'_> {
    fn path<'a>(&self, state: &'a State) -> &'a BStr {
        let range = self.entry.path.start..self.dir_end;
        state.path_backing[range].as_bstr()
    }
}

/// A backing store for accelerating lookups of entries in a case-sensitive and case-insensitive manner.
pub struct AccelerateLookup<'a> {
    /// The entries themselves, hashed by their full icase path.
    /// Icase-clashes are handled in order of occurrence and are all available for iteration.
    icase_entries: hashbrown::HashTable<&'a Entry>,
    /// Each hash in this table corresponds to a directory containing one or more entries.
    icase_dirs: hashbrown::HashTable<DirEntry<'a>>,
}

/// An in-memory cache of a fully parsed git index file.
///
/// As opposed to a snapshot, it's meant to be altered and eventually be written back to disk or converted into a tree.
/// We treat index and its state synonymous.
///
/// # Path Format
///
/// All entry paths stored by [`State`], and all path-like arguments used to access entries, are repository-relative byte
/// strings with `/` as separator. They are not platform-native filesystem paths, must not be absolute, and must not use
/// separators like `\`; convert worktree or absolute paths to this representation before lookup or insertion.
///
/// # A note on safety
///
/// An index (i.e. [`State`]) created by hand is not guaranteed to have valid entry paths as they are entirely controlled
/// by the caller, without applying any level of validation.
///
/// This means that before using these paths to recreate files on disk, *they must be validated*.
///
/// It's notable that it's possible to manufacture tree objects which contain names like `.git/hooks/pre-commit`
/// which then will look like `.git/hooks/pre-commit` in the index, which doesn't care that the name came from a single
/// tree instead of from trees named `.git`, `hooks` and a blob named `pre-commit`. The effect is still the same - an invalid
/// path is presented in the index and its consumer must validate each path component before usage.
///
/// It's recommended to do that using `gix_worktree::Stack` which has it built-in if it's created `for_checkout()`. Alternatively
/// one can validate component names with `gix_validate::path::component()`.
#[derive(Clone)]
pub struct State {
    /// The kind of object hash used when storing the underlying file.
    ///
    /// Empty states for example won't have a single object id, so deduction of the hash used isn't always possible.
    object_hash: gix_hash::Kind,
    /// The time at which the state was created, indicating its freshness compared to other files on disk.
    ///
    /// Note that on platforms that only have a precisions of a second for this time, we will treat all entries with the
    /// same timestamp as this as potentially changed, checking more thoroughly if a change actually happened.
    timestamp: FileTime,
    version: Version,
    /// git's `istate->version == 0`: this state was built from scratch and has never
    /// named a version of its own.
    ///
    /// `do_write_index()` opens with
    ///
    /// ```c
    /// if (!istate->version)
    ///         istate->version = get_index_format_default(the_repository);
    /// ```
    ///
    /// (read-cache.c:2865-2866), so a state that came off disk writes back in the version
    /// it was read in and only a from-scratch one consults `index.version` /
    /// `GIT_INDEX_VERSION`. `Version` has no zero, so the distinction is carried here;
    /// [`version()`](State::version()) keeps answering the placeholder the rest of the
    /// crate needs, and [`version_is_unset()`](State::version_is_unset()) is what a writer
    /// with access to a repository's configuration tests before imposing a version.
    version_unset: bool,
    entries: Vec<Entry>,
    /// A memory area keeping all index paths, in full length, independently of the index version.
    ///
    /// Ranges into this storage are referred to by parts of `entries`.
    path_backing: PathStorage,
    /// True if one entry in the index has a special marker mode
    is_sparse: bool,
    /// The sparse-directory entries this state was read with and holds expanded only because
    /// this crate's users need a full index; see [`sparse_index`].
    virtual_sparse_dirs: Vec<sparse_index::VirtualSparseDir>,

    // Extensions
    end_of_index_at_decode_time: bool,
    offset_table_at_decode_time: bool,
    /// `index.threads` as the next write should see it, or `None` to write no `IEOT` at all.
    ///
    /// `do_write_index()` reads `index.threads` and `index.recordOffsetTable` from the
    /// repository itself (read-cache.c:2874-2877); this crate has no repository to read, so the
    /// decision is carried here instead. See
    /// [`State::set_offset_table_threads()`](State::set_offset_table_threads()).
    offset_table_threads: Option<u32>,
    tree: Option<extension::Tree>,
    link: Option<extension::Link>,
    /// Whether the file this state was decoded from carried a `link` extension,
    /// i.e. was a split index. `link` itself is dissolved into the entries at
    /// decode time, so this is the only thing left saying it was ever there.
    link_at_decode_time: bool,
    /// git's `SPLIT_INDEX_ORDERED` bit of `istate->cache_changed`: set by `add_split_index()` on an
    /// index that was not split (split-index.c:452-458) and by a write that found too many entries
    /// outside the shared half (read-cache.c:3362-3363). Nothing clears `cache_changed`, so every
    /// later write of the state makes another shared index, and an `unpack_trees()` over it
    /// carries the bit to its result (unpack-trees.c:1953-1955).
    split_index_ordered: bool,
    /// git's `istate->split_index` after `merge_base_index()`: the shared half this
    /// state stands on, kept so the state can be written back as a split index.
    ///
    /// `link` above is the *serialised* extension and is `None` on a state that was
    /// read from a split index, because reading dissolves it; this is the live
    /// relationship, and it is what [`File::write_locked()`](crate::File::write_locked())
    /// tests exactly as `write_locked_index()` tests `istate->split_index`
    /// (read-cache.c:3331).
    split_index: Option<SplitIndex>,
    resolve_undo: Option<extension::resolve_undo::Paths>,
    untracked: Option<extension::UntrackedCache>,
    /// The `(path, stage)` pairs the entries held when `untracked` was last brought up to
    /// date with them — see [`State::invalidate_untracked_for_changed_entries()`].
    untracked_index_names: Option<extension::untracked_cache::IndexNames>,
    /// git's `UNTRACKED_CHANGED` bit of `cache_changed`; see [`State::untracked_changed()`].
    untracked_changed: bool,
    fs_monitor: Option<extension::FsMonitor>,
    /// git's `istate->fsmonitor_last_update`: the token the next write puts in the `FSMN`
    /// extension, `None` to write none. A decoded `FSMN` is not carried into it, because
    /// `post_read_index_from()` runs `tweak_fsmonitor()` (read-cache.c:1967), which with
    /// fsmonitor disabled — the only mode this crate has — is `remove_fsmonitor()`
    /// (fsmonitor.c:818-821); see [`State::add_fsmonitor()`].
    fsmonitor_last_update: Option<bstr::BString>,
}

mod impls {
    use std::fmt::{Debug, Formatter};

    use crate::{Entry, PathStorageRef, State, entry::Stage};

    impl Entry {
        pub(crate) fn fmt_debug(&self, f: &mut Formatter, path_backing: Option<&PathStorageRef>) -> std::fmt::Result {
            if f.alternate() {
                write!(
                    f,
                    "{} {}{:?} mtime: {:?} {} ",
                    match self.flags.stage() {
                        Stage::Unconflicted => "       ",
                        Stage::Base => "BASE   ",
                        Stage::Ours => "OURS   ",
                        Stage::Theirs => "THEIRS ",
                    },
                    if self.flags.is_empty() {
                        "".to_string()
                    } else {
                        format!("{:?} ", self.flags)
                    },
                    self.mode,
                    self.stat.mtime,
                    self.id,
                )?;
                return match path_backing {
                    Some(path_backing) => write!(f, "{}", self.path_in(path_backing)),
                    None => write!(f, "{:?}", self.path),
                };
            }

            let mut entry = f.debug_struct("Entry");
            entry
                .field("stat", &self.stat)
                .field("id", &self.id)
                .field("flags", &self.flags)
                .field("mode", &self.mode);
            match path_backing {
                Some(path_backing) => entry.field("path", &self.path_in(path_backing)),
                None => entry.field("path", &self.path),
            }
            .finish()
        }
    }

    impl Debug for Entry {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            self.fmt_debug(f, None)
        }
    }

    impl Debug for State {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            for entry in &self.entries {
                writeln!(
                    f,
                    "{} {}{:?} {} {}",
                    match entry.flags.stage() {
                        Stage::Unconflicted => "       ",
                        Stage::Base => "BASE   ",
                        Stage::Ours => "OURS   ",
                        Stage::Theirs => "THEIRS ",
                    },
                    if entry.flags.is_empty() {
                        "".to_string()
                    } else {
                        format!("{:?} ", entry.flags)
                    },
                    entry.mode,
                    entry.id,
                    entry.path(self)
                )?;
            }
            Ok(())
        }
    }
}

pub(crate) mod util {
    #[inline]
    pub fn var_int(data: &[u8]) -> Option<(u64, &[u8])> {
        let (num, consumed) = gix_features::decode::leb64_from_read(data).ok()?;
        let data = &data[consumed..];
        (num, data).into()
    }

    #[inline]
    pub fn read_u32(data: &[u8]) -> Option<(u32, &[u8])> {
        data.split_at_checked(4)
            .map(|(num, data)| (u32::from_be_bytes(num.try_into().unwrap()), data))
    }

    #[inline]
    pub fn read_u64(data: &[u8]) -> Option<(u64, &[u8])> {
        data.split_at_checked(8)
            .map(|(num, data)| (u64::from_be_bytes(num.try_into().unwrap()), data))
    }

    #[inline]
    pub fn from_be_u32(b: &[u8]) -> u32 {
        u32::from_be_bytes(b.try_into().unwrap())
    }

    #[inline]
    pub fn split_at_byte_exclusive(data: &[u8], byte: u8) -> Option<(&[u8], &[u8])> {
        if data.len() < 2 {
            return None;
        }
        data.iter().enumerate().find_map(|(idx, b)| {
            (*b == byte).then(|| {
                if idx == 0 {
                    (&[] as &[u8], &data[1..])
                } else {
                    let (a, b) = data.split_at(idx);
                    (a, &b[1..])
                }
            })
        })
    }
}
