#![allow(clippy::result_large_err)]
use std::{collections::BTreeMap, path::PathBuf};

use gix_object::Exists;
use gix_ref::{
    Target, TargetRef,
    transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog},
};

use crate::{
    Repository,
    remote::{
        fetch,
        fetch::{
            RefLogMessage,
            refmap::Source,
            refs::update::{Mode, TypeChange},
        },
    },
};

///
pub mod update;

/// Information about the update of a single reference, corresponding the respective entry in [`RefMap::mappings`][crate::remote::fetch::RefMap::mappings].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// The way the update was performed.
    pub mode: Mode,
    ///  If not `None`, the update also affects the type of the reference. This also implies that `edit_index` is not None.
    pub type_change: Option<TypeChange>,
    /// The index to the edit that was created from the corresponding mapping, or `None` if there was no local ref.
    pub edit_index: Option<usize>,
}

impl From<Mode> for Update {
    fn from(mode: Mode) -> Self {
        Update {
            mode,
            type_change: None,
            edit_index: None,
        }
    }
}

/// Update all refs as derived from `refmap.mappings` and produce an `Outcome` informing about all applied changes in detail, with each
/// [`update`][Update] corresponding to the [`fetch::Mapping`] of at the same index.
/// If `dry_run` is true, ref transactions won't actually be applied, but are assumed to work without error so the underlying
/// `repo` is not actually changed. The pack was received all the same, so the 'object exists' and fast-forward checks run
/// as they would for a real fetch.
/// `action` is the prefix used for reflog entries, and is typically "fetch".
///
/// It can be used to produce typical information that one is used to from `git fetch`.
///
/// We will reject updates only if…
///
/// * …fast-forward rules are violated
/// * …the local ref is currently checked out
/// * …existing refs would not become 'unborn', i.e. point to a reference that doesn't exist and won't be created due to ref-specs
///
/// With these safeguards in place, one can handle each naturally and implement mirrors or bare repos easily.
///
/// With `atomic` set, a single rejection means no ref is written at all — git's `--atomic`, which puts
/// every update into one transaction and aborts it as soon as one of them can't be performed. The
/// per-mapping [`Update`]s are produced either way, so the caller can report what would have happened.
#[expect(clippy::too_many_arguments)]
pub(crate) fn update(
    repo: &Repository,
    message: RefLogMessage,
    mappings: &[fetch::refmap::Mapping],
    refspecs: &[gix_refspec::RefSpec],
    extra_refspecs: &[gix_refspec::RefSpec],
    fetch_tags: fetch::Tags,
    dry_run: fetch::DryRun,
    show_forced_updates: bool,
    write_packed_refs: fetch::WritePackedRefs,
    atomic: bool,
) -> Result<update::Outcome, update::Error> {
    update_queued(
        repo,
        message,
        mappings,
        refspecs,
        extra_refspecs,
        fetch_tags,
        dry_run,
        show_forced_updates,
        write_packed_refs,
        atomic,
        Queue::default(),
    )
}

/// What a fetch puts into its ref transaction beside the updates [`update()`] derives, and the
/// order it queues them in.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    /// `--atomic --prune`'s deletions, queued ahead of every update (`prune_refs()`,
    /// builtin/fetch.c:1478-1485).
    pub prune: Vec<RefEdit>,
    /// The rank of each local ref's update, lowest first; see `Prepare::with_update_order()`.
    pub order: std::collections::HashMap<gix_ref::FullName, u32>,
    /// The refs a non-atomic `--prune` deleted before the fetch, with the values they had; see
    /// `Prepare::with_pruned()`.
    pub pruned: std::collections::HashMap<gix_ref::FullName, gix_hash::ObjectId>,
}

/// [`update()`], with `queue`'s deletions and order applied to the transaction.
#[expect(clippy::too_many_arguments)]
pub(crate) fn update_queued(
    repo: &Repository,
    message: RefLogMessage,
    mappings: &[fetch::refmap::Mapping],
    refspecs: &[gix_refspec::RefSpec],
    extra_refspecs: &[gix_refspec::RefSpec],
    fetch_tags: fetch::Tags,
    dry_run: fetch::DryRun,
    show_forced_updates: bool,
    write_packed_refs: fetch::WritePackedRefs,
    atomic: bool,
    queue: Queue,
) -> Result<update::Outcome, update::Error> {
    let _span = gix_trace::detail!("update_refs()", mappings = mappings.len());
    let mut edits = Vec::new();
    let mut updates = Vec::new();
    let mut edit_indices_to_validate = Vec::new();

    let mut checked_out_branches = worktree_branches(repo)?;
    let implicit_tag_refspec = fetch_tags
        .to_refspec()
        .filter(|_| matches!(fetch_tags, crate::remote::fetch::Tags::Included));
    for (remote, local, spec, is_implicit_tag) in mappings.iter().filter_map(
        |fetch::refmap::Mapping {
             remote,
             local,
             spec_index,
         }| {
            spec_index.get(refspecs, extra_refspecs).map(|spec| {
                // Automatic tag following is the *implicit* spec `fetch_tags`
                // contributed, and nothing else. Matching on the spelling alone
                // also caught a `refs/tags/*:refs/tags/*` the user wrote on the
                // command line, which git puts through `update_local_ref()` like
                // any other refspec — so `git fetch <remote> refs/tags/*:refs/tags/*`
                // over a tag the remote moved silently did nothing where git
                // reports `! [rejected] … (would clobber existing tag)` and exits 1.
                // A command-line refspec is always `ExplicitInRemote`.
                let is_implicit_tag = matches!(spec_index, fetch::refmap::SpecIndex::Implicit(_))
                    && implicit_tag_refspec.is_some_and(|tag_spec| spec.to_ref() == tag_spec);
                (remote, local, spec, is_implicit_tag)
            })
        },
    ) {
        // `None` only if unborn.
        let remote_id = remote.as_id();
        // A dry run received the pack as well, so the objects it brought are there to be checked.
        // `find_non_local_tags()` looks a followed tag up with `odb_has_object(..., 0)` (builtin/fetch.c:385-422),
        // which never asks a promisor remote for it: a tag the pack did not bring is not created.
        let exists = |id: &gix_hash::oid| {
            if is_implicit_tag {
                gix_odb::store::without_fetch(|| repo.objects.exists(id))
            } else {
                repo.objects.exists(id)
            }
        };
        if !remote_id.is_none_or(exists) {
            if let Some(remote_id) = remote_id.filter(|id| !exists(id)) {
                let update = if is_implicit_tag {
                    Mode::ImplicitTagNotSentByRemote.into()
                } else {
                    // Assure the ODB is not to blame for the missing object.
                    repo.try_find_object(remote_id)?;
                    Mode::RejectedSourceObjectNotFound { id: remote_id.into() }.into()
                };
                updates.push(update);
                continue;
            }
        }
        // ```c
        // if (!rm->peer_ref)
        //         continue;
        // [...]
        // if (check_refname_format(rm->peer_ref->name, 0)) {
        //         error(_("* Ignoring funny ref '%s' locally"), rm->peer_ref->name);
        //         continue;
        // }
        // ```
        //
        // (`store_updated_refs()`, builtin/fetch.c.) A destination the ref store
        // would refuse is skipped, not fatal: the rest of the fetch is applied
        // and the command still exits 0. Looking the name up first would turn it
        // into a validation error instead, which is a different ending.
        if local
            .as_ref()
            .is_some_and(|name| gix_validate::reference::name(name.as_slice().into()).is_err())
        {
            updates.push(Mode::RejectedFunnyRefName.into());
            continue;
        }
        let (mode, edit_index, type_change) = match local {
            Some(name) => {
                // `get_ref_map()` reads every destination's `peer_ref->old_oid` before `prune_refs()`
                // runs (builtin/fetch.c:630-652), so a ref the prune just deleted is updated from the
                // value it had, and the transaction then fails to lock it. Automatic tag following
                // is not: its second pass, `backfill_tags()`, looks the tag up after the prune and
                // finds it missing (:2070-2090).
                let existing = match repo.try_find_reference(name)? {
                    Some(existing) => {
                        let local_id = existing
                            .try_id()
                            .map_or_else(|| existing.clone().peel_to_id(), Ok)
                            .map(crate::Id::detach);
                        Some((existing.name().to_owned(), existing.target().into_owned(), local_id))
                    }
                    None if is_implicit_tag => None,
                    None => gix_ref::FullName::try_from(name.clone())
                        .ok()
                        .and_then(|full| queue.pruned.get(&full).map(|id| (full, Target::Object(*id), Ok(*id)))),
                };
                let (mode, reflog_message, name, previous_value) = match existing {
                    Some((existing_name, existing_target, local_id)) => {
                        if let Some(wt_dirs) = checked_out_branches.get_mut(&existing_name) {
                            wt_dirs.sort();
                            wt_dirs.dedup();
                            let mode = Mode::RejectedCurrentlyCheckedOut {
                                worktree_dirs: wt_dirs.to_owned(),
                            };
                            updates.push(mode.into());
                            continue;
                        }

                        match local_id {
                            Ok(local_id) => {
                                let remote_id = match remote_id {
                                    Some(id) => id,
                                    None => {
                                        // we don't allow to go back to unborn state if there is a local reference already present.
                                        // Note that we will be changing it to a symbolic reference just fine.
                                        updates.push(Mode::RejectedToReplaceWithUnborn.into());
                                        continue;
                                    }
                                };
                                // `s_update_ref()`'s `check_old`, false only for a tag update; see below.
                                let mut check_old = true;
                                let (mode, reflog_message) = if local_id == remote_id {
                                    (Mode::NoChangeNeeded, "no update will be performed")
                                } else if let Some(gix_ref::Category::Tag) = existing_name.category() {
                                    if spec.allow_non_fast_forward() {
                                        check_old = false;
                                        (Mode::Forced, "updating tag")
                                    } else if is_implicit_tag {
                                        // Automatic tag following never proposes a tag that is
                                        // already here: `find_non_local_tags()` asks the local ref
                                        // store first and only offers what is missing. So a tag the
                                        // remote moved is not a *rejected* update for a plain fetch
                                        // — it is not an update at all, which is why git says
                                        // nothing about it and still exits 0. Only an explicit
                                        // `--tags`/`refs/tags/*` refspec reaches the rejection
                                        // below.
                                        updates.push(Mode::NoChangeNeeded.into());
                                        continue;
                                    } else {
                                        updates.push(Mode::RejectedTagUpdate.into());
                                        continue;
                                    }
                                } else {
                                    let mut force = spec.allow_non_fast_forward();
                                    // `fetch.showForcedUpdates=false` skips the ancestry walk and takes
                                    // every update as a fast-forward (builtin/fetch.c:1047-1056), which
                                    // governs the rejection and the reflog message, not just the summary.
                                    //
                                    // `fast_forward = repo_in_merge_bases(the_repository, current, updated)`
                                    // (builtin/fetch.c:1049-1050): an exact reachability test. A walk cut
                                    // off at the local commit's date answered "not an ancestor" whenever
                                    // a descendant carried an older committer date, turning a clock-skewed
                                    // fast-forward into a forced update (or a rejection). A dry run asks
                                    // too: `--dry-run` still receives the pack, so both commits are here.
                                    let is_fast_forward = if !show_forced_updates {
                                        true
                                    } else {
                                        match repo.find_object(local_id)?.try_into_commit() {
                                            Ok(_) => repo
                                                .merge_base(remote_id.to_owned(), local_id.to_owned())
                                                .is_ok_and(|base| base.detach() == local_id),
                                            Err(_) => {
                                                force = true;
                                                false
                                            }
                                        }
                                    };
                                    if is_fast_forward {
                                        (Mode::FastForward, "fast-forward")
                                    } else if force {
                                        (Mode::Forced, "forced-update")
                                    } else {
                                        updates.push(Mode::RejectedNonFastForward.into());
                                        continue;
                                    }
                                };
                                // ```c
                                // r = s_update_ref("updating tag", ref, transaction, 0);
                                // ```
                                //
                                // (`update_local_ref()`, builtin/fetch.c:1002-1006.) A tag is updated with
                                // `check_old` 0, so `ref_transaction_update()` gets no old value: the
                                // reference-transaction hook sees the null id on the left, and a tag
                                // `--prune` deleted a moment ago is written afresh where a branch, whose
                                // updates do pass `check_old`, fails to lock. A written edit comes back
                                // from the store with the value it replaced as its expectation.
                                let previous_value = if check_old {
                                    PreviousValue::MustExistAndMatch(existing_target)
                                } else {
                                    PreviousValue::Any
                                };
                                (mode, reflog_message, existing_name, previous_value)
                            }
                            Err(crate::reference::peel::Error::ToId(gix_ref::peel::to_id::Error::FollowToObject(
                                gix_ref::peel::to_object::Error::Follow(_),
                            ))) => {
                                // An unborn reference, always allow it to be changed to whatever the remote wants.
                                (
                                    if existing_target.try_name().map(gix_ref::FullNameRef::as_bstr)
                                        == remote.as_target()
                                    {
                                        Mode::NoChangeNeeded
                                    } else {
                                        Mode::Forced
                                    },
                                    "change unborn ref",
                                    existing_name,
                                    PreviousValue::MustExistAndMatch(existing_target),
                                )
                            }
                            Err(err) => return Err(err.into()),
                        }
                    }
                    None => {
                        let name: gix_ref::FullName = name.try_into()?;
                        // `update_local_ref()` (builtin/fetch.c:1023-1031) names a ref it is
                        // creating after the *remote* side, "as it's more likely to follow a
                        // standard layout": `refs/tags/` is "storing tag", `refs/heads/` is
                        // "storing head", and everything else - `HEAD`, `refs/foo/bar`, a
                        // refspec whose source is a plain object id - is "storing ref". The
                        // local name the refspec writes to has no say in it, so fetching
                        // `refs/heads/main:refs/remotes/origin/x` logs "storing head" while
                        // `refs/tags/v1:refs/heads/x` logs "storing tag".
                        let reflog_msg = match remote.as_name() {
                            Some(remote_name) if remote_name.starts_with(b"refs/tags/") => "storing tag",
                            Some(remote_name) if remote_name.starts_with(b"refs/heads/") => "storing head",
                            _ => "storing ref",
                        };
                        (
                            Mode::New,
                            reflog_msg,
                            name,
                            PreviousValue::ExistingMustMatch(new_value_by_remote(remote)?),
                        )
                    }
                };

                let new = new_value_by_remote(remote)?;
                let type_change = match (&previous_value, &new) {
                    (
                        PreviousValue::ExistingMustMatch(Target::Object(_))
                        | PreviousValue::MustExistAndMatch(Target::Object(_)),
                        Target::Symbolic(_),
                    ) => Some(TypeChange::DirectToSymbolic),
                    (
                        PreviousValue::ExistingMustMatch(Target::Symbolic(_))
                        | PreviousValue::MustExistAndMatch(Target::Symbolic(_)),
                        Target::Object(_),
                    ) => Some(TypeChange::SymbolicToDirect),
                    _ => None,
                };
                // We are here because this edit should work and fast-forward rules are respected.
                // But for setting a symref-target, we have to be sure that the target already exists
                // or will exists. To be sure all rules are respected, we delay the check to when the
                // edit-list has been built.
                let edit_index = edits.len();
                if matches!(new, Target::Symbolic(_)) {
                    let anticipated_update_index = updates.len();
                    edit_indices_to_validate.push((anticipated_update_index, edit_index));
                }
                let edit = RefEdit {
                    change: Change::Update {
                        log: LogChange {
                            mode: RefLog::AndReference,
                            force_create_reflog: false,
                            message: message.compose(reflog_message),
                        },
                        expected: previous_value,
                        new,
                    },
                    name,
                    // We must not deref symrefs or we will overwrite their destination, which might be checked out
                    // and we don't check for that case.
                    deref: false,
                };
                edits.push(edit);
                (mode, Some(edit_index), type_change)
            }
            None => (Mode::NoChangeNeeded, None, None),
        };
        updates.push(Update {
            mode,
            type_change,
            edit_index,
        });
    }

    for (update_index, edit_index) in edit_indices_to_validate {
        let edit = &edits[edit_index];
        if update_needs_adjustment_as_edits_symbolic_target_is_missing(edit, repo, &edits) {
            let edit = &mut edits[edit_index];
            let update = &mut updates[update_index];

            update.mode = Mode::RejectedToReplaceWithUnborn;
            update.type_change = None;

            match edit.change {
                Change::Update {
                    ref expected,
                    ref mut new,
                    ref mut log,
                    ..
                } => match expected {
                    PreviousValue::MustExistAndMatch(existing) => {
                        *new = existing.clone();
                        log.message = "no-op".into();
                    }
                    _ => unreachable!("at this point it can only be one variant"),
                },
                Change::Delete { .. } => {
                    unreachable!("we don't do that here")
                }
            }
        }
    }

    // gitoxide leaves a rejected mapping out of `edits` and applies the rest; `--atomic` is the
    // promise that the rest doesn't get applied either.
    let rejected_atomically = atomic && updates.iter().any(|update| update.mode.is_rejected());

    // ```c
    // if (oideq(&ref->old_oid, &ref->new_oid)) {
    //         if (verbosity > 0)
    //                 format_display(display_buffer, '=', _("[up to date]"), NULL,
    //                                remote, pretty_ref, summary_width);
    //         return 0;
    // }
    // ```
    //
    // (`update_local_ref()`, builtin/fetch.c:906-911.) A ref that already has the value queues
    // nothing, and neither does a rejected one, so only the updates that move a ref enter the
    // transaction. They enter it in the order git queues them, behind `--atomic`'s deletions.
    let mut queued: Vec<usize> = updates
        .iter()
        .filter(|update| matches!(update.mode, Mode::New | Mode::FastForward | Mode::Forced))
        .filter_map(|update| update.edit_index)
        .collect();
    queued.sort_by_key(|&index| queue.order.get(&edits[index].name).copied().unwrap_or(u32::MAX));
    let mut rejections = Vec::new();
    let mut transaction_error = None;
    let mut transaction = queue.prune;
    let pruned = transaction.len();
    transaction.extend(queued.iter().map(|&index| edits[index].clone()));

    match dry_run {
        // `do_fetch()` aborts the transaction `store_updated_refs()` filled and never prepared
        // (builtin/fetch.c:2140-2147), and `ref_transaction_abort()` runs the hook at `aborted`
        // over what it holds all the same (refs.c:2732-2756).
        fetch::DryRun::No if rejected_atomically => {
            let mut lines = Vec::new();
            for edit in &transaction {
                gix_ref::file::transaction::edit_hook_line(&mut lines, repo.object_hash(), edit, false);
            }
            gix_ref::file::run_transaction_hook(&repo.refs, "aborted", &lines);
        }
        // ```c
        // string_list_sort(&transaction->refnames);
        // if (ref_update_reject_duplicates(&transaction->refnames, err))
        //         return REF_TRANSACTION_ERROR_GENERIC;
        // ```
        //
        // (`ref_transaction_prepare()`, refs.c:2708-2710, ahead of the `preparing` hook.)
        // `--atomic --prune` queues a stale ref's deletion and the update of the same ref
        // in one transaction (builtin/fetch.c:2020-2040), which the commit refuses as a
        // whole; `commit_ref_transaction()` frees it without the `aborted` hook (:1883-1903).
        fetch::DryRun::No if atomic && duplicate_refname(&transaction).is_some() => {
            let name = duplicate_refname(&transaction).expect("checked by the guard");
            transaction_error = Some((
                gix_ref::file::transaction::ErrorKind::Generic,
                format!("multiple updates for ref '{name}' not allowed").into(),
            ));
        }
        fetch::DryRun::No => {
            let _span = gix_trace::detail!("apply", edits = transaction.len());
            let (file_lock_fail, packed_refs_lock_fail) = repo
                .config
                .lock_timeout()
                .map_err(crate::reference::edit::Error::from)?;
            let mut builder = repo.refs.transaction().packed_refs(match write_packed_refs {
                fetch::WritePackedRefs::Only => {
                    gix_ref::file::transaction::PackedRefs::DeletionsAndNonSymbolicUpdatesRemoveLooseSourceReference(
                        Box::new(&repo.objects),
                    )
                }
                fetch::WritePackedRefs::Never => gix_ref::file::transaction::PackedRefs::DeletionsOnly,
            });
            // Without `--atomic` the transaction is `REF_TRANSACTION_ALLOW_FAILURE`
            // (builtin/fetch.c:2056-2063): an update the store refuses is dropped and
            // reported by `commit_ref_transaction()` (:1878-1904), the rest is written.
            if !atomic {
                builder = builder.allow_failure();
            }
            match builder.prepare(transaction, file_lock_fail, packed_refs_lock_fail) {
                Ok(prepared) => {
                    rejections = prepared.rejections().to_vec();
                    let committer = repo.committer().transpose().map_err(|err| {
                        update::Error::EditReferences(crate::reference::edit::Error::ParseCommitterTime(err))
                    })?;
                    let applied = prepared
                        .commit(committer)
                        .map_err(crate::reference::edit::Error::from)?;
                    // The committed edits keep the transaction's order, the refused ones left out.
                    let refused: std::collections::HashSet<&gix_ref::bstr::BStr> =
                        rejections.iter().map(|r| r.refname.as_ref()).collect();
                    let written: Vec<usize> = queued
                        .into_iter()
                        .filter(|&index| !refused.contains(edits[index].name.as_bstr()))
                        .collect();
                    for (index, edit) in written.into_iter().zip(applied.into_iter().skip(pruned)) {
                        edits[index] = edit;
                    }
                }
                // `--atomic`: `commit_ref_transaction()` fails as a whole, and `do_fetch()`
                // reports the store's text once the summary is out (:2101-2110, :2195-2200).
                Err(gix_ref::file::transaction::prepare::Error::Reftable { kind, message }) if atomic => {
                    transaction_error = Some((kind, message));
                }
                Err(err) => return Err(crate::reference::edit::Error::from(err).into()),
            }
        }
        fetch::DryRun::Yes => {}
    }

    Ok(update::Outcome {
        edits,
        updates,
        rejected_atomically,
        rejections,
        transaction_error,
    })
}

/// `ref_update_reject_duplicates()` (refs.c:2574-2596): the first name that the sorted list of
/// the transaction's refnames holds twice.
fn duplicate_refname(transaction: &[RefEdit]) -> Option<gix_ref::FullName> {
    let mut names: Vec<&gix_ref::FullName> = transaction.iter().map(|edit| &edit.name).collect();
    names.sort();
    names.windows(2).find(|pair| pair[0] == pair[1]).map(|pair| pair[1].clone())
}

/// Figure out if target of `edit` points to a reference that doesn't exist in `repo` and won't exist as it's not in any of `edits`.
/// If so, return true.
fn update_needs_adjustment_as_edits_symbolic_target_is_missing(
    edit: &RefEdit,
    repo: &Repository,
    edits: &[RefEdit],
) -> bool {
    match edit.change.new_value().expect("here we need a symlink") {
        TargetRef::Object(_) => unreachable!("BUG: we already know it's symbolic"),
        TargetRef::Symbolic(new_target_ref) => {
            match &edit.change {
                Change::Update { expected, .. } => match expected {
                    PreviousValue::MustExistAndMatch(current_target) => {
                        if let Target::Symbolic(current_target_name) = current_target {
                            if current_target_name.as_ref() == new_target_ref {
                                return false; // no-op are always fine
                            }
                            let current_is_unborn = repo.refs.try_find(current_target_name).ok().flatten().is_none();
                            if current_is_unborn {
                                return false;
                            }
                        }
                    }
                    PreviousValue::ExistingMustMatch(_) => return false, // this means the ref doesn't exist locally, so we can create unborn refs anyway
                    _ => {
                        unreachable!("BUG: we don't do that here")
                    }
                },
                Change::Delete { .. } => {
                    unreachable!("we don't ever delete here")
                }
            }
            let target_ref_exists_locally = repo.refs.try_find(new_target_ref).ok().flatten().is_some();
            if target_ref_exists_locally {
                return false;
            }

            let target_ref_will_be_created = edits.iter().any(|edit| edit.name.as_ref() == new_target_ref);
            !target_ref_will_be_created
        }
    }
}

/// Convert the remote source into the value to write locally.
///
/// Born symbolic remote refs are written as direct refs to the advertised target object id.
/// Unborn remote refs remain symbolic as there is no object id to write.
fn new_value_by_remote(remote: &Source) -> Result<Target, update::Error> {
    let remote_id = remote.as_id();
    Ok(
        if let Source::Ref(
            gix_protocol::handshake::Ref::Symbolic { target, .. } | gix_protocol::handshake::Ref::Unborn { target, .. },
        ) = &remote
        {
            match remote_id {
                Some(desired_id) => Target::Object(desired_id.to_owned()),
                // Unborn branches we create as such, with the location they point to on the remote which helps mirroring.
                None => Target::Symbolic(target.try_into()?),
            }
        } else {
            Target::Object(remote_id.expect("unborn case handled earlier").to_owned())
        },
    )
}

fn insert_head(
    head: Option<crate::Head<'_>>,
    out: &mut BTreeMap<gix_ref::FullName, Vec<PathBuf>>,
) -> Result<(), update::Error> {
    if let Some((head, wd)) = head.and_then(|head| head.repo.workdir().map(|wd| (head, wd))) {
        out.entry("HEAD".try_into().expect("valid"))
            .or_default()
            .push(wd.to_owned());
        let mut ref_chain = Vec::new();
        let mut cursor = head.try_into_referent();
        while let Some(ref_) = cursor {
            ref_chain.push(ref_.name().to_owned());
            cursor = ref_.follow().transpose()?;
        }
        for name in ref_chain {
            out.entry(name).or_default().push(wd.to_owned());
        }
    }
    Ok(())
}

fn worktree_branches(repo: &Repository) -> Result<BTreeMap<gix_ref::FullName, Vec<PathBuf>>, update::Error> {
    let mut map = BTreeMap::new();
    insert_head(repo.head().ok(), &mut map)?;
    for proxy in repo.worktrees()? {
        let repo = proxy.into_repo_with_possibly_inaccessible_worktree()?;
        insert_head(repo.head().ok(), &mut map)?;
    }
    Ok(map)
}

#[cfg(test)]
mod tests;
