//! merge-ort's regular and directory rename detection (merge-ort.c, git v2.56.0).
//!
//! Each side's renames come from `detect_regular_renames()` (merge-ort.c:3429-3483):
//! the deletions and additions the walk below queued go through
//! `diffcore_rename_extended()` ([`gix_diff::diffcore_rename`]) with that side's
//! `relevant_sources`, `dirs_removed` and the rename limit, and each pair it finds
//! becomes one [`Change::Rewrite`]. A side without a relevant source runs no
//! detection at all (`possible_side_renames()`, merge-ort.c:3243-3248).
//!
//! git decides where a directory went from the *file* renames each side made,
//! not from whether a whole tree object moved: `update_dir_rename_counts()`
//! (diffcore-rename.c:455-572) tallies `old_dir -> new_dir` for every rename
//! out of a directory that side removed, `get_provisional_directory_renames()`
//! (merge-ort.c:2457-2511) keeps the destination with a strict majority, and
//! `collect_renames()` (merge-ort.c:3481-3541) moves every path the *other*
//! side added or renamed into such a directory along with it.
//!
//! Which renames count depends on which paths merge-ort looks at at all, and
//! that is decided while it walks the three trees: `collect_merge_info_callback()`
//! (merge-ort.c:1256-1506) stops at subtrees all three sides agree on, defers
//! subtrees one side left alone (`handle_deferred_entries()`, merge-ort.c:1553-1720),
//! and records which deletions are worth pairing with an addition
//! (`relevant_sources`, `add_pair()` at merge-ort.c:1085-1149). Only the parts of
//! that walk directory renames read are kept here: the per-path masks
//! `path_in_way()` consults, `dirs_removed[]` with its relevance, the
//! relevant sources and the add/delete pairs. The remembered-renames cache
//! (`cached_pairs`, `cached_target_names`) that merge-ort carries from one
//! picked commit to the next is not ported, so every merge here behaves like
//! the first commit of a sequence, where that cache is empty.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bstr::{BStr, BString, ByteSlice, ByteVec};
use gix_diff::{
    diffcore_rename::{DirRenameCount, FileRelevance},
    tree_with_rewrites::Change,
};
use gix_hash::ObjectId;
use gix_object::{FindExt, tree::EntryMode};

use crate::tree::{
    Conflict, ConflictIndexEntry, ConflictMapping, DirectoryRenames, Error, Resolution, ResolutionFailure,
    utils::ChangeList,
};

const MERGE_BASE: usize = 0;
const MERGE_SIDE1: usize = 1;
const MERGE_SIDE2: usize = 2;

/// `enum dir_rename_relevance` (diffcore.h:184-188).
use gix_diff::diffcore_rename::DirRelevance as Relevance;

/// One side's version of a path, `struct name_entry` reduced to what is compared.
#[derive(Clone, Copy, Debug)]
struct NameEntry {
    mode: EntryMode,
    id: ObjectId,
}

/// The fields of `struct merged_info`/`struct conflict_info` that directory
/// renames read or update.
#[derive(Clone, Debug)]
struct PathInfo {
    clean: bool,
    filemask: u8,
    dirmask: u8,
    match_mask: u8,
    df_conflict: bool,
    stages: [Option<NameEntry>; 3],
}

/// `renames->deferred[side]` without the remembered-renames `target_dirs`,
/// which stay empty without the cache.
#[derive(Default)]
struct Deferred {
    trivial_merges_okay: bool,
    possible_trivial_merges: Vec<(BString, u8)>,
}

/// One `add_pair()` (merge-ort.c:1097-1155): a path one side deleted or added, queued
/// for `detect_regular_renames()` in the order `collect_merge_info()` reached it.
pub(super) struct SidePair {
    pub(super) path: BString,
    pub(super) is_add: bool,
    pub(super) mode: EntryMode,
    pub(super) id: ObjectId,
}

/// What `collect_merge_info()` leaves behind for rename detection.
pub(super) struct MergeInfo<'a, Find> {
    objects: &'a Find,
    paths: HashMap<BString, PathInfo>,
    pub(super) dirs_removed: [HashMap<BString, Relevance>; 3],
    /// `relevant_sources[side]`, with why each deleted path is wanted.
    pub(super) relevant_sources: [HashMap<BString, FileRelevance>; 3],
    /// `renames->pairs[side]`.
    pub(super) pairs: [Vec<SidePair>; 3],
    added: [HashSet<BString>; 3],
    deleted: [HashSet<BString>; 3],
    dir_rename_mask: u8,
    deferred: [Deferred; 3],
}

fn same(a: Option<NameEntry>, b: Option<NameEntry>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.mode.kind() == b.mode.kind() && a.id == b.id)
}

fn join(dirname: &BStr, name: &BStr) -> BString {
    let mut out = dirname.to_owned();
    if !out.is_empty() {
        out.push(b'/');
    }
    out.push_str(name);
    out
}

impl<Find: gix_object::FindObjectOrHeader> MergeInfo<'_, Find> {
    fn read_tree(&self, id: Option<ObjectId>) -> Result<Vec<(BString, NameEntry)>, Error> {
        let Some(id) = id else { return Ok(Vec::new()) };
        let mut buf = Vec::new();
        let tree = self.objects.find_tree(&id, &mut buf)?;
        Ok(tree
            .entries
            .iter()
            .map(|e| {
                (
                    e.filename.to_owned(),
                    NameEntry {
                        mode: e.mode,
                        id: e.oid.to_owned(),
                    },
                )
            })
            .collect())
    }

    /// `traverse_trees()` with `collect_merge_info_callback()` as callback, or
    /// `traverse_trees_wrapper()` when `dir_rename_mask` is 2 or 4
    /// (merge-ort.c:996-1036), which reads every entry first so an added file
    /// anywhere in the directory raises the mask to `0x07` for all of them
    /// (merge-ort.c:964-965).
    fn traverse(&mut self, dirname: &BStr, trees: [Option<ObjectId>; 3]) -> Result<(), Error> {
        let mut entries = BTreeMap::<BString, [Option<NameEntry>; 3]>::new();
        for (side, tree) in trees.into_iter().enumerate() {
            for (name, entry) in self.read_tree(tree)? {
                entries.entry(name).or_default()[side] = Some(entry);
            }
        }
        if self.dir_rename_mask == 2 || self.dir_rename_mask == 4 {
            for names in entries.values() {
                let (mask, dirmask) = masks(names);
                let filemask = mask & !dirmask;
                if filemask != 0 && filemask == self.dir_rename_mask {
                    self.dir_rename_mask = 0x07;
                }
            }
        }
        for (name, names) in entries {
            self.callback(dirname, name.as_bstr(), names)?;
        }
        Ok(())
    }

    /// `collect_merge_info_callback()` (merge-ort.c:1256-1506).
    fn callback(&mut self, dirname: &BStr, name: &BStr, names: [Option<NameEntry>; 3]) -> Result<(), Error> {
        let prev_dir_rename_mask = self.dir_rename_mask;
        let (mask, dirmask) = masks(&names);
        let filemask = mask & !dirmask;
        let side1_matches_mbase = same(names[0], names[1]);
        let side2_matches_mbase = same(names[0], names[2]);
        let sides_match = same(names[1], names[2]);
        let df_conflict = filemask != 0 && dirmask != 0;

        let mut match_mask = 0;
        if side1_matches_mbase {
            match_mask = if side2_matches_mbase { 7 } else { 3 };
        } else if side2_matches_mbase {
            match_mask = 5;
        } else if sides_match {
            match_mask = 6;
        }

        let fullpath = join(dirname, name);
        let resolved = (side1_matches_mbase && side2_matches_mbase)
            || (filemask == 0x07 && (sides_match || side1_matches_mbase || side2_matches_mbase));
        if resolved {
            self.paths.insert(
                fullpath,
                PathInfo {
                    clean: true,
                    filemask,
                    dirmask,
                    match_mask: 0,
                    df_conflict: false,
                    stages: names,
                },
            );
            return Ok(());
        }

        self.collect_rename_info(&names, dirname, fullpath.as_bstr(), filemask, dirmask, match_mask);

        let mut info = PathInfo {
            clean: false,
            filemask,
            dirmask,
            match_mask,
            df_conflict,
            stages: names,
        };

        if dirmask == 0 {
            self.paths.insert(fullpath, info);
            return Ok(());
        }

        let mut side = if side1_matches_mbase {
            MERGE_SIDE2
        } else if side2_matches_mbase {
            MERGE_SIDE1
        } else {
            MERGE_BASE
        };
        if filemask == 0 && (dirmask == 2 || dirmask == 4) {
            info.match_mask = 7 - dirmask;
            side = usize::from(dirmask / 2);
        }
        if self.dir_rename_mask != 0x07 && side != MERGE_BASE && self.deferred[side].trivial_merges_okay {
            self.deferred[side]
                .possible_trivial_merges
                .push((fullpath.clone(), self.dir_rename_mask));
            self.paths.insert(fullpath, info);
            self.dir_rename_mask = prev_dir_rename_mask;
            return Ok(());
        }

        info.match_mask &= filemask;
        let trees = tree_ids(&names, dirmask);
        self.paths.insert(fullpath.clone(), info);
        self.traverse(fullpath.as_bstr(), trees)?;
        self.dir_rename_mask = prev_dir_rename_mask;
        Ok(())
    }

    /// `collect_rename_info()` (merge-ort.c:1151-1254) with `add_pair()`
    /// (merge-ort.c:1085-1149) reduced to the pairs and their relevance.
    fn collect_rename_info(
        &mut self,
        names: &[Option<NameEntry>; 3],
        dirname: &BStr,
        fullname: &BStr,
        filemask: u8,
        dirmask: u8,
        match_mask: u8,
    ) {
        if self.dir_rename_mask != 0x07 && (dirmask == 3 || dirmask == 5) {
            self.dir_rename_mask = dirmask & !1;
        }

        if dirmask == 1 || dirmask == 3 || dirmask == 5 {
            let sides = (0x07 - dirmask) / 2;
            let relevance = if self.dir_rename_mask == 0x07 {
                Relevance::ForAncestor
            } else {
                Relevance::NotRelevant
            };
            if sides & 1 != 0 {
                self.dirs_removed[MERGE_SIDE1].insert(fullname.to_owned(), relevance);
            }
            if sides & 2 != 0 {
                self.dirs_removed[MERGE_SIDE2].insert(fullname.to_owned(), relevance);
            }
        }

        if self.dir_rename_mask == 0x07 && (filemask == 2 || filemask == 4) {
            let side = 3 - usize::from(filemask >> 1);
            self.dirs_removed[side].insert(dirname.to_owned(), Relevance::ForSelf);
        }

        if filemask == 0 || filemask == 7 {
            return;
        }
        for side in MERGE_SIDE1..=MERGE_SIDE2 {
            let side_mask = 1u8 << side;
            if filemask & 1 != 0 && filemask & side_mask == 0 {
                let content_relevant = match_mask & filemask == 0;
                let location_relevant = self.dir_rename_mask == 0x07;
                if content_relevant || location_relevant {
                    // content_relevant trumps location_relevant.
                    let relevance = if content_relevant {
                        FileRelevance::Content
                    } else {
                        FileRelevance::Location
                    };
                    self.relevant_sources[side].insert(fullname.to_owned(), relevance);
                }
                self.deleted[side].insert(fullname.to_owned());
                self.add_pair(names, fullname, side, false);
            }
            if filemask & 1 == 0 && filemask & side_mask != 0 {
                self.added[side].insert(fullname.to_owned());
                self.add_pair(names, fullname, side, true);
            }
        }
    }

    /// `handle_deferred_entries()` (merge-ort.c:1553-1720). With no cached
    /// pairs, the loop over `relevant_sources[side]` turns the optimization off
    /// as soon as it sees a single entry.
    fn handle_deferred_entries(&mut self) -> Result<(), Error> {
        for side in MERGE_SIDE1..=MERGE_SIDE2 {
            let optimization_okay = self.relevant_sources[side].is_empty();
            self.deferred[side].trivial_merges_okay = optimization_okay;
            let copy = std::mem::take(&mut self.deferred[side].possible_trivial_merges);
            for (path, dir_rename_mask) in copy {
                if optimization_okay {
                    self.resolve_trivial_directory_merge(path.as_bstr());
                    continue;
                }
                let info = self.paths.get_mut(&path).expect("deferred paths were recorded");
                let trees = tree_ids(&info.stages, info.dirmask);
                info.match_mask &= info.filemask;
                self.dir_rename_mask = dir_rename_mask;
                self.traverse(path.as_bstr(), trees)?;
            }
            for (path, _) in std::mem::take(&mut self.deferred[side].possible_trivial_merges) {
                self.resolve_trivial_directory_merge(path.as_bstr());
            }
        }
        Ok(())
    }

    /// The queueing half of `add_pair()` (merge-ort.c:1150-1154): a deletion carries the
    /// base's entry, an addition the side's. Nothing is cached between merges here, so the
    /// `cached_pairs`/`cached_target_names` early returns never fire.
    fn add_pair(&mut self, names: &[Option<NameEntry>; 3], fullname: &BStr, side: usize, is_add: bool) {
        let entry = names[if is_add { side } else { MERGE_BASE }].expect("the side the pair is about has the file");
        self.pairs[side].push(SidePair {
            path: fullname.to_owned(),
            is_add,
            mode: entry.mode,
            id: entry.id,
        });
    }

    /// `resolve_trivial_directory_merge()` (merge-ort.c:1508-1551).
    fn resolve_trivial_directory_merge(&mut self, path: &BStr) {
        let info = self.paths.get_mut(path).expect("deferred paths were recorded");
        info.dirmask &= !info.match_mask;
        info.filemask &= !info.match_mask;
        info.match_mask = 0;
        info.clean = !info.df_conflict || info.dirmask != 0;
        info.df_conflict = false;
    }
}

fn masks(names: &[Option<NameEntry>; 3]) -> (u8, u8) {
    let (mut mask, mut dirmask) = (0u8, 0u8);
    for (i, entry) in names.iter().enumerate() {
        if let Some(entry) = entry {
            mask |= 1 << i;
            if entry.mode.is_tree() {
                dirmask |= 1 << i;
            }
        }
    }
    (mask, dirmask)
}

/// The tree each side contributes when recursing: `names[i].oid` for the
/// sides that have a directory here. merge-ort reuses the base's descriptor
/// where a side matches it, which reads the same entries.
fn tree_ids(names: &[Option<NameEntry>; 3], dirmask: u8) -> [Option<ObjectId>; 3] {
    let mut trees = [None; 3];
    for (i, tree) in trees.iter_mut().enumerate() {
        if dirmask & (1 << i) != 0 {
            *tree = names[i].map(|e| e.id);
        }
    }
    trees
}

/// `diff_filepair` with the status `resolve_diffpair_statuses()` gives it,
/// restricted to the `'A'` and `'R'` pairs `collect_renames()` looks at.
struct Pair {
    change_idx: usize,
    renamed: bool,
    /// `p->one->path`
    one: BString,
    /// `p->two->path`
    two: BString,
}

/// `struct collision_info` (merge-ort.c:2322-2325).
#[derive(Default)]
struct CollisionInfo {
    source_files: BTreeSet<BString>,
    reported_already: bool,
}

/// `collect_merge_info()` (merge-ort.c:1738-1769) reduced to what rename detection
/// reads: walk the three trees, then `handle_deferred_entries()`.
pub(super) fn collect_merge_info<'a, Find: gix_object::FindObjectOrHeader>(
    objects: &'a Find,
    trees: [&gix_hash::oid; 3],
) -> Result<MergeInfo<'a, Find>, Error> {
    let mut info = MergeInfo {
        objects,
        paths: HashMap::new(),
        dirs_removed: Default::default(),
        relevant_sources: Default::default(),
        pairs: Default::default(),
        added: Default::default(),
        deleted: Default::default(),
        dir_rename_mask: 0,
        deferred: [
            Deferred::default(),
            Deferred {
                trivial_merges_okay: true,
                possible_trivial_merges: Vec::new(),
            },
            Deferred {
                trivial_merges_okay: true,
                possible_trivial_merges: Vec::new(),
            },
        ],
    };
    info.traverse(b"".as_bstr(), trees.map(|t| Some(t.to_owned())))?;
    info.handle_deferred_entries()?;
    Ok(info)
}

/// Run merge-ort's directory rename detection over both sides' changes,
/// moving each change a directory rename carries along to its new location
/// and returning the conflicts and notices it produces, in the order
/// merge-ort's `path_msg()` calls would record them.
///
/// `info` is what [`collect_merge_info()`] found, and `dir_rename_count[side]` the
/// counts `detect_regular_renames()` left for each side. `changes[0]` is ignored;
/// `changes[1]` and `changes[2]` are the changes of `side1_tree` and `side2_tree`
/// against `base_tree`, with the renames it found.
pub(super) fn detect_and_apply<Find: gix_object::FindObjectOrHeader>(
    mut info: MergeInfo<'_, Find>,
    dir_rename_count: [DirRenameCount; 3],
    trees: [&gix_hash::oid; 3],
    changes: [&mut ChangeList; 2],
    directory_renames: DirectoryRenames,
    call_depth: u8,
) -> Result<Vec<Conflict>, Error> {
    let [side1_changes, side2_changes] = changes;
    let changes: [&mut ChangeList; 3] = [&mut Vec::new(), side1_changes, side2_changes];

    let mut pairs: [Vec<Pair>; 3] = Default::default();
    for side in MERGE_SIDE1..=MERGE_SIDE2 {
        // `possible_side_renames()` (merge-ort.c:3233-3238): a side with no
        // relevant source skips diffcore entirely, leaving every pair an add
        // or a delete.
        let detection_runs = !info.relevant_sources[side].is_empty()
            && (!info.added[side].is_empty() || !info.deleted[side].is_empty());
        for (change_idx, tracked) in changes[side].iter().enumerate() {
            let change = &tracked.inner;
            if change.entry_mode().is_tree() {
                continue;
            }
            match change {
                Change::Addition { location, .. } if info.added[side].contains(location) => {
                    pairs[side].push(Pair {
                        change_idx,
                        renamed: false,
                        one: location.clone(),
                        two: location.clone(),
                    });
                }
                Change::Rewrite {
                    source_location,
                    source_id,
                    id,
                    location,
                    copy: false,
                    ..
                } if info.added[side].contains(location) => {
                    let exact = source_id == id;
                    let renamed = detection_runs
                        && info.deleted[side].contains(source_location)
                        && (exact || info.relevant_sources[side].contains_key(source_location));
                    pairs[side].push(Pair {
                        change_idx,
                        renamed,
                        one: if renamed {
                            source_location.clone()
                        } else {
                            location.clone()
                        },
                        two: location.clone(),
                    });
                }
                Change::Addition { .. }
                | Change::Rewrite { .. }
                | Change::Deletion { .. }
                | Change::Modification { .. } => {}
            }
        }
        pairs[side].sort_by(|a, b| a.two.cmp(&b.two));
    }

    let mut out = Vec::new();
    let need_dir_renames = call_depth == 0 && directory_renames != DirectoryRenames::Disabled;
    let mut dir_renames: [BTreeMap<BString, BString>; 3] = Default::default();
    if need_dir_renames {
        for side in MERGE_SIDE1..=MERGE_SIDE2 {
            get_provisional_directory_renames(
                &dir_rename_count[side],
                &mut dir_renames[side],
                trees[0].kind(),
                &mut out,
            );
        }
        handle_directory_level_conflicts(&mut dir_renames);
    }

    let mut collisions = [
        BTreeMap::new(),
        compute_collisions(&dir_renames[MERGE_SIDE2], &pairs[MERGE_SIDE1]),
        compute_collisions(&dir_renames[MERGE_SIDE1], &pairs[MERGE_SIDE2]),
    ];
    // `pair->two->path` after `apply_directory_rename_modifications()`, and the
    // renames whose stages were recorded with the conflict they produced.
    let mut final_two: [Vec<BString>; 3] = [
        Vec::new(),
        pairs[MERGE_SIDE1].iter().map(|p| p.two.clone()).collect(),
        pairs[MERGE_SIDE2].iter().map(|p| p.two.clone()).collect(),
    ];
    let mut moved_renames = Vec::new();
    for side in MERGE_SIDE1..=MERGE_SIDE2 {
        let other_side = 3 - side;
        for (pair_idx, pair) in pairs[side].iter().enumerate() {
            if directory_renames == DirectoryRenames::Disabled && pair.renamed {
                continue;
            }
            let Some(new_path) = check_for_directory_rename(
                &mut info.paths,
                pair,
                side,
                &dir_renames[other_side],
                &dir_renames[side],
                &mut collisions,
                &changes[side][pair.change_idx].inner,
                &mut out,
            ) else {
                continue;
            };
            final_two[side][pair_idx] = new_path.clone();
            apply_directory_rename_modifications(
                &mut info.paths,
                pair,
                side,
                new_path,
                &mut *changes[side],
                directory_renames,
                &mut out,
            );
            if pair.renamed {
                moved_renames.push((out.len() - 1, side, pair_idx));
            }
        }
    }

    // `process_renames()` runs once every pair is where directory renames put
    // it. Two renames of one source to different paths are a
    // rename/rename(1to2) (merge-ort.c:2961-3068), which leaves the base at
    // the old path and carries neither it nor the other side's version to a
    // new one. Renames that ended at the same path are a rename/rename(1to1),
    // which does carry the base (merge-ort.c:2983-2995).
    for (conflict_idx, side, pair_idx) in moved_renames {
        let other_side = 3 - side;
        let pair = &pairs[side][pair_idx];
        let renamed_to_elsewhere = pairs[other_side]
            .iter()
            .enumerate()
            .any(|(other_idx, other)| {
                other.renamed && other.one == pair.one && final_two[other_side][other_idx] != final_two[side][pair_idx]
            });
        if renamed_to_elsewhere {
            let entries = &mut out[conflict_idx].entries;
            entries[MERGE_BASE] = None;
            entries[other_side] = None;
        }
        // A rename of another file by the other side that ended at the same
        // path is a collision, which keeps each side's version there but not
        // the base (merge-ort.c:3160-3185; t6423 10d).
        let collides_with_other_rename = pairs[other_side]
            .iter()
            .enumerate()
            .any(|(other_idx, other)| {
                other.renamed && other.one != pair.one && final_two[other_side][other_idx] == final_two[side][pair_idx]
            });
        if collides_with_other_rename {
            out[conflict_idx].entries[MERGE_BASE] = None;
        }
    }
    Ok(out)
}

/// `detect_regular_renames()` (merge-ort.c:3429-3483) for `side`: run
/// `diffcore_rename_extended()` over the pairs `collect_merge_info()` queued, and turn
/// each deletion and addition it paired into one [`Change::Rewrite`] in `changes`.
///
/// `rename_score` and `rename_limit` are merge-ort's `opt->rename_score` and
/// `opt->rename_limit`. Returns the side's `needed_rename_limit`, zero unless the
/// limit stopped inexact detection, and the `dir_rename_count` diffcore left.
pub(super) fn detect_regular_renames<Find: gix_object::FindObjectOrHeader>(
    info: &mut MergeInfo<'_, Find>,
    side: usize,
    changes: &mut Vec<Change>,
    rename_score: u32,
    rename_limit: i64,
    hash_kind: gix_hash::Kind,
) -> (usize, DirRenameCount) {
    use gix_diff::diffcore_rename::{
        DETECT_RENAME, Extended, FileSpec, ObjectContent, Options, Queue, diffcore_rename_extended,
    };

    let mut dir_rename_count = DirRenameCount::new();
    // `possible_side_renames()` (merge-ort.c:3243-3248).
    if info.pairs[side].is_empty() || info.relevant_sources[side].is_empty() {
        apply_renames(changes, &[]);
        return (0, dir_rename_count);
    }

    let mut q = Queue::default();
    for pair in &info.pairs[side] {
        let spec = FileSpec::new(pair.path.clone(), u32::from(pair.mode.value()), pair.id, true);
        let (one, two) = if pair.is_add {
            (FileSpec::absent(pair.path.clone()), spec)
        } else {
            (spec, FileSpec::absent(pair.path.clone()))
        };
        let (one, two) = (q.add_spec(one), q.add_spec(two));
        q.add_pair(one, two);
    }
    let opts = Options {
        detect_rename: DETECT_RENAME,
        rename_score,
        rename_limit: if rename_limit <= 0 { 7000 } else { rename_limit },
        rename_empty: false,
        hash_kind,
        ..Options::default()
    };
    let mut ext = Extended {
        relevant_sources: &mut info.relevant_sources[side],
        dirs_removed: &mut info.dirs_removed[side],
        dir_rename_count: &mut dir_rename_count,
    };
    let warnings = diffcore_rename_extended(
        &mut q,
        &opts,
        &mut ObjectContent { objects: info.objects },
        Some(&mut ext),
    );

    // `resolve_diffpair_statuses()` (merge-ort.c:3258-3277) calls a pair whose source
    // path differs from its destination path an `'R'`.
    let renames: Vec<(BString, BString)> = q
        .pairs
        .iter()
        .filter(|p| p.renamed_pair && q.specs[p.one].path != q.specs[p.two].path)
        .map(|p| (q.specs[p.one].path.clone(), q.specs[p.two].path.clone()))
        .collect();
    apply_renames(changes, &renames);
    (warnings.needed_rename_limit, dir_rename_count)
}

/// Replace the deletion of each rename's source and the addition of its destination
/// with one [`Change::Rewrite`], keeping the order `gix-diff`'s rename tracker emits:
/// modifications as the tree diff produced them, then the rewrites by destination, then
/// the remaining additions and deletions by location.
///
/// merge-ort has no tree-level changes, but the merge here reads a directory that moved
/// whole as one tree [`Change::Rewrite`] and keeps it out of its lookup trees, the shape
/// `gix-diff`'s tracker gave it: see [`moved_trees()`].
fn apply_renames(changes: &mut Vec<Change>, renames: &[(BString, BString)]) {
    // The file deletions and additions, by path; the tree diff reports a path once per kind.
    let mut deletions = HashMap::new();
    let mut additions = HashMap::new();
    for (idx, change) in changes.iter().enumerate() {
        if change.entry_mode().is_tree() {
            continue;
        }
        match change {
            Change::Deletion { location, .. } => deletions.insert(location.clone(), idx),
            Change::Addition { location, .. } => additions.insert(location.clone(), idx),
            Change::Modification { .. } | Change::Rewrite { .. } => None,
        };
    }
    let mut pairs: Vec<(usize, usize)> = renames
        .iter()
        .filter_map(|(source, destination)| Some((*deletions.get(source)?, *additions.get(destination)?)))
        .collect();
    pairs.extend(moved_trees(changes));

    let mut consumed = vec![false; changes.len()];
    let mut rewrites = Vec::with_capacity(pairs.len());
    for (src_idx, dst_idx) in pairs {
        let (
            Change::Deletion {
                entry_mode: source_entry_mode,
                relation: source_relation,
                id: source_id,
                location: source_location,
            },
            Change::Addition {
                entry_mode,
                relation,
                id,
                location,
            },
        ) = (&changes[src_idx], &changes[dst_idx])
        else {
            unreachable!("only deletions are paired with additions")
        };
        rewrites.push(Change::Rewrite {
            source_location: source_location.clone(),
            source_entry_mode: *source_entry_mode,
            source_relation: *source_relation,
            source_id: *source_id,
            diff: None,
            entry_mode: *entry_mode,
            id: *id,
            location: location.clone(),
            relation: *relation,
            copy: false,
        });
        consumed[src_idx] = true;
        consumed[dst_idx] = true;
    }

    let (mut modifications, mut rest): (Vec<_>, Vec<_>) = std::mem::take(changes)
        .into_iter()
        .zip(consumed)
        .filter_map(|(change, consumed)| (!consumed).then_some(change))
        .partition(|c| matches!(c, Change::Modification { .. }));
    rewrites.sort_by(|a, b| a.location().cmp(b.location()));
    rest.sort_by(|a, b| a.location().cmp(b.location()));
    modifications.extend(rewrites);
    modifications.extend(rest);
    *changes = modifications;
}

/// The deleted and added trees `gix-diff`'s tracker paired: every added tree that starts
/// an addition (`Relation::Parent`) with the first deleted tree of the same id by
/// location, and, when that one starts a deletion too, every tree beneath the two at the
/// same place (`match_pairs_of_kind()` with `is_parent`, then
/// `emit_child_renames_matching_identity()`, rewrites/tracker.rs). Returns
/// `(deletion, addition)` indices into `changes`.
fn moved_trees(changes: &[Change]) -> Vec<(usize, usize)> {
    use gix_diff::tree::visit::Relation;

    let trees = |deletion: bool| {
        let mut out: Vec<usize> = (0..changes.len())
            .filter(|&idx| {
                changes[idx].entry_mode().is_tree()
                    && matches!(
                        (&changes[idx], deletion),
                        (Change::Deletion { .. }, true) | (Change::Addition { .. }, false)
                    )
            })
            .collect();
        out.sort_by(|&a, &b| {
            (changes[a].entry_mode_and_id().1, changes[a].location()).cmp(&(changes[b].entry_mode_and_id().1, changes[b].location()))
        });
        out
    };
    let (deleted, added) = (trees(true), trees(false));
    let relation = |idx: usize| changes[idx].relation();
    let below = |idx: usize, parent: &BStr| {
        changes[idx]
            .location()
            .strip_prefix(parent.as_bytes())
            .and_then(|rest| rest.strip_prefix(b"/"))
            .map(<[u8]>::as_bstr)
    };

    let mut used = vec![false; changes.len()];
    let mut pairs = Vec::new();
    for &dst in added.iter().filter(|&&idx| matches!(relation(idx), Some(Relation::Parent(_)))) {
        if used[dst] {
            continue;
        }
        let Some(&src) = deleted
            .iter()
            .find(|&&src| !used[src] && changes[src].entry_mode_and_id().1 == changes[dst].entry_mode_and_id().1)
        else {
            continue;
        };
        used[src] = true;
        used[dst] = true;
        pairs.push((src, dst));

        let (Some(Relation::Parent(src_id)), Some(Relation::Parent(dst_id))) = (relation(src), relation(dst)) else {
            continue;
        };
        let (src_dir, dst_dir) = (changes[src].location(), changes[dst].location());
        for &child_dst in &added {
            if used[child_dst] || relation(child_dst) != Some(Relation::ChildOfParent(dst_id)) {
                continue;
            }
            let Some(rel) = below(child_dst, dst_dir) else { continue };
            let child_src = deleted.iter().copied().find(|&child_src| {
                !used[child_src]
                    && relation(child_src) == Some(Relation::ChildOfParent(src_id))
                    && below(child_src, src_dir) == Some(rel)
            });
            if let Some(child_src) = child_src {
                used[child_src] = true;
                used[child_dst] = true;
                pairs.push((child_src, child_dst));
            }
        }
    }
    pairs
}

/// `get_provisional_directory_renames()` (merge-ort.c:2457-2511).
fn get_provisional_directory_renames(
    dir_rename_count: &BTreeMap<BString, BTreeMap<BString, usize>>,
    dir_renames: &mut BTreeMap<BString, BString>,
    hash_kind: gix_hash::Kind,
    out: &mut Vec<Conflict>,
) {
    for (source_dir, counts) in dir_rename_count {
        let (mut max, mut bad_max) = (0, 0);
        let mut best = None;
        for (target_dir, &count) in counts {
            if count == max {
                bad_max = max;
            } else if count > max {
                max = count;
                best = Some(target_dir);
            }
        }
        if max == 0 {
            continue;
        }
        if bad_max == max {
            out.push(directory_conflict(
                Err(ResolutionFailure::DirectoryRenameSplit {
                    source_dir: source_dir.clone(),
                }),
                source_dir.as_bstr(),
                hash_kind,
            ));
        } else {
            dir_renames.insert(source_dir.clone(), best.expect("max > 0").clone());
        }
    }
}

/// `handle_directory_level_conflicts()` (merge-ort.c:2513-2533): a directory
/// both sides renamed is renamed by neither as far as the other side's paths go.
fn handle_directory_level_conflicts(dir_renames: &mut [BTreeMap<BString, BString>; 3]) {
    let duplicated: Vec<BString> = dir_renames[MERGE_SIDE1]
        .keys()
        .filter(|dir| dir_renames[MERGE_SIDE2].contains_key(*dir))
        .cloned()
        .collect();
    for dir in duplicated {
        dir_renames[MERGE_SIDE1].remove(&dir);
        dir_renames[MERGE_SIDE2].remove(&dir);
    }
}

/// `check_dir_renamed()` (merge-ort.c:2535-2550).
fn check_dir_renamed<'a>(path: &BStr, dir_renames: &'a BTreeMap<BString, BString>) -> Option<(&'a BString, &'a BString)> {
    let mut temp = path;
    while let Some(end) = temp.rfind_byte(b'/') {
        temp = temp[..end].as_bstr();
        if let Some(entry) = dir_renames.get_key_value(temp) {
            return Some(entry);
        }
    }
    None
}

/// `apply_dir_rename()` (merge-ort.c:2334-2360).
fn apply_dir_rename((old_dir, new_dir): (&BString, &BString), old_path: &BStr) -> BString {
    let mut oldlen = old_dir.len();
    if new_dir.is_empty() {
        oldlen += 1;
    }
    let mut new_path = new_dir.clone();
    new_path.push_str(&old_path[oldlen..]);
    new_path
}

/// `compute_collisions()` (merge-ort.c:2552-2603).
fn compute_collisions(dir_renames: &BTreeMap<BString, BString>, pairs: &[Pair]) -> BTreeMap<BString, CollisionInfo> {
    let mut collisions = BTreeMap::<BString, CollisionInfo>::new();
    if dir_renames.is_empty() {
        return collisions;
    }
    for pair in pairs {
        let Some(rename_info) = check_dir_renamed(pair.two.as_bstr(), dir_renames) else {
            continue;
        };
        let new_path = apply_dir_rename(rename_info, pair.two.as_bstr());
        collisions.entry(new_path).or_default().source_files.insert(pair.two.clone());
    }
    collisions
}

/// `path_in_way()` (merge-ort.c:2362-2376).
fn path_in_way(paths: &HashMap<BString, PathInfo>, path: &BStr, side_mask: u8, pair: &Pair) -> bool {
    let Some(mi) = paths.get(path) else {
        return false;
    };
    // The last clause is for testcases 12[npq] of t6423.
    mi.clean
        || side_mask & (mi.filemask | mi.dirmask) != 0
        || (mi.filemask & 0x01 != 0 && pair.one.as_bstr() != path)
}

/// `check_for_directory_rename()` (merge-ort.c:2626-2692) together with
/// `handle_path_level_conflicts()` (merge-ort.c:2378-2455).
#[expect(clippy::too_many_arguments)]
fn check_for_directory_rename(
    paths: &mut HashMap<BString, PathInfo>,
    pair: &Pair,
    side_index: usize,
    dir_renames: &BTreeMap<BString, BString>,
    dir_rename_exclusions: &BTreeMap<BString, BString>,
    collisions: &mut [BTreeMap<BString, CollisionInfo>; 3],
    change: &Change,
    out: &mut Vec<Conflict>,
) -> Option<BString> {
    let path = pair.two.as_bstr();
    let other_side = 3 - side_index;
    if dir_renames.is_empty() {
        return None;
    }
    if collisions[other_side].contains_key(path) {
        return None;
    }
    let rename_info = check_dir_renamed(path, dir_renames)?;

    let (old_dir, new_dir) = rename_info;
    if dir_rename_exclusions.contains_key(new_dir) {
        out.push(Conflict::with_resolution(
            Resolution::DirectoryRenameSkippedDueToRerename {
                old_dir: old_dir.clone(),
                path: path.to_owned(),
                new_dir: new_dir.clone(),
            },
            (change, change, ConflictMapping::Original, ConflictMapping::Original),
            [None, None, None],
        ));
        return None;
    }

    // handle_path_level_conflicts()
    let new_path = apply_dir_rename(rename_info, path);
    let c_info = collisions[side_index]
        .get_mut(&new_path)
        .expect("BUG: compute_collisions() recorded every renamed path");
    let failure = if c_info.reported_already {
        return None;
    } else if path_in_way(paths, new_path.as_bstr(), 1 << side_index, pair) {
        c_info.reported_already = true;
        ResolutionFailure::DirectoryRenameFileInWay {
            new_path: new_path.clone(),
            source_files: c_info.source_files.iter().cloned().collect(),
        }
    } else if c_info.source_files.len() > 1 {
        c_info.reported_already = true;
        ResolutionFailure::DirectoryRenameCollision {
            new_path: new_path.clone(),
            source_files: c_info.source_files.iter().cloned().collect(),
        }
    } else {
        return Some(new_path);
    };
    out.push(Conflict::without_resolution(
        failure,
        (change, change, ConflictMapping::Original, ConflictMapping::Original),
        [None, None, None],
    ));
    None
}

/// `apply_directory_rename_modifications()` (merge-ort.c:2694-2901): record the
/// move in `paths` so later `path_in_way()` checks see it, move the change
/// itself, and report it.
fn apply_directory_rename_modifications(
    paths: &mut HashMap<BString, PathInfo>,
    pair: &Pair,
    side: usize,
    new_path: BString,
    changes: &mut ChangeList,
    directory_renames: DirectoryRenames,
    out: &mut Vec<Conflict>,
) {
    let old_path = pair.two.as_bstr();
    let mut ci = paths.get(old_path).cloned().expect("BUG: every pair has a path entry");

    // Parent directories missing from `paths`, outermost first.
    let mut dirs_to_insert = Vec::new();
    let mut cur_path = new_path.as_bstr();
    while let Some(last_slash) = cur_path.rfind_byte(b'/') {
        let parent_name = cur_path[..last_slash].as_bstr();
        if paths.contains_key(parent_name) {
            break;
        }
        dirs_to_insert.push(parent_name.to_owned());
        cur_path = parent_name;
    }
    for dir in dirs_to_insert.into_iter().rev() {
        paths.insert(
            dir,
            PathInfo {
                clean: false,
                filemask: 0,
                dirmask: ci.filemask,
                match_mask: 0,
                df_conflict: false,
                stages: [None; 3],
            },
        );
    }

    // A directory still at the old path keeps its entry there, and the file moves
    // on in a copy whose side-1 stage is cleared, whichever side the file is on:
    // `new_ci->stages[1].mode = 0; oidcpy(&new_ci->stages[1].oid, null_oid())`
    // (merge-ort.c:2792-2797). A file side 1 added where the base had a directory
    // therefore arrives with mode 0 and the null id; that is its stage, and
    // `write_tree()` writes `"%o"` of it, a `0` entry (merge-ort.c:3857-3860).
    // A side-1 rename meeting the same state trips process_entry()'s
    // `is_null == (filemask == match_mask)` assertion (merge-ort.c:4213-4214) and
    // stock aborts with nothing to follow, so only additions are cleared.
    let clears_side1_stage = ci.dirmask != 0 && side == MERGE_SIDE1;
    if ci.dirmask == 0 {
        paths.remove(old_path);
    } else {
        let dir_ci = paths.get_mut(old_path).expect("present");
        dir_ci.filemask = 0;
        dir_ci.clean = true;
        ci.dirmask = 0;
        ci.stages[MERGE_SIDE1] = None;
    }
    if clears_side1_stage {
        if let Change::Addition { entry_mode, id, .. } = &mut changes[pair.change_idx].inner {
            *entry_mode = EntryMode::from_bytes(b"0 ").expect("a single octal digit is a mode");
            *id = id.kind().null();
        }
    }
    match paths.get_mut(&new_path) {
        None => {
            paths.insert(new_path.clone(), ci.clone());
        }
        Some(new_ci) => {
            new_ci.filemask |= ci.filemask;
            if new_ci.dirmask != 0 {
                new_ci.df_conflict = true;
            }
        }
    }

    let (mode, id) = changes[pair.change_idx].inner.entry_mode_and_id();
    let (mode, id) = (mode, id.to_owned());
    // The notice names git's pair status, so a rewrite diffcore would not have
    // paired is reported as the addition git saw.
    let original = if pair.renamed {
        changes[pair.change_idx].inner.clone()
    } else {
        Change::Addition {
            location: pair.two.clone(),
            relation: None,
            entry_mode: mode,
            id,
        }
    };
    let mut entries: [Option<ConflictIndexEntry>; 3] = [None, None, None];
    entries[side] = Some(ConflictIndexEntry {
        mode,
        id,
        path_hint: None,
    });
    if pair.renamed {
        // A rename carries the base and the other side's version of its source
        // along to the destination (`process_renames()`, merge-ort.c:3192-3211),
        // and with `path_conflict` set they stay there as stages.
        // `detect_and_apply()` takes them back for a rename/rename(1to2).
        let as_entry = |e: NameEntry| ConflictIndexEntry {
            mode: e.mode,
            id: e.id,
            path_hint: None,
        };
        let file_stage = |info: &PathInfo, stage: usize| info.stages[stage].filter(|e| !e.mode.is_tree());
        if let Some(source) = paths.get(pair.one.as_bstr()) {
            entries[MERGE_BASE] = file_stage(source, MERGE_BASE).map(as_entry);
            entries[3 - side] = file_stage(source, 3 - side).map(as_entry);
        }
        // When the other side already has a version at the new path, that is
        // the stage: two renames of one source meeting there are a
        // rename/rename(1to1), and `process_renames()` only adds the base to
        // the entry both landed on (merge-ort.c:2983-2995; t6423 13c, where
        // A's x/d -> y/d meets B's x/d -> z/d moved to y/d).
        if let Some(existing) = paths.get(new_path.as_bstr()).and_then(|dest| file_stage(dest, 3 - side)) {
            entries[3 - side] = Some(as_entry(existing));
        }
    }

    let conflict = if directory_renames == DirectoryRenames::Applied {
        Conflict::with_resolution(
            Resolution::SourceLocationAffectedByRename {
                final_location: new_path.clone(),
            },
            (&original, &original, ConflictMapping::Original, ConflictMapping::Original),
            [None, None, None],
        )
    } else {
        Conflict::without_resolution(
            ResolutionFailure::DirectoryRenameSuggested {
                final_location: new_path.clone(),
            },
            (&original, &original, ConflictMapping::Original, ConflictMapping::Original),
            entries,
        )
    };
    out.push(conflict);

    let tracked = &mut changes[pair.change_idx];
    match &mut tracked.inner {
        // "Directory renames can result in rename-to-self" (merge-ort.c:2931-2942):
        // `process_renames()` skips a pair whose old and new path are the same
        // entry, so `process_entry()` finds the base and this side's version
        // at one path, which is a modification of it and no rename at all.
        Change::Rewrite {
            source_location,
            source_entry_mode,
            source_id,
            entry_mode,
            id,
            location,
            ..
        } if pair.renamed && *source_location == new_path => {
            tracked.location_before_directory_rename = Some(location.clone());
            tracked.inner = Change::Modification {
                location: new_path,
                previous_entry_mode: *source_entry_mode,
                previous_id: *source_id,
                entry_mode: *entry_mode,
                id: *id,
            };
        }
        Change::Addition { location, .. } | Change::Rewrite { location, .. } => {
            tracked.location_before_directory_rename = Some(std::mem::replace(location, new_path));
        }
        Change::Deletion { .. } | Change::Modification { .. } => unreachable!("only 'A' and 'R' pairs are moved"),
    }
}

/// A conflict about a directory rather than a single change: the directory is
/// carried as the location of a tree deletion on both sides so that consumers
/// reading `ours`/`theirs` find the path the conflict is about.
fn directory_conflict(
    resolution: Result<Resolution, ResolutionFailure>,
    dir: &BStr,
    hash_kind: gix_hash::Kind,
) -> Conflict {
    let change = Change::Deletion {
        location: dir.to_owned(),
        relation: None,
        entry_mode: gix_object::tree::EntryKind::Tree.into(),
        id: hash_kind.null(),
    };
    match resolution {
        Ok(resolution) => Conflict::with_resolution(
            resolution,
            (&change, &change, ConflictMapping::Original, ConflictMapping::Original),
            [None, None, None],
        ),
        Err(failure) => Conflict::without_resolution(
            failure,
            (&change, &change, ConflictMapping::Original, ConflictMapping::Original),
            [None, None, None],
        ),
    }
}
