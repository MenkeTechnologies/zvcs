use std::{borrow::Cow, convert::Infallible};

use bstr::ByteSlice;
use gix_diff::{tree::recorder::Location, tree_with_rewrites::Change};
use gix_hash::ObjectId;
use gix_object::{
    FindExt, tree,
    tree::{EntryKind, EntryMode},
};

use crate::tree::{
    Conflict, ConflictIndexEntry, ConflictIndexEntryPathHint, ConflictMapping,
    ConflictMapping::{Original, Swapped},
    ContentMerge, Error, Options, Outcome, Resolution, ResolutionFailure, ResolveWith,
    utils::{
        ChangeList, PossibleConflict, TrackedChange, TreeNodes, apply_change, canon_mode, perform_blob_merge,
        to_components, track, unique_path_in_tree,
    },
};

/// Perform a merge between `our_tree` and `their_tree`, using `base_tree` as merge-base.
/// Note that `base_tree` can be an empty tree to indicate 'no common ancestor between the two sides'.
///
/// * `labels` are relevant for text-merges and will be shown in conflicts.
/// * `objects` provides access to trees when diffing them.
/// * `write_blob_to_odb(content) -> Result<ObjectId, E>` writes newly merged content into the odb to obtain an id
///   that will be used in merged trees.
/// * `diff_state` is state used for diffing trees.
/// * `diff_resource_cache` is used for similarity checks.
/// * `blob_merge` is a pre-configured platform to merge any content.
///     - Note that it shouldn't be allowed to read from the worktree, given that this is a tree-merge.
/// * `options` are used to affect how the merge is performed.
///
/// ### Unbiased (Ours x Theirs == Theirs x Ours)
///
/// The algorithm is implemented so that the result is the same no matter how the sides are ordered.
///
/// ### Differences to Merge-ORT
///
/// Merge-ORT (Git) defines the desired outcomes where are merely mimicked here. The algorithms are different, and it's
/// clear that Merge-ORT is significantly more elaborate and general.
///
/// It also writes out trees once it's done with them in a form of reduction process, here an editor is used
/// to keep only the changes, to be written by the caller who receives it as part of the result.
/// This may use more memory in the worst case scenario, but in average *shouldn't* perform much worse due to the
/// natural sparsity of the editor.
///
/// Renames are found the way merge-ort finds them, by `diffcore_rename_extended()` over the paths
/// each side deleted and added, culled to the sources the merge needs and bounded by
/// [`rename_limit`](Options::rename_limit); copies are never looked for.
///
/// Finally, our algorithm will consider reasonable solutions to merge-conflicts as conflicts that are resolved, leaving
/// only content with conflict markers as unresolved ones.
///
/// ### Performance
///
/// Note that `objects` *should* have an object cache to greatly accelerate tree-retrieval.
#[expect(clippy::too_many_arguments)]
pub fn tree<'objects, E>(
    base_tree: &gix_hash::oid,
    our_tree: &gix_hash::oid,
    their_tree: &gix_hash::oid,
    mut labels: crate::blob::builtin_driver::text::Labels<'_>,
    objects: &'objects impl gix_object::FindObjectOrHeader,
    mut write_blob_to_odb: impl FnMut(&[u8]) -> Result<ObjectId, E>,
    diff_state: &mut gix_diff::tree::State,
    diff_resource_cache: &mut gix_diff::blob::Platform,
    blob_merge: &mut crate::blob::Platform,
    options: Options,
) -> Result<Outcome<'objects>, Error>
where
    E: Into<Box<dyn std::error::Error + Send + Sync + 'static>>,
{
    let ours_needs_diff = base_tree != our_tree;
    let theirs_needs_diff = base_tree != their_tree;
    let _span = gix_trace::coarse!("gix_merge::tree", ?base_tree, ?our_tree, ?their_tree, ?labels);
    let (mut base_buf, mut side_buf) = (Vec::new(), Vec::new());
    let ancestor_tree = objects.find_tree(base_tree, &mut base_buf)?;
    let mut editor = tree::Editor::new(ancestor_tree.to_owned(), objects, base_tree.kind());
    let ancestor_tree = gix_object::TreeRefIter::from_bytes(&base_buf, base_tree.kind());
    let tree_conflicts = options.tree_conflicts;

    let side_tree_ids = [base_tree, our_tree, their_tree];
    // `clear_or_reinit_internal_opts()` discards the attribute index at the start of every merge,
    // virtual merge bases included (merge-ort.c:708), so each one reads its own `.gitattributes`;
    // the root frame attr.c built from the first of them is kept (`options.renormalize_attr_root`).
    crate::tree::renormalize::install_attr_index(blob_merge, objects, side_tree_ids, options.renormalize_attr_root)?;
    // merge-ort compares each side with the base without renames
    // (`collect_merge_info()`, merge-ort.c:1738-1769) and pairs the deletions with the
    // additions afterwards, in `detect_regular_renames()` (merge-ort.c:3429-3483).
    let mut side_changes: [Vec<Change>; 2] = Default::default();
    let [our_raw, their_raw] = &mut side_changes;
    for (needs_diff, side_tree, changes) in [(ours_needs_diff, our_tree, our_raw), (theirs_needs_diff, their_tree, their_raw)] {
        if !needs_diff {
            continue;
        }
        let side_tree = objects.find_tree_iter(side_tree, &mut side_buf)?;
        gix_diff::tree_with_rewrites(
            ancestor_tree,
            side_tree,
            diff_resource_cache,
            diff_state,
            objects,
            |change| -> Result<_, Infallible> {
                changes.push(change.into_owned());
                Ok(std::ops::ControlFlow::Continue(()))
            },
            gix_diff::tree_with_rewrites::Options {
                location: Some(Location::Path),
                rewrites: None,
            },
        )?;
    }

    // merge-ort follows directory renames before it looks at a single path
    // (`detect_and_process_renames()`, merge-ort.c:3543-3639), so the changes a
    // directory rename carries along are moved before either side's lookup tree
    // is built. `call_depth` is what `marker_size_multiplier` counts: both grow
    // by one per virtual merge base.
    let mut needed_rename_limit = 0;
    let mut our_changes = Vec::new();
    let mut their_changes = Vec::new();
    let directory_rename_conflicts = if let Some(rewrites) = options.rewrites {
        let mut info = crate::tree::dir_renames::collect_merge_info(objects, side_tree_ids)?;
        let mut dir_rename_count: [_; 3] = Default::default();
        let [our_raw, their_raw] = &mut side_changes;
        for (side, changes) in [(1, our_raw), (2, their_raw)] {
            let (needed, counts) = crate::tree::dir_renames::detect_regular_renames(
                &mut info,
                side,
                changes,
                rename_score(&rewrites),
                options.rename_limit,
                base_tree.kind(),
            );
            // `renames->needed_limit` keeps the larger of the two sides (merge-ort.c:3472-3473).
            needed_rename_limit = needed_rename_limit.max(needed);
            dir_rename_count[side] = counts;
        }
        let [ours, theirs] = side_changes;
        ours.into_iter().for_each(|change| track(change, &mut our_changes));
        theirs.into_iter().for_each(|change| track(change, &mut their_changes));
        crate::tree::dir_renames::detect_and_apply(
            info,
            dir_rename_count,
            side_tree_ids,
            [&mut our_changes, &mut their_changes],
            options.directory_renames,
            options.marker_size_multiplier,
        )?
    } else {
        let [ours, theirs] = side_changes;
        ours.into_iter().for_each(|change| track(change, &mut our_changes));
        theirs.into_iter().for_each(|change| track(change, &mut their_changes));
        Vec::new()
    };

    // A directory that moved whole is not a change merge-ort knows about: it sees the
    // file renames inside it, which are tracked as leaves. Keeping the tree-mode rewrite
    // in the lookup tree would mark its directories as changed nodes even after
    // relocated paths were placed beneath them.
    let is_directory_rewrite =
        |change: &Change| matches!(change, Change::Rewrite { .. }) && change.entry_mode().is_tree();
    let mut our_tree = TreeNodes::new();
    for (idx, change) in our_changes.iter().enumerate() {
        if !is_directory_rewrite(&change.inner) {
            our_tree.track_change(&change.inner, idx);
        }
    }
    let mut their_tree = TreeNodes::new();
    for (idx, change) in their_changes.iter().enumerate() {
        if !is_directory_rewrite(&change.inner) {
            their_tree.track_change(&change.inner, idx);
        }
    }

    let mut conflicts = Vec::new();
    let mut failed_on_first_conflict = false;
    let mut should_fail_on_conflict = |mut conflict: Conflict| -> bool {
        if tree_conflicts.is_some() {
            if let Err(failure) = conflict.resolution {
                conflict.resolution = Ok(Resolution::Forced(failure));
            }
        }
        if let Some(how) = options.fail_on_conflict {
            if conflict.resolution.is_err() || conflict.is_unresolved(how) {
                failed_on_first_conflict = true;
            }
        }
        conflicts.push(conflict);
        failed_on_first_conflict
    };
    let mut stopped_on_directory_rename_conflict = false;
    for conflict in directory_rename_conflicts {
        if should_fail_on_conflict(conflict) {
            stopped_on_directory_rename_conflict = true;
            break;
        }
    }

    let ((mut our_changes, mut our_tree), (mut their_changes, mut their_tree)) =
        ((&mut our_changes, &mut our_tree), (&mut their_changes, &mut their_tree));
    let mut outer_side = Original;
    if their_changes.is_empty() {
        ((our_changes, our_tree), (their_changes, their_tree)) = ((their_changes, their_tree), (our_changes, our_tree));
        (labels.current, labels.other) = (labels.other, labels.current);
        outer_side = outer_side.swapped();
    }

    #[derive(Debug)]
    enum MatchKind {
        /// A tree is supposed to be superseded by something else.
        EraseTree,
        /// A leaf node is superseded by a tree
        EraseLeaf,
    }

    'outer: while !stopped_on_directory_rename_conflict && their_changes.iter().rev().any(|c| !c.was_written) {
        let mut segment_start = 0;
        let mut last_seen_len = their_changes.len();

        while segment_start != last_seen_len {
            for theirs_idx in segment_start..last_seen_len {
                // `their` can be a tree, and it could be used to efficiently prune child-changes as these
                // trees are always rewrites with parent ids (of course we validate), so child-changes could be handled
                // quickly. However, for now the benefit of having these trees is to have them as part of the match-tree
                // on *our* side so that it's clear that we passed a renamed directory (by identity).
                let TrackedChange {
                    inner: theirs,
                    was_written,
                    needs_tree_insertion,
                    ..
                } = &their_changes[theirs_idx];
                if theirs.entry_mode().is_tree() || *was_written {
                    continue;
                }

                if needs_tree_insertion.is_some() {
                    their_tree.insert(theirs, theirs_idx);
                }

                // A directory *our* side added or deleted is no file in the way of a path
                // beneath it. Its node only turns into a leaf when every change inside it was
                // moved elsewhere by a directory rename, or was resolved away at its old path.
                let is_added_directory = |idx: usize| {
                    let change = &our_changes[idx].inner;
                    matches!(change, Change::Addition { .. } | Change::Deletion { .. }) && change.entry_mode().is_tree()
                };
                // Passing a directory *our* side renamed wholesale is not a conflict of
                // its own either: merge-ort only moves a change along a directory rename it
                // derived from file renames (merge-ort.c:3481-3541), and
                // `dir_renames::detect_and_apply()` has already moved every change it
                // follows. A change still under the old name stays there.
                // A file *our* side added where *their* side put a directory is a
                // file/directory conflict at the file's path, found from there: the file
                // meets their added tree and is moved aside (merge-ort.c:4123-4181). A path
                // of theirs beneath the file is no conflict of its own (t6423 5d, `y/d/e`
                // against the added file `y/d`), and was content-merged into the file.
                // The same holds for a file *our* side renamed there: the rename's
                // destination is re-emitted as an addition once the rename is processed, and
                // that addition meets their directory (t6423 7e with `B A`, A's `y/d/g`
                // against B's `x/d -> z/d` moved to `y/d`).
                let is_added_file = |idx: usize| {
                    let change = &our_changes[idx].inner;
                    matches!(change, Change::Addition { .. } | Change::Rewrite { .. }) && !change.entry_mode().is_tree()
                };
                // A directory of *ours* holding nothing but deletions and rename sources
                // merges to nothing, and a non-directory of theirs takes its place
                // without a conflict (merge-ort.c:4090-4110). merge-ort looks at the
                // directory after every path below it; asking the lookup tree what will
                // be left keeps the answer from depending on which side is walked first
                // (t6423 12m with `merge.directoryRenames=false`, `A B`).
                let directory_merges_to_nothing = |ours: &PossibleConflict| {
                    matches!(ours, PossibleConflict::TreeToNonTree { change_idx: None })
                        && !matches!(theirs, Change::Rewrite { .. })
                        && our_tree.nothing_remains_beneath(theirs.location().as_bstr(), our_changes)
                };
                match our_tree.check_conflict(theirs.source_location()).filter(|ours| {
                    !matches!(ours, PossibleConflict::PassedRewrittenDirectory { .. })
                        && !directory_merges_to_nothing(ours)
                        && !matches!(
                            ours,
                            PossibleConflict::NonTreeToTree { change_idx: Some(idx) }
                                if is_added_directory(*idx) || is_added_file(*idx)
                        )
                        && ours
                            .change_idx()
                            .zip(needs_tree_insertion.flatten())
                            .is_none_or(|(ours_idx, ignore_idx)| ours_idx != ignore_idx)
                        && our_tree.is_not_same_change_in_possible_conflict(theirs, ours, our_changes)
                }) {
                    None => {
                        // Two renames of different files to one path are looked up by their
                        // sources and never meet. `process_renames()` records each side's
                        // version at the shared destination as a collision
                        // (merge-ort.c:3160-3185), without the base, and `process_entry()`
                        // content-merges the two there as an add/add (merge-ort.c:4290-4323).
                        // Directory renames produce these (t6423 7b, 10d, 11f).
                        let colliding_rename = match theirs {
                            Change::Rewrite {
                                source_location: their_source,
                                location,
                                entry_mode,
                                ..
                            } if entry_mode.is_blob_or_symlink() => match our_tree.check_conflict(location.as_bstr()) {
                                Some(PossibleConflict::Match { change_idx }) => {
                                    let ours = &our_changes[change_idx];
                                    let collides = !ours.was_written
                                        && matches!(
                                            &ours.inner,
                                            Change::Rewrite { source_location: our_source, location: our_location, entry_mode: our_mode, .. }
                                                if our_location == location && our_source != their_source && our_mode.is_blob_or_symlink()
                                        );
                                    collides.then_some(change_idx)
                                }
                                _ => None,
                            },
                            _ => None,
                        };
                        let merged_mode = colliding_rename.and_then(|ours_idx| {
                            merge_modes(our_changes[ours_idx].inner.entry_mode(), theirs.entry_mode())
                        });
                        match (colliding_rename, merged_mode) {
                            (Some(ours_idx), Some(merged_mode)) => {
                                use crate::tree::utils::to_components_bstring_ref as toc;
                                let ours = &our_changes[ours_idx].inner;
                                let location = theirs.location().to_owned();
                                let (our_mode, our_id) = ours.entry_mode_and_id();
                                let (their_mode, their_id) = theirs.entry_mode_and_id();
                                let (our_id, their_id) = (our_id.to_owned(), their_id.to_owned());
                                let (merged_blob_id, resolution) = perform_blob_merge(
                                    labels,
                                    objects,
                                    blob_merge,
                                    &mut diff_state.buf1,
                                    &mut write_blob_to_odb,
                                    (our_changes[ours_idx].label_location(), our_id, our_mode),
                                    (their_changes[theirs_idx].label_location(), their_id, their_mode),
                                    (&location, their_id.kind().null(), merged_mode),
                                    (0, outer_side),
                                    &options,
                                )?;
                                editor.remove(toc(&ours.source_location().to_owned()))?;
                                editor.remove(toc(&theirs.source_location().to_owned()))?;
                                editor.upsert(toc(&location), merged_mode.kind(), merged_blob_id)?;
                                let conflict = Conflict::with_resolution(
                                    Resolution::OursModifiedTheirsModifiedThenBlobContentMerge {
                                        merged_blob: ContentMerge {
                                            resolution,
                                            merged_blob_id,
                                        },
                                    },
                                    (ours, theirs, Original, outer_side),
                                    [None, index_entry(&our_mode, &our_id), index_entry(&their_mode, &their_id)],
                                );
                                our_changes[ours_idx].was_written = true;
                                their_changes[theirs_idx].was_written = true;
                                if should_fail_on_conflict(conflict) {
                                    break 'outer;
                                }
                            }
                            _ => {
                                apply_change(&mut editor, theirs, None)?;
                                their_changes[theirs_idx].was_written = true;
                            }
                        }
                    }
                    Some(candidate) => {
                        use crate::tree::utils::to_components_bstring_ref as toc;

                        let (ours_idx, match_kind) = match candidate {
                            PossibleConflict::PassedRewrittenDirectory { .. } => {
                                unreachable!("filtered out above")
                            }
                            PossibleConflict::TreeToNonTree { change_idx: Some(idx) }
                                if matches!(
                                    our_changes[idx].inner,
                                    Change::Deletion { .. } | Change::Addition { .. } | Change::Rewrite { .. }
                                ) =>
                            {
                                (Some(idx), Some(MatchKind::EraseTree))
                            }
                            PossibleConflict::NonTreeToTree { change_idx } => (change_idx, Some(MatchKind::EraseLeaf)),
                            PossibleConflict::Match { change_idx: ours_idx } => (Some(ours_idx), None),
                            _ => (None, None),
                        };

                        let Some(ours_idx) = ours_idx else {
                            let ours = match candidate {
                                PossibleConflict::TreeToNonTree { change_idx, .. }
                                | PossibleConflict::NonTreeToTree { change_idx, .. } => change_idx,
                                PossibleConflict::Match { change_idx }
                                | PossibleConflict::PassedRewrittenDirectory { change_idx } => Some(change_idx),
                            }
                            .map(|idx| &mut our_changes[idx]);

                            if let Some(ours) = ours {
                                gix_trace::debug!(
                                    "Turning a case we could probably handle into a conflict for now. theirs: {theirs:#?} ours: {ours:#?} kind: {match_kind:?}"
                                );
                                let conflict = Conflict::unknown((&ours.inner, theirs, Original, outer_side));
                                if let Some(ResolveWith::Ours) = tree_conflicts {
                                    apply_our_resolution(&ours.inner, theirs, outer_side, &mut editor)?;
                                    *match outer_side {
                                        Original => &mut ours.was_written,
                                        Swapped => &mut their_changes[theirs_idx].was_written,
                                    } = true;
                                }
                                if should_fail_on_conflict(conflict) {
                                    break 'outer;
                                }
                            } else if matches!(candidate, PossibleConflict::TreeToNonTree { .. }) {
                                let (mode, id) = theirs.entry_mode_and_id();
                                let location = theirs.location();
                                let renamed_location = unique_path_in_tree(
                                    location.as_bstr(),
                                    &editor,
                                    their_tree,
                                    labels.other.unwrap_or_default(),
                                )?;
                                match tree_conflicts {
                                    None => {
                                        editor.upsert_mode(toc(&renamed_location), canon_mode(mode), id.to_owned())?;
                                    }
                                    Some(ResolveWith::Ours) => {
                                        if outer_side.is_swapped() {
                                            editor.upsert_mode(to_components(location), canon_mode(mode), id.to_owned())?;
                                        }
                                    }
                                    Some(ResolveWith::Ancestor) => {
                                        // we found no matching node of 'ours', so nothing to apply here.
                                    }
                                }

                                let conflict = Conflict::without_resolution(
                                    ResolutionFailure::OursDirectoryTheirsNonDirectoryTheirsRenamed {
                                        renamed_unique_path_of_theirs: renamed_location,
                                    },
                                    (theirs, theirs, Original, outer_side),
                                    [
                                        None,
                                        None,
                                        index_entry_at_path(
                                            &canon_mode(mode),
                                            &id.to_owned(),
                                            ConflictIndexEntryPathHint::RenamedOrTheirs,
                                        ),
                                    ],
                                );
                                their_changes[theirs_idx].was_written = true;
                                if should_fail_on_conflict(conflict) {
                                    break 'outer;
                                }
                            } else if matches!(candidate, PossibleConflict::NonTreeToTree { .. }) {
                                // We are writing on top of what was a file, a conflict we probably already saw and dealt with.
                                // The change is applied as a whole: a rename still leaves its source
                                // (t6423 3b, where `z/b -> y/b` passed the emptied `z` of the other side).
                                apply_change(&mut editor, theirs, None)?;
                                their_changes[theirs_idx].was_written = true;
                            } else {
                                gix_trace::debug!(
                                    "Couldn't figure out how to handle {match_kind:?} theirs: {theirs:#?} candidate: {candidate:#?}"
                                );
                            }
                            continue;
                        };

                        let ours = &our_changes[ours_idx].inner;
                        match (ours, theirs) {
                            (
                                Change::Modification {
                                    previous_id,
                                    previous_entry_mode,
                                    id: our_id,
                                    location: our_location,
                                    entry_mode: our_mode,
                                    ..
                                },
                                Change::Rewrite {
                                    source_id: their_source_id,
                                    id: their_id,
                                    location: their_location,
                                    entry_mode: their_mode,
                                    source_location,
                                    ..
                                },
                            )
                            | (
                                Change::Rewrite {
                                    source_id: their_source_id,
                                    id: their_id,
                                    location: their_location,
                                    entry_mode: their_mode,
                                    source_location,
                                    ..
                                },
                                Change::Modification {
                                    previous_id,
                                    previous_entry_mode,
                                    id: our_id,
                                    location: our_location,
                                    entry_mode: our_mode,
                                    ..
                                },
                            ) => {
                                let side = if matches!(ours, Change::Modification { .. }) {
                                    Original
                                } else {
                                    Swapped
                                };
                                if let Some(merged_mode) = merge_modes(*our_mode, *their_mode) {
                                    debug_assert_eq!(
                                        previous_id, their_source_id,
                                        "both refer to the same base, so should always match"
                                    );
                                    let renamed_without_change = their_source_id == their_id;
                                    let (merged_blob_id, resolution) = if renamed_without_change {
                                        (*our_id, None)
                                    } else {
                                        // The rename's label is the path its side gave it, even when a
                                        // directory rename moved it since (`pathnames[side]`,
                                        // merge-ort.c:2826-2845).
                                        let their_location = match side {
                                            Original => their_changes[theirs_idx].label_location(),
                                            Swapped => our_changes[ours_idx].label_location(),
                                        };
                                        let (our_location, our_id, our_mode, their_location, their_id, their_mode) =
                                            match side {
                                                Original => (
                                                    our_location,
                                                    our_id,
                                                    our_mode,
                                                    their_location,
                                                    their_id,
                                                    their_mode,
                                                ),
                                                Swapped => (
                                                    their_location,
                                                    their_id,
                                                    their_mode,
                                                    our_location,
                                                    our_id,
                                                    our_mode,
                                                ),
                                            };
                                        let (merged_blob_id, resolution) = perform_blob_merge(
                                            labels,
                                            objects,
                                            blob_merge,
                                            &mut diff_state.buf1,
                                            &mut write_blob_to_odb,
                                            (our_location, *our_id, *our_mode),
                                            (their_location, *their_id, *their_mode),
                                            (source_location, *previous_id, *previous_entry_mode),
                                            (0, outer_side),
                                            &options,
                                        )?;
                                        (merged_blob_id, Some(resolution))
                                    };

                                    editor.remove(toc(our_location))?;
                                    pick_our_tree(side, our_tree, their_tree)
                                        .remove_existing_leaf(our_location.as_bstr());
                                    // The merged result is re-emitted below as an addition at the
                                    // rename's destination, which stands for that path from now on. The
                                    // rename's own leaf there would otherwise pair a path the modifying
                                    // side added beneath it with the rename for a content merge (t6423 11c,
                                    // `y/c/d` against `x/c -> y/c`), where merge-ort sees a file/directory
                                    // conflict at `y/c` (merge-ort.c:4123-4181).
                                    pick_our_tree(side, their_tree, our_tree).remove_leaf(their_location.as_bstr());
                                    let final_location = None;
                                    let new_change = Change::Addition {
                                        location: their_location.to_owned(),
                                        relation: None,
                                        entry_mode: merged_mode,
                                        id: merged_blob_id,
                                    };
                                    if should_fail_on_conflict(Conflict::with_resolution(
                                        Resolution::OursModifiedTheirsRenamedAndChangedThenRename {
                                            merged_mode: (merged_mode != *their_mode).then_some(merged_mode),
                                            merged_blob: resolution.map(|resolution| ContentMerge {
                                                resolution,
                                                merged_blob_id,
                                            }),
                                            final_location,
                                        },
                                        (ours, theirs, side, outer_side),
                                        [
                                            index_entry(previous_entry_mode, previous_id),
                                            index_entry(our_mode, our_id),
                                            index_entry(their_mode, their_id),
                                        ],
                                    )) {
                                        break 'outer;
                                    }

                                    // The other side gets the addition, not our side.
                                    push_deferred(
                                        (new_change, None),
                                        pick_our_changes_mut(side, their_changes, our_changes),
                                    );
                                } else {
                                    match tree_conflicts {
                                        None => {
                                            // keep both states - 'our_location' is the previous location as well.
                                            editor.upsert(toc(our_location), our_mode.kind(), *our_id)?;
                                            editor.upsert(toc(their_location), their_mode.kind(), *their_id)?;
                                        }
                                        Some(ResolveWith::Ours) => {
                                            editor.remove(toc(source_location))?;
                                            if side.to_global(outer_side).is_swapped() {
                                                editor.upsert(toc(their_location), their_mode.kind(), *their_id)?;
                                            } else {
                                                editor.upsert(toc(our_location), our_mode.kind(), *our_id)?;
                                            }
                                        }
                                        Some(ResolveWith::Ancestor) => {}
                                    }

                                    if should_fail_on_conflict(Conflict::without_resolution(
                                        ResolutionFailure::OursModifiedTheirsRenamedTypeMismatch,
                                        (ours, theirs, side, outer_side),
                                        [
                                            index_entry_at_path(
                                                previous_entry_mode,
                                                previous_id,
                                                ConflictIndexEntryPathHint::RenamedOrTheirs,
                                            ),
                                            None,
                                            index_entry_at_path(
                                                their_mode,
                                                their_id,
                                                ConflictIndexEntryPathHint::RenamedOrTheirs,
                                            ),
                                        ],
                                    )) {
                                        break 'outer;
                                    }
                                }
                            }
                            (
                                Change::Modification {
                                    location,
                                    previous_id,
                                    previous_entry_mode,
                                    entry_mode: our_mode,
                                    id: our_id,
                                    ..
                                },
                                Change::Modification {
                                    entry_mode: their_mode,
                                    id: their_id,
                                    ..
                                },
                            ) if !involves_submodule(our_mode, their_mode)
                                && merge_modes(*our_mode, *their_mode).is_some()
                                && our_id != their_id =>
                            {
                                let (merged_blob_id, resolution) = perform_blob_merge(
                                    labels,
                                    objects,
                                    blob_merge,
                                    &mut diff_state.buf1,
                                    &mut write_blob_to_odb,
                                    (location, *our_id, *our_mode),
                                    (location, *their_id, *their_mode),
                                    (location, *previous_id, *previous_entry_mode),
                                    (0, outer_side),
                                    &options,
                                )?;

                                let merged_mode = merge_modes_prev(*our_mode, *their_mode, *previous_entry_mode)
                                    .expect("BUG: merge_modes() reports a valid mode, this one should do too");

                                editor.upsert(toc(location), merged_mode.kind(), merged_blob_id)?;
                                if should_fail_on_conflict(Conflict::with_resolution(
                                    Resolution::OursModifiedTheirsModifiedThenBlobContentMerge {
                                        merged_blob: ContentMerge {
                                            resolution,
                                            merged_blob_id,
                                        },
                                    },
                                    (ours, theirs, Original, outer_side),
                                    [
                                        index_entry(previous_entry_mode, previous_id),
                                        index_entry(our_mode, our_id),
                                        index_entry(their_mode, their_id),
                                    ],
                                )) {
                                    break 'outer;
                                }
                            }
                            // Both sides changed the path the base had into a *different*
                            // non-directory type — a regular file on one side, a symlink on the
                            // other. `merge-ort.c:4127-4237` keeps neither at the shared name by
                            // content merge; it moves one side to `<path>~<that side's branch>` and
                            // leaves the other at `<path>`. `rename_a`/`rename_b` there pick the
                            // side by `S_ISREG` alone, so the regular file is what moves, and the
                            // base stage stays with whichever side still has the base's type
                            // (`filemask` drops to 2 or 4 for the side whose `S_IFMT` changed).
                            // Without this arm the pair fell through to `_unknown`, which stacks all
                            // three stages on the one path and leaves the base blob in the tree.
                            (
                                Change::Modification {
                                    location,
                                    previous_id,
                                    previous_entry_mode,
                                    entry_mode: our_mode,
                                    id: our_id,
                                    ..
                                },
                                Change::Modification {
                                    entry_mode: their_mode,
                                    id: their_id,
                                    ..
                                },
                            ) if our_mode.is_blob_or_symlink()
                                && their_mode.is_blob_or_symlink()
                                && merge_modes(*our_mode, *their_mode).is_none() =>
                            {
                                let our_side_moves = is_regular_file(our_mode);
                                // `logical_side` names the side that *stays*, matching how the
                                // add/add type clash below picks its tree and change list.
                                let (logical_side, label_of_side_to_be_moved) = if our_side_moves {
                                    (Swapped, labels.current.unwrap_or_default())
                                } else {
                                    (Original, labels.other.unwrap_or_default())
                                };
                                let (kept_mode, kept_id, moved_mode, moved_id) = if our_side_moves {
                                    (*their_mode, *their_id, *our_mode, *our_id)
                                } else {
                                    (*our_mode, *our_id, *their_mode, *their_id)
                                };
                                let tree_with_rename = pick_our_tree(logical_side, their_tree, our_tree);
                                let renamed_location = unique_path_in_tree(
                                    location.as_bstr(),
                                    &editor,
                                    tree_with_rename,
                                    label_of_side_to_be_moved,
                                )?;

                                // Stage 1 follows the side whose `S_IFMT` still matches the base's;
                                // if the base was a third type it is dropped from both entries.
                                let base_hint = if same_file_type(previous_entry_mode, &kept_mode) {
                                    Some(ConflictIndexEntryPathHint::Current)
                                } else if same_file_type(previous_entry_mode, &moved_mode) {
                                    Some(ConflictIndexEntryPathHint::RenamedOrTheirs)
                                } else {
                                    None
                                };
                                // `Conflict::entries()` un-swaps slots 1 and 2 for a `Swapped` map,
                                // so they are stored in logical order here: the side that keeps the
                                // path first, the side that moves second.
                                let mut conflict = Conflict::without_resolution(
                                    ResolutionFailure::OursAddedTheirsAddedTypeMismatch {
                                        their_unique_location: renamed_location.clone(),
                                    },
                                    (ours, theirs, logical_side, outer_side),
                                    [
                                        base_hint
                                            .and_then(|hint| index_entry_at_path(previous_entry_mode, previous_id, hint)),
                                        index_entry_at_path(
                                            &kept_mode,
                                            &kept_id,
                                            ConflictIndexEntryPathHint::Current,
                                        ),
                                        index_entry_at_path(
                                            &moved_mode,
                                            &moved_id,
                                            ConflictIndexEntryPathHint::RenamedOrTheirs,
                                        ),
                                    ],
                                );
                                match tree_conflicts {
                                    None => {
                                        editor.upsert(toc(location), kept_mode.kind(), kept_id)?;
                                        tree_with_rename.remove_existing_leaf(location.as_bstr());
                                        push_deferred(
                                            (
                                                Change::Addition {
                                                    location: renamed_location,
                                                    entry_mode: moved_mode,
                                                    id: moved_id,
                                                    relation: None,
                                                },
                                                None,
                                            ),
                                            pick_our_changes_mut(logical_side, their_changes, our_changes),
                                        );
                                    }
                                    Some(resolve) => {
                                        conflict.entries = Default::default();
                                        match resolve {
                                            ResolveWith::Ours => match outer_side {
                                                Original => {
                                                    editor.upsert(toc(location), our_mode.kind(), *our_id)?;
                                                }
                                                Swapped => {
                                                    editor.upsert(toc(location), their_mode.kind(), *their_id)?;
                                                }
                                            },
                                            ResolveWith::Ancestor => {}
                                        }
                                    }
                                }

                                if should_fail_on_conflict(conflict) {
                                    break 'outer;
                                }
                            }
                            (
                                Change::Addition {
                                    location,
                                    entry_mode: our_mode,
                                    id: our_id,
                                    ..
                                },
                                Change::Addition {
                                    entry_mode: their_mode,
                                    id: their_id,
                                    ..
                                },
                            ) if !involves_submodule(our_mode, their_mode) && (our_id != their_id || our_mode != their_mode) => {
                                let conflict = if merge_modes(*our_mode, *their_mode).is_some() {
                                    // handle_content_merge() with `a` the first side and `b` the
                                    // second, never swapped, and `o` null: modes that agree give
                                    // `b->mode`; otherwise `a->mode` wins and the merge is unclean,
                                    // as `b->mode` cannot equal the absent base's
                                    // (merge-ort.c:2212-2218). Identical content takes the trivial
                                    // oid merge (merge-ort.c:2243-2246), so an add/add that differs
                                    // only in the executable bit is still a conflict.
                                    let side = outer_side;
                                    let (a_mode, b_mode) = match outer_side {
                                        Original => (*our_mode, *their_mode),
                                        Swapped => (*their_mode, *our_mode),
                                    };
                                    let merged_mode = if a_mode == b_mode { b_mode } else { a_mode };
                                    // Each side is labelled with the path it gave the file,
                                    // before a directory rename moved it (`pathnames[side]`,
                                    // merge-ort.c:2137-2144): `A:y/wham` against `B:z/wham`.
                                    let (merged_blob_id, resolution) = perform_blob_merge(
                                        labels,
                                        objects,
                                        blob_merge,
                                        &mut diff_state.buf1,
                                        &mut write_blob_to_odb,
                                        (our_changes[ours_idx].label_location(), *our_id, merged_mode),
                                        (their_changes[theirs_idx].label_location(), *their_id, merged_mode),
                                        (location, their_id.kind().null(), merged_mode),
                                        (0, side),
                                        &options,
                                    )?;
                                    let resolution = if a_mode == b_mode {
                                        resolution
                                    } else {
                                        crate::blob::Resolution::Conflict
                                    };
                                    editor.upsert(toc(location), merged_mode.kind(), merged_blob_id)?;
                                    Conflict::with_resolution(
                                        Resolution::OursModifiedTheirsModifiedThenBlobContentMerge {
                                            merged_blob: ContentMerge {
                                                resolution,
                                                merged_blob_id,
                                            },
                                        },
                                        (ours, theirs, Original, outer_side),
                                        [None, index_entry(our_mode, our_id), index_entry(their_mode, their_id)],
                                    )
                                } else {
                                    // A directory moves the file aside with every stage the file
                                    // has, including a base a rename brought to its path
                                    // (merge-ort.c:4148-4157; t6423 7e, x/d -> y/d deleted on the
                                    // side that added y/d/g).
                                    let carried_base = if our_mode.is_tree() {
                                        their_changes[theirs_idx].carried_base
                                    } else if their_mode.is_tree() {
                                        our_changes[ours_idx].carried_base
                                    } else {
                                        None
                                    };
                                    // Actually this has a preference, as symlinks are always left in place with the other side renamed.
                                    let (
                                        logical_side,
                                        label_of_side_to_be_moved,
                                        (our_mode, our_id, our_path_hint),
                                        (their_mode, their_id, their_path_hint),
                                    ) = if matches!(our_mode.kind(), EntryKind::Link | EntryKind::Tree) {
                                        (
                                            Original,
                                            labels.other.unwrap_or_default(),
                                            (*our_mode, *our_id, ConflictIndexEntryPathHint::Current),
                                            (*their_mode, *their_id, ConflictIndexEntryPathHint::RenamedOrTheirs),
                                        )
                                    } else {
                                        (
                                            Swapped,
                                            labels.current.unwrap_or_default(),
                                            (*their_mode, *their_id, ConflictIndexEntryPathHint::RenamedOrTheirs),
                                            (*our_mode, *our_id, ConflictIndexEntryPathHint::Current),
                                        )
                                    };
                                    let tree_with_rename = pick_our_tree(logical_side, their_tree, our_tree);
                                    let renamed_location = unique_path_in_tree(
                                        location.as_bstr(),
                                        &editor,
                                        tree_with_rename,
                                        label_of_side_to_be_moved,
                                    )?;
                                    let file_path_hint = if their_mode.is_tree() {
                                        our_path_hint
                                    } else {
                                        their_path_hint
                                    };
                                    let mut conflict = Conflict::without_resolution(
                                        ResolutionFailure::OursAddedTheirsAddedTypeMismatch {
                                            their_unique_location: renamed_location.clone(),
                                        },
                                        (ours, theirs, logical_side, outer_side),
                                        [
                                            carried_base.map(|base| ConflictIndexEntry {
                                                path_hint: Some(file_path_hint),
                                                ..base
                                            }),
                                            index_entry_at_path(&our_mode, &our_id, our_path_hint),
                                            index_entry_at_path(&their_mode, &their_id, their_path_hint),
                                        ],
                                    );
                                    match tree_conflicts {
                                        None => {
                                            let new_change = Change::Addition {
                                                location: renamed_location,
                                                entry_mode: their_mode,
                                                id: their_id,
                                                relation: None,
                                            };
                                            editor.upsert(toc(location), our_mode.kind(), our_id)?;
                                            tree_with_rename.remove_existing_leaf(location.as_bstr());
                                            push_deferred(
                                                (new_change, None),
                                                pick_our_changes_mut(logical_side, their_changes, our_changes),
                                            );
                                        }
                                        Some(resolve) => {
                                            conflict.entries = Default::default();
                                            match resolve {
                                                ResolveWith::Ours => match outer_side {
                                                    Original => {
                                                        editor.upsert(toc(location), our_mode.kind(), our_id)?;
                                                    }
                                                    Swapped => {
                                                        editor.upsert(toc(location), their_mode.kind(), their_id)?;
                                                    }
                                                },
                                                ResolveWith::Ancestor => {
                                                    // Do nothing - this discards both sides.
                                                    // Note that one of these adds might be the result of a rename, which
                                                    // means we effectively loose the original and can't get it back as that information is degenerated.
                                                }
                                            }
                                        }
                                    }
                                    conflict
                                };

                                if should_fail_on_conflict(conflict) {
                                    break 'outer;
                                }
                            }
                            (
                                Change::Modification {
                                    location,
                                    entry_mode,
                                    id,
                                    previous_entry_mode,
                                    previous_id,
                                },
                                Change::Deletion { .. },
                            )
                            | (
                                Change::Deletion { .. },
                                Change::Modification {
                                    location,
                                    entry_mode,
                                    id,
                                    previous_entry_mode,
                                    previous_id,
                                },
                            ) => {
                                let (label_of_side_to_be_moved, side) = if matches!(ours, Change::Modification { .. }) {
                                    (labels.current.unwrap_or_default(), Original)
                                } else {
                                    (labels.other.unwrap_or_default(), Swapped)
                                };
                                let deletion_replaced_by_directory = {
                                    // The deleted leaf is replaced by a dir added at the same location.
                                    // Rename-tracking sort order shouldn't be dependent on here, but maybe
                                    // could one day once rename tracking caught up with Git.
                                    let changes = match side {
                                        Original => &their_changes,
                                        Swapped => &our_changes,
                                    };
                                    changes.iter().any(|change| {
                                        change.inner.entry_mode().is_tree()
                                            && matches!(change.inner, Change::Addition { .. })
                                            && change.inner.location() == location
                                    })
                                };

                                let should_break = if deletion_replaced_by_directory {
                                    let entries = [
                                        index_entry(previous_entry_mode, previous_id),
                                        index_entry(entry_mode, id),
                                        None,
                                    ];
                                    match tree_conflicts {
                                        None => {
                                            let our_tree = pick_our_tree(side, our_tree, their_tree);
                                            let renamed_path = unique_path_in_tree(
                                                location.as_bstr(),
                                                &editor,
                                                our_tree,
                                                label_of_side_to_be_moved,
                                            )?;
                                            editor.remove(toc(location))?;
                                            our_tree.remove_existing_leaf(location.as_bstr());

                                            let new_change = Change::Addition {
                                                location: renamed_path.clone(),
                                                relation: None,
                                                entry_mode: *entry_mode,
                                                id: *id,
                                            };
                                            let should_break = should_fail_on_conflict(Conflict::without_resolution(
                                                ResolutionFailure::OursModifiedTheirsDirectoryThenOursRenamed {
                                                    renamed_unique_path_to_modified_blob: renamed_path,
                                                },
                                                (ours, theirs, side, outer_side),
                                                entries,
                                            ));

                                            // Since we move *our* side, our tree needs to be modified.
                                            push_deferred(
                                                (new_change, None),
                                                pick_our_changes_mut(side, our_changes, their_changes),
                                            );
                                            should_break
                                        }
                                        Some(ResolveWith::Ours) => {
                                            match side.to_global(outer_side) {
                                                Original => {
                                                    // ours is modification
                                                    editor.upsert(toc(location), entry_mode.kind(), *id)?;
                                                }
                                                Swapped => {
                                                    // ours is deletion
                                                    editor.remove(toc(location))?;
                                                }
                                            }
                                            should_fail_on_conflict(Conflict::without_resolution(
                                                ResolutionFailure::OursModifiedTheirsDeleted,
                                                (ours, theirs, side, outer_side),
                                                entries,
                                            ))
                                        }
                                        // A deletion replaced by a directory is a
                                        // file/directory conflict first and a modify/delete
                                        // second, and merge-ort gates only the *second* half
                                        // on the recursion level. The file is moved out of the
                                        // directory's way at every `call_depth` — git's
                                        // virtual ancestor for `df` deleted-and-made-a-directory
                                        // on one side, modified on the other, is
                                        // `{df/in.txt, df~Temporary merge branch 1, …}`, the
                                        // branch label being the recursion's own `opt->branch1`
                                        // /`branch2` (merge-ort.c:5359-5360) — and only the
                                        // blob left at that moved-aside path follows
                                        // `index = opt->priv->call_depth ? 0 : side`
                                        // (merge-ort.c:4368), i.e. the ancestor's version
                                        // rather than the modified side's.
                                        //
                                        // Doing nothing here instead left the ancestor's file
                                        // sitting at `df` and dropped the directory, so the
                                        // outer merge saw a file where git had already put a
                                        // directory and re-raised the whole file/directory
                                        // conflict one level up.
                                        Some(ResolveWith::Ancestor) => {
                                            let our_tree = pick_our_tree(side, our_tree, their_tree);
                                            let renamed_path = unique_path_in_tree(
                                                location.as_bstr(),
                                                &editor,
                                                our_tree,
                                                label_of_side_to_be_moved,
                                            )?;
                                            editor.remove(toc(location))?;
                                            our_tree.remove_existing_leaf(location.as_bstr());

                                            let new_change = Change::Addition {
                                                location: renamed_path.clone(),
                                                relation: None,
                                                entry_mode: *previous_entry_mode,
                                                id: *previous_id,
                                            };
                                            let should_break = should_fail_on_conflict(Conflict::without_resolution(
                                                ResolutionFailure::OursModifiedTheirsDirectoryThenOursRenamed {
                                                    renamed_unique_path_to_modified_blob: renamed_path,
                                                },
                                                (ours, theirs, side, outer_side),
                                                entries,
                                            ));

                                            // Since we move *our* side, our tree needs to be modified.
                                            push_deferred(
                                                (new_change, None),
                                                pick_our_changes_mut(side, our_changes, their_changes),
                                            );
                                            should_break
                                        }
                                    }
                                } else if blob_merge.filter_mode == crate::blob::pipeline::Mode::Renormalize
                                    && blob_merge.blob_unchanged(
                                        (previous_entry_mode.kind(), previous_id),
                                        (entry_mode.kind(), id),
                                        location.as_bstr(),
                                        objects,
                                    )?
                                {
                                    // "Blob unchanged after renormalization, so there's no
                                    // modify/delete conflict after all; we can just remove the file"
                                    // (merge-ort.c:4387-4402), at every recursion level.
                                    editor.remove(toc(location))?;
                                    false
                                } else {
                                    let entries = [
                                        index_entry(previous_entry_mode, previous_id),
                                        index_entry(entry_mode, id),
                                        None,
                                    ];
                                    match tree_conflicts {
                                        None => {
                                            editor.upsert(toc(location), entry_mode.kind(), *id)?;
                                        }
                                        Some(ResolveWith::Ours) => {
                                            let ours = match outer_side {
                                                Original => ours,
                                                Swapped => theirs,
                                            };

                                            match ours {
                                                Change::Modification { .. } => {
                                                    editor.upsert(toc(location), entry_mode.kind(), *id)?;
                                                }
                                                Change::Deletion { .. } => {
                                                    editor.remove(toc(location))?;
                                                }
                                                _ => unreachable!("parent-match assures this"),
                                            }
                                        }
                                        Some(ResolveWith::Ancestor) => {}
                                    }
                                    should_fail_on_conflict(Conflict::without_resolution(
                                        ResolutionFailure::OursModifiedTheirsDeleted,
                                        (ours, theirs, side, outer_side),
                                        entries,
                                    ))
                                };
                                if should_break {
                                    break 'outer;
                                }
                            }
                            (
                                Change::Modification { .. },
                                Change::Addition {
                                    location,
                                    entry_mode,
                                    id,
                                    ..
                                },
                            ) if ours.location() != theirs.location() => {
                                match tree_conflicts {
                                    None => {
                                        unreachable!(
                                            "modification/deletion pair should prevent modification/addition from happening"
                                        )
                                    }
                                    Some(ResolveWith::Ancestor) => {}
                                    Some(ResolveWith::Ours) => {
                                        if outer_side.is_swapped() {
                                            editor.upsert(toc(location), entry_mode.kind(), *id)?;
                                        }
                                        // we have already taken care of the 'root' of this -
                                        // everything that follows can safely be ignored
                                    }
                                }
                            }
                            (
                                Change::Rewrite {
                                    source_location,
                                    source_entry_mode,
                                    source_id,
                                    entry_mode: our_mode,
                                    id: our_id,
                                    location: our_location,
                                    ..
                                },
                                Change::Rewrite {
                                    entry_mode: their_mode,
                                    id: their_id,
                                    location: their_location,
                                    ..
                                },
                                // NOTE: renames are only tracked among these kinds of types anyway, but we make sure.
                            ) if our_mode.is_blob_or_symlink() && their_mode.is_blob_or_symlink() => {
                                let (merged_blob_id, mut resolution) = if our_id == their_id {
                                    (*our_id, None)
                                } else {
                                    let (id, resolution) = perform_blob_merge(
                                        labels,
                                        objects,
                                        blob_merge,
                                        &mut diff_state.buf1,
                                        &mut write_blob_to_odb,
                                        (our_location, *our_id, *our_mode),
                                        (their_location, *their_id, *their_mode),
                                        (source_location, *source_id, *source_entry_mode),
                                        (1, outer_side),
                                        &options,
                                    )?;
                                    (id, Some(resolution))
                                };

                                let merged_mode =
                                    merge_modes(*our_mode, *their_mode).expect("this case was assured earlier");

                                // `ResolveWith::Ancestor` is in this list because merge-ort
                                // applies a rename/rename(1to2) the same way at every
                                // `call_depth`: `process_renames()` writes the content merge
                                // into *both* destinations and never looks at the recursion
                                // level except to widen the conflict markers
                                // (`1 + 2 * opt->priv->call_depth`, merge-ort.c:3011-3046).
                                // So the source leaves the virtual ancestor's tree here too.
                                editor.remove(toc(source_location))?;
                                our_tree.remove_existing_leaf(source_location.as_bstr());
                                their_tree.remove_existing_leaf(source_location.as_bstr());

                                let their_location = Cow::Borrowed(their_location.as_bstr());
                                let our_location = Cow::Borrowed(our_location.as_bstr());
                                let (our_addition, their_addition) = if our_location == their_location {
                                    (
                                        None,
                                        Some(Change::Addition {
                                            location: our_location.into_owned(),
                                            relation: None,
                                            entry_mode: merged_mode,
                                            id: merged_blob_id,
                                        }),
                                    )
                                } else {
                                    if should_fail_on_conflict(Conflict::without_resolution(
                                        ResolutionFailure::OursRenamedTheirsRenamedDifferently {
                                            merged_blob: resolution.take().map(|resolution| ContentMerge {
                                                resolution,
                                                merged_blob_id,
                                            }),
                                        },
                                        (ours, theirs, Original, outer_side),
                                        [
                                            index_entry_at_path(
                                                source_entry_mode,
                                                source_id,
                                                ConflictIndexEntryPathHint::Source,
                                            ),
                                            index_entry_at_path(
                                                our_mode,
                                                &merged_blob_id,
                                                ConflictIndexEntryPathHint::Current,
                                            ),
                                            index_entry_at_path(
                                                their_mode,
                                                &merged_blob_id,
                                                ConflictIndexEntryPathHint::RenamedOrTheirs,
                                            ),
                                        ],
                                    )) {
                                        break 'outer;
                                    }
                                    match tree_conflicts {
                                        // `Ancestor` joins `None` here: a rename/rename(1to2)
                                        // is not a conflict merge-ort resolves by picking a
                                        // side, at any `call_depth`. `process_renames()` runs
                                        // one content merge over (source, ours, theirs) and
                                        // copies the *same* result into both destinations —
                                        // `memcpy(&side1->stages[1], &merged, …)` /
                                        // `memcpy(&side2->stages[2], &merged, …)`
                                        // (merge-ort.c:3026, 3043) — with no recursion-level
                                        // branch anywhere in that block.
                                        //
                                        // Dropping both destinations instead handed the outer
                                        // merge a virtual ancestor that still carried the file
                                        // at its *old* name, so the outer merge re-detected the
                                        // rename and reported the same `CONFLICT
                                        // (rename/rename)` git had already settled one level
                                        // down. Measured against stock 2.55.0 on a criss-cross
                                        // where `main` renames `ren.txt` to `A.txt` and `side`
                                        // renames it to `B.txt`: git's virtual ancestor tree is
                                        // `{A.txt, B.txt, k.txt}` and the merge comes out with
                                        // neither name and no rename conflict at all.
                                        None | Some(ResolveWith::Ancestor) => {
                                            let our_addition = Change::Addition {
                                                location: our_location.into_owned(),
                                                relation: None,
                                                entry_mode: merged_mode,
                                                id: merged_blob_id,
                                            };
                                            let their_addition = Change::Addition {
                                                location: their_location.into_owned(),
                                                relation: None,
                                                entry_mode: merged_mode,
                                                id: merged_blob_id,
                                            };
                                            (Some(our_addition), Some(their_addition))
                                        }
                                        Some(ResolveWith::Ours) => {
                                            let our_addition = Change::Addition {
                                                location: match outer_side {
                                                    Original => our_location,
                                                    Swapped => their_location,
                                                }
                                                .into_owned(),
                                                relation: None,
                                                entry_mode: merged_mode,
                                                id: merged_blob_id,
                                            };
                                            (Some(our_addition), None)
                                        }
                                    }
                                };

                                if let Some(resolution) = resolution {
                                    if should_fail_on_conflict(Conflict::with_resolution(
                                        Resolution::OursModifiedTheirsModifiedThenBlobContentMerge {
                                            merged_blob: ContentMerge {
                                                resolution,
                                                merged_blob_id,
                                            },
                                        },
                                        (ours, theirs, Original, outer_side),
                                        [
                                            index_entry_at_path(
                                                source_entry_mode,
                                                source_id,
                                                ConflictIndexEntryPathHint::Source,
                                            ),
                                            index_entry_at_path(
                                                our_mode,
                                                &merged_blob_id,
                                                ConflictIndexEntryPathHint::Current,
                                            ),
                                            index_entry_at_path(
                                                their_mode,
                                                &merged_blob_id,
                                                ConflictIndexEntryPathHint::RenamedOrTheirs,
                                            ),
                                        ],
                                    )) {
                                        break 'outer;
                                    }
                                }
                                // The additions stand for both destinations from now on, so the
                                // renames' own leaves there must not be matched again: the other
                                // side's addition at a destination was content-merged with the stale
                                // leaf and then once more with the addition (t6423 5c, 11e). Each
                                // addition keeps the path its side gave the file for labels
                                // (`pathnames[side]`, merge-ort.c:2826-2845).
                                if our_addition.is_some() || their_addition.is_some() {
                                    our_tree.remove_leaf(ours.location().as_bstr());
                                    their_tree.remove_leaf(theirs.location().as_bstr());
                                }
                                let our_label = our_changes[ours_idx].label_location().clone();
                                let their_label = their_changes[theirs_idx].label_location().clone();
                                if let Some(addition) = our_addition {
                                    let label = (addition.location() != our_label).then_some(our_label);
                                    push_deferred((addition, Some(ours_idx)), our_changes);
                                    our_changes.last_mut().expect("just pushed").location_before_directory_rename = label;
                                }
                                if let Some(addition) = their_addition {
                                    let label = (addition.location() != their_label).then_some(their_label);
                                    push_deferred((addition, Some(theirs_idx)), their_changes);
                                    their_changes.last_mut().expect("just pushed").location_before_directory_rename = label;
                                }
                            }
                            (
                                Change::Deletion { .. },
                                Change::Rewrite {
                                    source_location,
                                    source_entry_mode,
                                    source_id,
                                    entry_mode: rewritten_mode,
                                    id: rewritten_id,
                                    location,
                                    ..
                                },
                            )
                            | (
                                Change::Rewrite {
                                    source_location,
                                    source_entry_mode,
                                    source_id,
                                    entry_mode: rewritten_mode,
                                    id: rewritten_id,
                                    location,
                                    ..
                                },
                                Change::Deletion { .. },
                            ) if !rewritten_mode.is_commit() => {
                                let side = if matches!(ours, Change::Deletion { .. }) {
                                    Original
                                } else {
                                    Swapped
                                };

                                match tree_conflicts {
                                    None | Some(ResolveWith::Ours) => {
                                        editor.remove(toc(source_location))?;
                                        pick_our_tree(side, our_tree, their_tree)
                                            .remove_existing_leaf(source_location.as_bstr());
                                        // `process_renames()` marks the old path "resolved by
                                        // removal" (merge-ort.c:3222-3226), so the rename's source
                                        // no longer stands in the way of what the deleting side put
                                        // beneath it (x/d deleted, x/d/f added: t6423 7e).
                                        pick_our_tree(side, their_tree, our_tree)
                                            .remove_leaf(source_location.as_bstr());
                                    }
                                    Some(ResolveWith::Ancestor) => {}
                                }

                                let our_addition = Change::Addition {
                                    location: location.to_owned(),
                                    relation: None,
                                    entry_mode: *rewritten_mode,
                                    id: *rewritten_id,
                                };
                                // "copying the existing stage(s) from oldinfo over the newinfo"
                                // (merge-ort.c:3187-3195): the re-emitted destination keeps the base.
                                let carried_base = ConflictIndexEntry {
                                    mode: *source_entry_mode,
                                    id: *source_id,
                                    path_hint: None,
                                };

                                if should_fail_on_conflict(Conflict::without_resolution(
                                    ResolutionFailure::OursDeletedTheirsRenamed,
                                    (ours, theirs, side, outer_side),
                                    [
                                        // A rename carries its merge base along: git's
                                        // `process_renames()` moves the old path's stages onto the
                                        // new one (merge-ort.c:3192-3211), so the destination ends
                                        // up with `filemask == 5` — the ancestor blob at stage 1
                                        // and the renamed one at stage 3. Leaving stage 1 out made
                                        // the destination look like a plain addition, which is how
                                        // a rename/delete came to be reported as `add/add`, and it
                                        // also hid the base that `process_entry()` compares against
                                        // to decide on the follow-up `modify/delete` notice
                                        // (merge-ort.c:4396-4410).
                                        index_entry_at_path(
                                            source_entry_mode,
                                            source_id,
                                            ConflictIndexEntryPathHint::RenamedOrTheirs,
                                        ),
                                        None,
                                        index_entry_at_path(
                                            rewritten_mode,
                                            rewritten_id,
                                            ConflictIndexEntryPathHint::RenamedOrTheirs,
                                        ),
                                    ],
                                )) {
                                    break 'outer;
                                }

                                let ours_is_rewrite = side.is_swapped();
                                if tree_conflicts.is_none()
                                    || (matches!(tree_conflicts, Some(ResolveWith::Ours)) && ours_is_rewrite)
                                {
                                    let rename_side = pick_our_changes_mut(side, their_changes, our_changes);
                                    push_deferred((our_addition, None), rename_side);
                                    rename_side.last_mut().expect("just pushed").carried_base = Some(carried_base);
                                }
                            }
                            (
                                Change::Rewrite {
                                    source_location,
                                    source_entry_mode,
                                    source_id,
                                    entry_mode: our_mode,
                                    id: our_id,
                                    location,
                                    ..
                                },
                                Change::Addition {
                                    id: their_id,
                                    entry_mode: their_mode,
                                    location: add_location,
                                    ..
                                },
                            )
                            | (
                                Change::Addition {
                                    id: their_id,
                                    entry_mode: their_mode,
                                    location: add_location,
                                    ..
                                },
                                Change::Rewrite {
                                    source_location,
                                    source_entry_mode,
                                    source_id,
                                    entry_mode: our_mode,
                                    id: our_id,
                                    location,
                                    ..
                                },
                            ) if !involves_submodule(our_mode, their_mode) => {
                                let side = if matches!(ours, Change::Rewrite { .. }) {
                                    Original
                                } else {
                                    Swapped
                                };
                                if let Some(merged_mode) = merge_modes(*our_mode, *their_mode) {
                                    let (merged_blob_id, resolution) = if our_id == their_id {
                                        (*our_id, None)
                                    } else {
                                        let (id, resolution) = perform_blob_merge(
                                            labels,
                                            objects,
                                            blob_merge,
                                            &mut diff_state.buf1,
                                            &mut write_blob_to_odb,
                                            (location, *our_id, *our_mode),
                                            (location, *their_id, *their_mode),
                                            (source_location, source_id.kind().null(), *source_entry_mode),
                                            (0, outer_side),
                                            &options,
                                        )?;
                                        (id, Some(resolution))
                                    };

                                    editor.remove(toc(source_location))?;
                                    pick_our_tree(side, our_tree, their_tree).remove_leaf(source_location.as_bstr());

                                    if let Some(resolution) = resolution {
                                        if should_fail_on_conflict(Conflict::with_resolution(
                                            Resolution::OursModifiedTheirsModifiedThenBlobContentMerge {
                                                merged_blob: ContentMerge {
                                                    resolution,
                                                    merged_blob_id,
                                                },
                                            },
                                            (ours, theirs, Original, outer_side),
                                            [None, index_entry(our_mode, our_id), index_entry(their_mode, their_id)],
                                        )) {
                                            break 'outer;
                                        }
                                    }

                                    // Because this constellation can only be found by the lookup tree, there is
                                    // no need to put it as addition, we know it's not going to intersect on the other side.
                                    editor.upsert(toc(location), merged_mode.kind(), merged_blob_id)?;
                                } else {
                                    // We always remove the source from the tree - it might be re-added later.
                                    let ours_is_rename =
                                        tree_conflicts == Some(ResolveWith::Ours) && side == outer_side;
                                    let remove_rename_source =
                                        tree_conflicts.is_none() || ours_is_rename || add_location != source_location;
                                    if remove_rename_source {
                                        editor.remove(toc(source_location))?;
                                        pick_our_tree(side, our_tree, their_tree)
                                            .remove_leaf(source_location.as_bstr());
                                    }

                                    let (
                                        logical_side,
                                        label_of_side_to_be_moved,
                                        (our_mode, our_id, our_path_hint),
                                        (their_mode, their_id, their_path_hint),
                                    ) = if matches!(our_mode.kind(), EntryKind::Link | EntryKind::Tree) {
                                        (
                                            Original,
                                            labels.other.unwrap_or_default(),
                                            (*our_mode, *our_id, ConflictIndexEntryPathHint::Current),
                                            (*their_mode, *their_id, ConflictIndexEntryPathHint::RenamedOrTheirs),
                                        )
                                    } else {
                                        (
                                            Swapped,
                                            labels.current.unwrap_or_default(),
                                            (*their_mode, *their_id, ConflictIndexEntryPathHint::RenamedOrTheirs),
                                            (*our_mode, *our_id, ConflictIndexEntryPathHint::Current),
                                        )
                                    };
                                    let tree_with_rename = pick_our_tree(logical_side, their_tree, our_tree);
                                    let renamed_location = unique_path_in_tree(
                                        location.as_bstr(),
                                        &editor,
                                        tree_with_rename,
                                        label_of_side_to_be_moved,
                                    )?;

                                    let upsert_rename_destination = tree_conflicts.is_none() || ours_is_rename;
                                    if upsert_rename_destination {
                                        editor.upsert(toc(location), our_mode.kind(), our_id)?;
                                        tree_with_rename.remove_existing_leaf(location.as_bstr());
                                    }

                                    let conflict = Conflict::without_resolution(
                                        ResolutionFailure::OursAddedTheirsAddedTypeMismatch {
                                            their_unique_location: renamed_location.clone(),
                                        },
                                        (ours, theirs, side, outer_side),
                                        [
                                            None,
                                            index_entry_at_path(&our_mode, &our_id, our_path_hint),
                                            index_entry_at_path(&their_mode, &their_id, their_path_hint),
                                        ],
                                    );

                                    if tree_conflicts.is_none() {
                                        let new_change_with_rename = Change::Addition {
                                            location: renamed_location,
                                            entry_mode: their_mode,
                                            id: their_id,
                                            relation: None,
                                        };
                                        push_deferred(
                                            (
                                                new_change_with_rename,
                                                Some(pick_idx(logical_side, theirs_idx, ours_idx)),
                                            ),
                                            pick_our_changes_mut(logical_side, their_changes, our_changes),
                                        );
                                    }

                                    if should_fail_on_conflict(conflict) {
                                        break 'outer;
                                    }
                                }
                            }
                            _unknown => {
                                debug_assert!(
                                    match_kind.is_none()
                                        || (ours.location() == theirs.location()
                                            || ours.source_location() == theirs.source_location()),
                                    "BUG: right now it's not known to be possible to match changes from different paths: {match_kind:?} {candidate:?}"
                                );
                                if let Some(ResolveWith::Ours) = tree_conflicts {
                                    apply_our_resolution(ours, theirs, outer_side, &mut editor)?;
                                }
                                if should_fail_on_conflict(Conflict::unknown((ours, theirs, Original, outer_side))) {
                                    break 'outer;
                                }
                            }
                        }
                        their_changes[theirs_idx].was_written = true;
                        our_changes[ours_idx].was_written = true;
                    }
                }
            }
            segment_start = last_seen_len;
            last_seen_len = their_changes.len();
        }

        ((our_changes, our_tree), (their_changes, their_tree)) = ((their_changes, their_tree), (our_changes, our_tree));
        (labels.current, labels.other) = (labels.other, labels.current);
        outer_side = outer_side.swapped();
    }

    Ok(Outcome {
        tree: editor,
        conflicts,
        failed_on_first_unresolved_conflict: failed_on_first_conflict,
        needed_rename_limit,
    })
}

fn apply_our_resolution(
    local_ours: &Change,
    local_theirs: &Change,
    outer_side: ConflictMapping,
    editor: &mut gix_object::tree::Editor<'_>,
) -> Result<(), Error> {
    let ours = match outer_side {
        Original => local_ours,
        Swapped => local_theirs,
    };
    Ok(apply_change(editor, ours, None)?)
}

fn involves_submodule(a: &EntryMode, b: &EntryMode) -> bool {
    a.is_commit() || b.is_commit()
}

/// `S_ISREG(mode)`: the executable bit does not change the file *type*, so both
/// blob kinds answer `true` here while symlinks, submodules and trees do not.
fn is_regular_file(mode: &EntryMode) -> bool {
    matches!(mode.kind(), EntryKind::Blob | EntryKind::BlobExecutable)
}

/// `(S_IFMT & a) == (S_IFMT & b)`: same file type, ignoring the executable bit.
fn same_file_type(a: &EntryMode, b: &EntryMode) -> bool {
    if is_regular_file(a) && is_regular_file(b) {
        return true;
    }
    a.kind() == b.kind()
}

/// Allows equal modes or prefers executables bits in case of blobs
///
/// Note that this is often not correct as the previous mode of each side should be taken into account so that:
///
/// on | on = on
/// off | off = off
/// on | off || off | on = conflict
fn merge_modes(a: EntryMode, b: EntryMode) -> Option<EntryMode> {
    match (a.kind(), b.kind()) {
        (_, _) if a == b => Some(a),
        (EntryKind::BlobExecutable, EntryKind::BlobExecutable | EntryKind::Blob)
        | (EntryKind::Blob, EntryKind::BlobExecutable) => Some(EntryKind::BlobExecutable.into()),
        _ => None,
    }
}

/// Use this version if there is a single common `prev` value for both `a` and `b` to detect
/// if the mode was turned on or off.
fn merge_modes_prev(a: EntryMode, b: EntryMode, prev: EntryMode) -> Option<EntryMode> {
    match (a.kind(), b.kind()) {
        (_, _) if a == b => Some(a),
        (a @ EntryKind::BlobExecutable, b @ (EntryKind::BlobExecutable | EntryKind::Blob))
        | (a @ EntryKind::Blob, b @ EntryKind::BlobExecutable) => {
            let prev = prev.kind();
            let changed = if a == prev { b } else { a };
            Some(
                match (prev, changed) {
                    (EntryKind::Blob, EntryKind::BlobExecutable) => EntryKind::BlobExecutable,
                    (EntryKind::BlobExecutable, EntryKind::Blob) => EntryKind::Blob,
                    _ => unreachable!("upper match already assured we only deal with blobs"),
                }
                .into(),
            )
        }
        _ => None,
    }
}

fn push_deferred((change, ours_idx): (Change, Option<usize>), changes: &mut ChangeList) {
    changes.push(TrackedChange {
        inner: change,
        was_written: false,
        needs_tree_insertion: Some(ours_idx),
        location_before_directory_rename: None,
        carried_base: None,
    });
}

fn pick_our_tree<'a>(side: ConflictMapping, ours: &'a mut TreeNodes, theirs: &'a mut TreeNodes) -> &'a mut TreeNodes {
    match side {
        Original => ours,
        Swapped => theirs,
    }
}

fn pick_idx(side: ConflictMapping, ours: usize, theirs: usize) -> usize {
    match side {
        Original => ours,
        Swapped => theirs,
    }
}

fn pick_our_changes_mut<'a>(
    side: ConflictMapping,
    ours: &'a mut ChangeList,
    theirs: &'a mut ChangeList,
) -> &'a mut ChangeList {
    match side {
        Original => ours,
        Swapped => theirs,
    }
}

fn index_entry(mode: &gix_object::tree::EntryMode, id: &gix_hash::ObjectId) -> Option<ConflictIndexEntry> {
    Some(ConflictIndexEntry {
        mode: *mode,
        id: *id,
        path_hint: None,
    })
}

fn index_entry_at_path(
    mode: &gix_object::tree::EntryMode,
    id: &gix_hash::ObjectId,
    hint: ConflictIndexEntryPathHint,
) -> Option<ConflictIndexEntry> {
    Some(ConflictIndexEntry {
        mode: *mode,
        id: *id,
        path_hint: Some(hint),
    })
}

/// merge-ort's `opt->rename_score` in `MAX_SCORE` units, from the similarity `rewrites`
/// asks for: `-Xfind-renames=<n>` arrives as `<n> / MAX_SCORE` in an `f32`, whose
/// rounding error is far below one unit, so rounding gives `<n>` back. A percentage of
/// `None` only accepts identical content, which is a score of `MAX_SCORE`.
fn rename_score(rewrites: &gix_diff::Rewrites) -> u32 {
    use gix_diff::diffcore_rename::MAX_SCORE;
    rewrites
        .percentage
        .map_or(MAX_SCORE as u32, |p| (f64::from(p) * MAX_SCORE).round() as u32)
}
