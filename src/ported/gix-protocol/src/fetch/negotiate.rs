//! A modules with primitives to perform negotiation as part of a fetch operation.
//!
//! The functions provided are called in a certain order:
//!
//! 1. [`mark_complete_and_common_ref()`] - initialize the [`negotiator`](gix_negotiate::Negotiator) with all state known on the remote.
//! 2. [`add_wants()`] is called if the call at 1) returned [`Action::MustNegotiate`].
//! 3. [`one_round()`] is called for each negotiation round, providing information if the negotiation is done.
use std::borrow::Cow;

use gix_date::SecondsSinceUnixEpoch;
use gix_negotiate::Flags;
use gix_ref::file::ReferenceExt;

use crate::fetch::{RefMap, Shallow, Tags, refmap};

type Queue = gix_revwalk::PriorityQueue<SecondsSinceUnixEpoch, gix_hash::ObjectId>;

/// The error returned during [`one_round()`] or [`mark_complete_and_common_ref()`].
#[derive(Debug, thiserror::Error)]
#[expect(missing_docs)]
pub enum Error {
    #[error("We were unable to figure out what objects the server should send after {rounds} round(s)")]
    NegotiationFailed { rounds: usize },
    #[error(transparent)]
    LookupCommitInGraph(#[from] gix_revwalk::graph::get_or_insert_default::Error),
    #[error(transparent)]
    OpenPackedRefsBuffer(#[from] gix_ref::packed::buffer::open::Error),
    #[error(transparent)]
    IO(#[from] std::io::Error),
    #[error(transparent)]
    InitRefIter(#[from] gix_ref::file::iter::loose_then_packed::Error),
    #[error(transparent)]
    PeelToId(#[from] gix_ref::peel::to_id::Error),
    #[error(transparent)]
    AlternateRefsAndObjects(Box<dyn std::error::Error + Send + Sync + 'static>),
}

/// Determines what should be done after [preparing the commit-graph for negotiation](mark_complete_and_common_ref).
#[must_use]
#[derive(Debug, Clone)]
pub enum Action {
    /// None of the remote refs moved compared to our last recorded state (via tracking refs), so there is nothing to do at all,
    /// not even a ref update.
    NoChange,
    /// Don't negotiate, don't fetch the pack, skip right to updating the references.
    ///
    /// This happens if we already have all local objects even though the server seems to have changed.
    SkipToRefUpdate,
    /// We can't know for sure if fetching *is not* needed, so we go ahead and negotiate.
    MustNegotiate {
        /// Each `ref_map.mapping` has a slot here which is `true` if we have the object the remote ref points to, locally.
        remote_ref_target_known: Vec<bool>,
    },
}

/// Which local commits seed the negotiation, and which are claimed as `have` no matter what the
/// algorithm picks.
///
/// This is git's `--negotiation-restrict` (alias `--negotiation-tip`) and `--negotiation-include`,
/// carried in `fetch_pack_args::negotiation_tips` and consulted by `mark_tips()` in `fetch-pack.c`.
#[derive(Debug, Clone, Default)]
pub struct Restrictions {
    /// If `Some`, seed the negotiator with exactly these commits instead of every local ref.
    ///
    /// `mark_tips()` returns right after walking `negotiation_tips` when they are present, so a ref
    /// that isn't among them contributes no `have` of its own. It still takes part in the `COMPLETE`
    /// marking, which happens over all refs either way.
    ///
    /// An empty `Vec` is meaningful: it seeds the negotiator with nothing at all.
    pub tips: Option<Vec<gix_hash::ObjectId>>,
    /// Commits that are sent as `have` with every request, whatever the algorithm selects.
    ///
    /// They are marked common when the negotiator is seeded, so it neither offers them itself nor
    /// walks past them into their ancestry.
    pub always_have: Vec<gix_hash::ObjectId>,
}

/// Key information about each round in the pack-negotiation, as produced by [`one_round()`].
#[derive(Debug, Clone, Copy)]
pub struct Round {
    /// The amount of `HAVE` lines sent this round.
    ///
    /// Each `HAVE` is an object that we tell the server about which would acknowledge each one it has as well.
    pub haves_sent: usize,
    /// A total counter, over all previous rounds, indicating how many `HAVE`s we sent without seeing a single acknowledgement,
    /// i.e. the indication of a common object.
    ///
    /// This number maybe zero or be lower compared to the previous round if we have received at least one acknowledgement.
    pub in_vain: usize,
    /// The amount of haves we should send in this round.
    ///
    /// If the value is lower than `haves_sent` (the `HAVE` lines actually sent), the negotiation algorithm has run out of options
    /// which typically indicates the end of the negotiation phase.
    pub haves_to_send: usize,
    /// If `true`, the server reported, as response to our previous `HAVE`s, that at least one of them is in common by acknowledging it.
    ///
    /// This may also lead to the server responding with a pack.
    pub previous_response_had_at_least_one_in_common: bool,
}

/// This function is modeled after the similarly named one in the git codebase to mark known refs in a commit-graph.
///
/// It to do the following:
///
/// * figure out all advertised refs on the remote *that we already have* and keep track of the oldest one as cutoff date.
/// * mark all of our own refs as tips for a traversal.
/// * mark all their parents, recursively, up to (and including) the cutoff date up to which we have seen the servers commit that we have.
/// * pass all known-to-be-common-with-remote commits to the negotiator as common commits.
///
/// This is done so that we already find the most recent common commits, even if we are ahead, which is *potentially* better than
/// what we would get if we would rely on tracking refs alone, particularly if one wouldn't trust the tracking refs for some reason.
///
/// Note that git doesn't trust its own tracking refs as the server *might* have changed completely, for instance by force-pushing, so
/// marking our local tracking refs as known is something that's actually not proven to be correct so it's not done.
///
/// Additionally, it does what's done in `transport.c` and we check if a fetch is actually needed as at least one advertised ref changed.
///
/// Finally, we also mark tips in the `negotiator` in one go to avoid traversing all refs twice, since we naturally encounter all tips during
/// our own walk.
///
/// Return whether we should negotiate, along with a queue for later use.
///
/// # Parameters
///
/// * `objects`
///     - Access to the object database. *Note* that the `exists()` calls must not trigger a refresh of the ODB packs as plenty of them might fail, i.e. find on object.
/// * `refs`
///     - Access to the git references database.
/// * `alternates`
///     - A function that returns an iterator over `(refs, objects)` for each alternate repository, to assure all known objects are added also according to their tips.
/// * `negotiator`
///     - The implementation that performs the negotiation later, i.e. prepare wants and haves.
/// * `graph`
///     - The commit-graph for use by the `negotiator` - we populate it with tips to initialize the graph traversal.
/// * `ref_map`
///     - The references known on the remote, as previously obtained with [`crate::Handshake::prepare_lsrefs_or_extract_refmap()`].
/// * `shallow`
///     - How to deal with shallow repositories. It does affect how negotiations are performed.
/// * `mapping_is_ignored`
///     - `f(mapping) -> bool` returns `true` if the given mapping should not participate in change tracking.
///     - [`make_refmapping_ignore_predicate()`] is a typical implementation for this.
/// * `is_connected`
///     - Whether everything the given ids reach is present, the walk git's `check_exist_and_connected()` makes
///       before it decides that no transfer is needed (builtin/fetch.c:1389-1426). It is asked only once every
///       wanted id is known to exist.
/// * `restrictions`
///     - Which commits seed the negotiator, and which are always claimed as `have`.
#[expect(clippy::too_many_arguments)]
pub fn mark_complete_and_common_ref<Out, F, E>(
    objects: &(impl gix_object::Find + gix_object::FindHeader + gix_object::Exists),
    refs: &gix_ref::file::Store,
    alternates: impl FnOnce() -> Result<Out, E>,
    negotiator: &mut dyn gix_negotiate::Negotiator,
    graph: &mut gix_negotiate::Graph<'_, '_>,
    ref_map: &RefMap,
    shallow: &Shallow,
    mapping_is_ignored: impl Fn(&refmap::Mapping) -> bool,
    is_connected: impl FnOnce(&[gix_hash::ObjectId]) -> bool,
    restrictions: &Restrictions,
) -> Result<Action, Error>
where
    E: Into<Box<dyn std::error::Error + Send + Sync + 'static>>,
    Out: Iterator<Item = (gix_ref::file::Store, F)>,
    F: gix_object::Find,
{
    let _span = gix_trace::detail!("mark_complete_and_common_ref", mappings = ref_map.mappings.len());
    if ref_map.mappings.is_empty() {
        return Ok(Action::NoChange);
    }
    if let Shallow::Deepen(0) = shallow {
        // Avoid deepening (relative) with zero as it seems to upset the server. Git also doesn't actually
        // perform the negotiation for some reason (couldn't find it in code).
        return Ok(Action::NoChange);
    }
    if let Some(refmap::Mapping {
        remote: refmap::Source::Ref(crate::handshake::Ref::Unborn { .. }),
        ..
    }) = ref_map.mappings.last().filter(|_| ref_map.mappings.len() == 1)
    {
        // There is only an unborn branch, as the remote has an empty repository. This means there is nothing to do except for
        // possibly reproducing the unborn branch locally.
        return Ok(Action::SkipToRefUpdate);
    }

    // Compute the cut-off date by checking which of the refs advertised (and matched in refspecs) by the remote we have,
    // and keep the oldest one.
    let mut cutoff_date = None::<SecondsSinceUnixEpoch>;
    let mut num_mappings_with_change = 0;
    let mut remote_ref_target_known: Vec<bool> = std::iter::repeat_n(false, ref_map.mappings.len()).collect();
    let mut remote_ref_included: Vec<bool> = std::iter::repeat_n(false, ref_map.mappings.len()).collect();

    for (mapping_idx, mapping) in ref_map.mappings.iter().enumerate() {
        let want_id = mapping.remote.as_id();
        let have_id = mapping.local.as_ref().and_then(|name| {
            // this is the only time git uses the peer-id.
            let r = refs.find(name).ok()?;
            r.target.try_id().map(ToOwned::to_owned)
        });

        // Even for ignored mappings we want to know if the `want` is already present locally, so skip nothing else.
        if !mapping_is_ignored(mapping) {
            remote_ref_included[mapping_idx] = true;
            // Like git, we don't let known unchanged mappings participate in the tree traversal
            if want_id.zip(have_id).is_none_or(|(want, have)| want != have) {
                num_mappings_with_change += 1;
            }
        }

        if let Some(commit) = want_id
            .and_then(|id| graph.get_or_insert_commit(id.into(), |_| {}).transpose())
            .transpose()?
        {
            remote_ref_target_known[mapping_idx] = true;
            cutoff_date = cutoff_date.unwrap_or_default().max(commit.commit_time).into();
        } else if want_id.is_some_and(|maybe_annotated_tag| objects.exists(maybe_annotated_tag)) {
            remote_ref_target_known[mapping_idx] = true;
        }
    }

    if matches!(shallow, Shallow::NoChange) {
        if num_mappings_with_change == 0 {
            return Ok(Action::NoChange);
        }
        let all_exist = remote_ref_target_known
            .iter()
            .zip(&remote_ref_included)
            .all(|(known, included)| *known || !included);
        if all_exist {
            let wanted: Vec<_> = ref_map
                .mappings
                .iter()
                .zip(&remote_ref_included)
                .filter_map(|(m, included)| included.then(|| m.remote.as_id().map(ToOwned::to_owned)).flatten())
                .collect();
            if is_connected(&wanted) {
                return Ok(Action::SkipToRefUpdate);
            }
        }
    }

    // Color our commits as complete as identified by references, but only when not deepening:
    // `mark_complete_and_common_ref()` runs `mark_complete_oid()` over every ref, the alternates'
    // `mark_alternate_complete()` and `mark_recent_complete_commits()` under `if (!args->deepen)`
    // (fetch-pack.c:838-848), `args->deepen` being any of `--depth`, `--shallow-since` or
    // `--shallow-exclude` (fetch-pack.c:1169-1170, :1741-1742). A deepening fetch therefore has
    // nothing COMPLETE: no advertised ref becomes a COMMON_REF and every local ref's history goes
    // out as `have`s, while `mark_tips()` still seeds the negotiator with the same tips.
    let deepen = !matches!(shallow, Shallow::NoChange);
    let mark = if deepen { Flags::empty() } else { Flags::COMPLETE };
    let mut queue = Queue::new();
    mark_all_refs_in_repo(refs, objects, graph, &mut queue, mark)?;
    // git seeds the negotiator with the tips of every alternate in `find_common()`, one line after
    // `mark_tips()` and outside its `negotiation_tips` early return, so they stay tips even when
    // `--negotiation-restrict` replaced our own. They still take part in the cut-off walk below.
    let mut alternate_tips = Vec::new();
    for (alt_refs, alt_objs) in alternates().map_err(|err| Error::AlternateRefsAndObjects(err.into()))? {
        alternate_tips.extend(mark_all_refs_in_repo(
            &alt_refs,
            &alt_objs,
            graph,
            &mut queue,
            mark,
        )?);
    }
    // Keep track of the tips, which happen to be on our queue right, before we traverse the graph with cutoff.
    let tips = if let Some(cutoff) = cutoff_date.filter(|_| !deepen) {
        let tips = Cow::Owned(queue.clone());
        // color all their parents up to the cutoff date, the oldest commit we know the server has.
        mark_recent_complete_commits(&mut queue, graph, cutoff)?;
        tips
    } else {
        Cow::Borrowed(&queue)
    };

    gix_trace::detail!("mark known_common").into_scope(|| -> Result<_, Error> {
        // "Mark all complete remote refs as common refs" (fetch-pack.c:851-863): every ref the
        // server advertised, not only the ones a refspec maps, in the name order `sort_ref_list()`
        // left them in (fetch-pack.c:1155, :1747). `deref_without_lazy_fetch(oid, 0)` peels an
        // annotated tag we hold down to its commit (fetch-pack.c:136-178), so a tag such as
        // `refs/tags/v1` makes its commit a COMMON_REF, whose ancestors then never go out as `have`.
        let mut remote_refs: Vec<_> = ref_map.remote_refs.iter().map(|r| r.unpack()).collect();
        remote_refs.sort_by(|a, b| a.0.cmp(b.0));
        let mut buf = Vec::new();
        for (_name, old_oid, _peeled) in remote_refs {
            let Some(commit_id) = old_oid.and_then(|id| deref_tags(objects, id.to_owned(), &mut buf)) else {
                continue;
            };
            if graph
                .get(&commit_id)
                .is_some_and(|c| c.data.flags.contains(Flags::COMPLETE))
            {
                negotiator.known_common(commit_id, graph)?;
            }
        }
        Ok(())
    })?;

    // An object that is merely present says nothing about its ancestry - a fetch whose refs were refused
    // leaves its pack behind. `find_common()` and `everything_local()` (fetch-pack.c:396-399, :879-892)
    // leave a ref out of the wants only when its object is COMPLETE, i.e. a local ref reaches it.
    if !deepen {
        let mut complete_tags = None;
        for (mapping, known) in ref_map.mappings.iter().zip(&mut remote_ref_target_known) {
            let Some(id) = mapping.remote.as_id().filter(|_| *known) else {
                continue;
            };
            *known = match graph.get(id) {
                Some(commit) => commit.data.flags.contains(Flags::COMPLETE),
                None => {
                    if complete_tags.is_none() {
                        complete_tags = Some(tags_named_by_refs(refs, objects)?);
                    }
                    complete_tags.as_ref().is_some_and(|tags| tags.contains(id))
                }
            };
        }
    }

    // As negotiators currently may rely on getting `known_common` calls first and tips after, we adhere to that which is the only
    // reason we cached the set of tips.
    gix_trace::detail!("mark tips", num_tips = tips.len()).into_scope(|| -> Result<_, Error> {
        match restrictions.tips.as_deref() {
            // git's `mark_tips()` walks `negotiation_tips` and returns, so no other local ref becomes
            // a starting point for the `have` walk.
            Some(only) => {
                for id in only {
                    negotiator.add_tip(*id, graph)?;
                }
            }
            None => {
                for tip in tips.iter_unordered() {
                    negotiator.add_tip(*tip, graph)?;
                }
            }
        }
        for id in &alternate_tips {
            negotiator.add_tip(*id, graph)?;
        }
        // `--negotiation-include`: claimed common before the walk starts, which is what keeps the
        // algorithm from offering them a second time or descending into their ancestry. The `have`
        // lines themselves are written by `one_round()`, every round.
        for id in &restrictions.always_have {
            negotiator.in_common_with_remote(*id, graph)?;
        }
        Ok(())
    })?;

    Ok(Action::MustNegotiate {
        remote_ref_target_known,
    })
}

/// Create a predicate that checks if a refspec mapping should be ignored.
///
/// We want to ignore mappings during negotiation if they would be handled implicitly by the server, which is the case
/// when tags would be sent implicitly due to `Tags::Included`.
///
/// An implicit tag is only ignored when git's `find_non_local_tags()` (builtin/fetch.c:355-406) would not have
/// put it in the ref map: that keeps a tag whose object, or the object it peels to, is already in `objects` or
/// is the target of another mapping being fetched. Such a tag is then wanted like any other ref, which is how an
/// annotated tag created upstream on a commit this repository already has reaches it — `include-tag` alone
/// never sends it, since the commit is not in the pack.
pub fn make_refmapping_ignore_predicate<'a>(
    fetch_tags: Tags,
    ref_map: &'a RefMap,
    objects: &'a impl gix_object::Exists,
    refs: &'a gix_ref::file::Store,
) -> impl Fn(&refmap::Mapping) -> bool + 'a {
    // With included tags, we have to keep mappings of tags to handle them later when updating refs, but we don't want to
    // explicitly `want` them as the server will determine by itself which tags are pointing to a commit it wants to send.
    // If we would not exclude implicit tag mappings like this, we would get too much of the graph.
    let tag_refspec_to_ignore = matches!(fetch_tags, Tags::Included)
        .then(|| fetch_tags.to_refspec())
        .flatten();
    let is_implicit_tag = move |mapping: &refmap::Mapping| {
        tag_refspec_to_ignore.is_some_and(|tag_spec| {
            mapping
                .spec_index
                .implicit_index()
                .and_then(|idx| ref_map.extra_refspecs.get(idx))
                .is_some_and(|spec| spec.to_ref() == tag_spec)
        })
    };
    // `create_fetch_oidset()`: what the rest of the ref map is fetching.
    let fetch_oids: std::collections::HashSet<gix_hash::ObjectId> = ref_map
        .mappings
        .iter()
        .filter(|m| !is_implicit_tag(m))
        .filter_map(|m| m.remote.as_id().map(ToOwned::to_owned))
        .collect();
    let reachable = move |id: &gix_hash::oid| objects.exists(id) || fetch_oids.contains(id);
    move |mapping| {
        if !is_implicit_tag(mapping) {
            return false;
        }
        // "skip duplicates and refs that we already have" (builtin/fetch.c:389-392): a tag
        // this repository already has under the same name is never proposed.
        if mapping
            .remote
            .as_name()
            .is_some_and(|name| refs.try_find(name).ok().flatten().is_some())
        {
            return true;
        }
        let followed = match &mapping.remote {
            refmap::Source::Ref(crate::handshake::Ref::Peeled { tag, object, .. }) => {
                reachable(tag) || reachable(object)
            }
            other => other.as_id().is_some_and(&reachable),
        };
        !followed
    }
}

/// Where the remote ref of `mapping` sat in the server's advertisement, or [`usize::MAX`] if it was never
/// advertised.
///
/// The latter are the refspecs that named an object id the server did not offer: git's `filter_refs()` moves
/// them past every advertised ref rather than dropping them, so they are wanted last.
fn advertised_position(ref_map: &RefMap, mapping: &refmap::Mapping) -> usize {
    mapping
        .remote
        .as_name()
        .and_then(|name| ref_map.remote_refs.iter().position(|r| r.unpack().0 == name))
        .unwrap_or(usize::MAX)
}

/// Add all 'wants' to `arguments` once it's known negotiation is necessary.
///
/// This is a call to be made when [`mark_complete_and_common_ref()`] returned [`Action::MustNegotiate`].
/// That variant also contains the `remote_ref_target_known` field which is supposed to be passed here.
///
/// * `refs` is the local reference store, whose values decide which mappings are already up to date.
/// * `ref_map` is the state of refs as known on the remote.
/// * `shallow` defines if the history should be shallow.
/// * `mapping_is_ignored` is typically initialized with [`make_refmapping_ignore_predicate`].
///
/// Returns `true` if at least one [want](crate::fetch::Arguments::want()) was added, or `false` otherwise.
/// Note that not adding a single want can make the remote hang, so it's avoided on the client side by ending the fetch operation.
pub fn add_wants(
    arguments: &mut crate::fetch::Arguments,
    refs: &gix_ref::file::Store,
    ref_map: &RefMap,
    remote_ref_target_known: &[bool],
    shallow: &Shallow,
    mapping_is_ignored: impl Fn(&refmap::Mapping) -> bool,
) -> bool {
    // When using shallow, we can't exclude `wants` as the remote won't send anything then. Thus, we have to resend everything
    // we have as want instead to get exactly the same graph, but possibly deepened.
    let is_shallow = !matches!(shallow, Shallow::NoChange);
    let mut has_want = false;
    let mut wants: Vec<&refmap::Mapping> = ref_map
        .mappings
        .iter()
        .zip(remote_ref_target_known)
        .filter_map(|(m, known)| (is_shallow || !*known).then_some(m))
        .filter(|m| !mapping_is_ignored(m))
        .collect();
    // The name a mapping's remote ref goes by: `remove_duplicates_in_refs()` and `add_wants()` below
    // take an exact object id as its own hex.
    let name_of = |m: &refmap::Mapping| match m.remote.as_name() {
        Some(name) => Some(name.to_owned()),
        None => m.remote.as_id().map(|id| bstr::BString::from(id.to_hex().to_string())),
    };
    // `transport_fetch_refs()` (transport.c:1646-1668) hands fetch-pack only the refs whose local
    // counterpart does not already hold the advertised object, and every ref only when that leaves
    // none, as when a shallow repository is deepened. A deepening fetch marks nothing COMPLETE
    // (fetch-pack.c:838), so this is what keeps an unchanged ref out of its wants. git's ref map
    // holds a remote ref once where several mappings name it (`add_merge_config()` skips a ref
    // already there, builtin/fetch.c:237-247, and `ref_remove_duplicates()`), so the first mapping
    // of each name, in refspec order, stands for it.
    let up_to_date = |m: &refmap::Mapping| {
        let (Some(local), Some(remote)) = (m.local.as_ref(), m.remote.as_id()) else {
            return false;
        };
        !remote.is_null()
            && refs
                .find(local)
                .ok()
                .and_then(|r| r.target.try_id().map(ToOwned::to_owned))
                .is_some_and(|local_id| local_id == remote)
    };
    let mut first_of_name = std::collections::HashMap::new();
    for m in &wants {
        first_of_name.entry(name_of(m)).or_insert(*m);
    }
    let changed = |m: &refmap::Mapping| !up_to_date(first_of_name[&name_of(m)]);
    if wants.iter().any(|m| changed(m)) {
        wants.retain(|m| changed(m));
    }
    // git's want list is not refspec-major but advertisement-major: `filter_refs()` (`fetch-pack.c`) walks the
    // ref list exactly as the server advertised it, keeps the entries a sought refspec matched, and only then
    // appends the sought entries that were never advertised. Our mappings come out of `gix_refspec::MatchGroup`
    // spec-major instead, so a later refspec's ref would otherwise be wanted before an earlier-advertised one —
    // `HEAD` is appended as the last refspec of a clone yet advertised first. The server keeps `want` order
    // verbatim and feeds it to `pack-objects`, so the difference is visible in the pack it writes back.
    wants.sort_by_key(|m| advertised_position(ref_map, m));
    // The same remote ref can be reached by more than one mapping — an explicit refspec and the opportunistic
    // one that derives its tracking ref both point at it. `fetch_pack()` drops the repeats by ref name with
    // `remove_duplicates_in_refs()` (fetch-pack.c:2009-2028, :2163), an exact object id being sought under its
    // hex as the name, and nothing else: two refs at the same commit, a clone's `HEAD` and the branch it
    // points at, are each wanted (fetch-pack.c:380-428, `add_wants()` at :1302-1330).
    let mut sent = std::collections::HashSet::new();
    for want in wants {
        let id_on_remote = want.remote.as_id();
        let Some(name) = name_of(want) else { continue };
        if !sent.insert(name) {
            continue;
        }
        if !arguments.can_use_ref_in_want() || matches!(want.remote, refmap::Source::ObjectId(_)) {
            if let Some(id) = id_on_remote {
                arguments.want(id);
                has_want = true;
            }
        } else {
            let name = want
                .remote
                .as_name()
                .expect("name available if this isn't an object id");
            arguments.want_ref(name);
            has_want = true;
        }
    }
    has_want
}

/// Follow `id` through annotated tags held in `objects`, as `deref_without_lazy_fetch()` does
/// (fetch-pack.c:153-172): `None` when an object on the way is missing locally, otherwise the first
/// object that is not a tag. Whether that is a commit is left to the caller's graph lookup.
fn deref_tags(
    objects: &impl gix_object::Find,
    mut id: gix_hash::ObjectId,
    buf: &mut Vec<u8>,
) -> Option<gix_hash::ObjectId> {
    loop {
        let data = objects.try_find(&id, buf).ok()??;
        match data.try_into_tag_iter() {
            Some(tag) => id = tag.target_id().ok()?,
            None => return Some(id),
        }
    }
}

/// The tags `mark_complete_oid()` marks COMPLETE: every tag object on the way from a local ref to what it
/// peels to (fetch-pack.c:157-166).
fn tags_named_by_refs(
    store: &gix_ref::file::Store,
    objects: &impl gix_object::Find,
) -> Result<std::collections::HashSet<gix_hash::ObjectId>, Error> {
    let mut tags = std::collections::HashSet::new();
    let mut buf = Vec::new();
    for local_ref in store.iter()?.all()? {
        let Some(mut id) = local_ref?.target.try_id().map(ToOwned::to_owned) else {
            continue;
        };
        while let Ok(Some(data)) = objects.try_find(&id, &mut buf) {
            let Some(Ok(target)) = data.try_into_tag_iter().map(|tag| tag.target_id()) else {
                break;
            };
            if !tags.insert(id) {
                break;
            }
            id = target;
        }
    }
    Ok(tags)
}

/// Remove all commits that are more recent than the cut-off, which is the commit time of the oldest common commit we have with the server.
fn mark_recent_complete_commits(
    queue: &mut Queue,
    graph: &mut gix_negotiate::Graph<'_, '_>,
    cutoff: SecondsSinceUnixEpoch,
) -> Result<(), Error> {
    let _span = gix_trace::detail!("mark_recent_complete", queue_len = queue.len());
    while let Some(id) = queue
        .peek()
        .and_then(|(commit_time, id)| (commit_time >= &cutoff).then_some(*id))
    {
        queue.pop_value();
        let commit = graph.get(&id).expect("definitely set when adding tips or parents");
        for parent_id in commit.parents.clone() {
            let mut was_complete = false;
            if let Some(parent) = graph
                .get_or_insert_commit(parent_id, |md| {
                    was_complete = md.flags.contains(Flags::COMPLETE);
                    md.flags |= Flags::COMPLETE;
                })?
                .filter(|_| !was_complete)
            {
                queue.insert(parent.commit_time, parent_id);
            }
        }
    }
    Ok(())
}

/// Mark every ref tip in `store` with `mark`, push the newly marked ones onto `queue`, and return
/// the ids of all tips seen — including the ones already marked, as they are tips all the same.
fn mark_all_refs_in_repo(
    store: &gix_ref::file::Store,
    objects: &impl gix_object::Find,
    graph: &mut gix_negotiate::Graph<'_, '_>,
    queue: &mut Queue,
    mark: Flags,
) -> Result<Vec<gix_hash::ObjectId>, Error> {
    let _span = gix_trace::detail!("mark_all_refs");
    let mut tips = Vec::new();
    for local_ref in store.iter()?.all()? {
        let mut local_ref = local_ref?;
        let id = match local_ref.peel_to_id_packed(store, objects, store.cached_packed_buffer()?.as_ref().map(|b| &***b))
        {
            Ok(id) => id,
            // A symbolic ref whose target is gone resolves to nothing, and git's
            // `for_each_ref()` omits such broken refs — so negotiation never sees
            // one and the fetch is unaffected. The common case is a
            // `refs/remotes/<remote>/HEAD` left pointing at a default branch that
            // has since been renamed; failing the whole fetch over it strands the
            // repository until someone re-points the symref by hand.
            Err(gix_ref::peel::to_id::Error::FollowToObject(gix_ref::peel::to_object::Error::Follow(_))) => {
                continue
            }
            Err(err) => return Err(err.into()),
        };
        let mut is_complete = false;
        if let Some(commit) = graph
            .get_or_insert_commit(id, |md| {
                is_complete = md.flags.contains(Flags::COMPLETE);
                md.flags |= mark;
            })?
            .filter(|_| !is_complete)
        {
            queue.insert(commit.commit_time, id);
        }
        tips.push(id);
    }
    Ok(tips)
}

///
pub mod one_round {
    /// State to keep between individual [rounds](super::one_round()).
    #[derive(Clone, Debug)]
    pub struct State {
        /// The amount of haves to send the next round.
        /// It's initialized with the standard window size for negotations.
        pub haves_to_send: usize,
        /// Is turned `true` if the remote as confirmed any common commit so far.
        pub(super) seen_ack: bool,
        /// The amount of haves we have sent that didn't have a match on the remote.
        ///
        /// The higher this number, the more time was wasted.
        pub(super) in_vain: usize,
        /// Commits we have in common.
        ///
        /// Only set when we are stateless as we have to resend known common commits each round.
        pub(super) common_commits: Option<Vec<gix_hash::ObjectId>>,
    }

    impl State {
        /// Create a new instance.
        ///
        /// setting `connection_is_stateless` accordingly which affects the amount of haves to send.
        pub fn new(connection_is_stateless: bool) -> Self {
            State {
                haves_to_send: gix_negotiate::window_size(connection_is_stateless, None),
                seen_ack: false,
                in_vain: 0,
                common_commits: connection_is_stateless.then(Vec::new),
            }
        }
    }

    impl State {
        /// Return `true` if the transports connection is stateless.
        fn connection_is_stateless(&self) -> bool {
            self.common_commits.is_some()
        }
        pub(super) fn adjust_window_size(&mut self) {
            self.haves_to_send = gix_negotiate::window_size(self.connection_is_stateless(), Some(self.haves_to_send));
        }
    }
}

/// Prepare to negotiate a single round in the process of letting the remote know what we have, and have in common.
///
/// Note that this function only configures `arguments`, no IO is performed.
///
/// The operation is performed with `negotiator` and `graph`, sending the amount of `haves_to_send` after possibly
/// making the common commits (as sent by the remote) known to `negotiator` using `previous_response`, if this isn't the first round.
/// All [commits we have](crate::fetch::Arguments::have()) are added to `arguments` accordingly.
///
/// Returns information about this round, and `true` if we are done and should stop negotiating *after* the `arguments` have
/// been sent to the remote one last time.
///
/// `always_have` are git's `--negotiation-include` commits, written into every request ahead of the
/// ones the algorithm picked. They are not counted towards this round's `haves_sent`, as they say
/// nothing about whether the algorithm still has options left.
pub fn one_round(
    negotiator: &mut dyn gix_negotiate::Negotiator,
    graph: &mut gix_negotiate::Graph<'_, '_>,
    state: &mut one_round::State,
    arguments: &mut crate::fetch::Arguments,
    previous_response: Option<&crate::fetch::Response>,
    always_have: &[gix_hash::ObjectId],
) -> Result<(Round, bool), Error> {
    let mut seen_ack = false;
    if let Some(response) = previous_response {
        use crate::fetch::response::Acknowledgement;
        for ack in response.acknowledgements() {
            match ack {
                Acknowledgement::Common(id) => {
                    seen_ack = true;
                    negotiator.in_common_with_remote(*id, graph)?;
                    if let Some(common) = &mut state.common_commits {
                        common.push(*id);
                    }
                }
                Acknowledgement::Ready => {
                    // NOTE: In git, there is some logic dealing with whether to expect a DELIM or FLUSH package,
                    //       but we handle this with peeking.
                }
                Acknowledgement::Nak => {}
            }
        }
    }

    // `--negotiation-include` is unconditional, so these lead every request — including the last one,
    // which may carry nothing else but `done`.
    for id in always_have {
        arguments.have(id);
    }

    // `common` is set only if this is a stateless transport, and we repeat previously confirmed common commits as HAVE, because
    // we are not going to repeat them otherwise.
    if let Some(common) = &mut state.common_commits {
        for have_id in common {
            arguments.have(have_id);
        }
    }

    let mut haves_added = 0;
    for have_id in (0..state.haves_to_send).map_while(|_| negotiator.next_have(graph)) {
        arguments.have(have_id?);
        haves_added += 1;
    }
    // Note that we are differing from the git implementation, which does an extra-round of with no new haves sent at all.
    // For us, it seems better to just say we are done when we know we are done, as potentially additional acks won't affect the
    // queue of our implementation at all (so the negotiator won't come up with more haves next time either).
    if seen_ack {
        state.in_vain = 0;
    }
    state.seen_ack |= seen_ack;
    state.in_vain += haves_added;
    let round = Round {
        haves_sent: haves_added,
        in_vain: state.in_vain,
        haves_to_send: state.haves_to_send,
        previous_response_had_at_least_one_in_common: seen_ack,
    };
    let is_done = haves_added != state.haves_to_send || (state.seen_ack && state.in_vain >= 256);
    state.adjust_window_size();

    Ok((round, is_done))
}
