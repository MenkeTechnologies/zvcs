#[cfg(feature = "async-network-client")]
use gix_transport::client::async_io::Transport;
#[cfg(feature = "blocking-network-client")]
use gix_transport::client::blocking_io::Transport;

use crate::{
    Progress,
    bstr::BString,
    remote,
    remote::{
        Connection,
        connection::ConnectionDetached,
        fetch::{DryRun, RefMap},
        ref_map,
    },
};

mod error;
pub use error::{Error, PackStream};

///
pub mod shallow;
pub use shallow::Mode as ShallowUpdate;

use crate::remote::fetch::WritePackedRefs;

/// The way reflog messages should be composed whenever a ref is written with recent objects from a remote.
#[derive(Clone)]
pub enum RefLogMessage {
    /// Prefix the log with `action` and generate the typical suffix as `git` would.
    Prefixed {
        /// The action to use, like `fetch` or `pull`.
        action: String,
    },
    /// Control the entire message, using `message` verbatim.
    Override {
        /// The complete reflog message.
        message: BString,
    },
}

impl RefLogMessage {
    pub(crate) fn compose(&self, context: &str) -> BString {
        match self {
            RefLogMessage::Prefixed { action } => format!("{action}: {context}").into(),
            RefLogMessage::Override { message } => message.to_owned(),
        }
    }
}

/// The status of the repository after the fetch operation
#[derive(Debug, Clone)]
pub enum Status {
    /// Nothing changed as the remote didn't have anything new compared to our tracking branches, thus no pack was received
    /// and no new object was added.
    ///
    /// As we could determine that nothing changed without remote interaction, there was no negotiation at all.
    NoPackReceived {
        /// If `true`, we didn't receive a pack due to dry-run mode being enabled.
        dry_run: bool,
        /// Information about the pack negotiation phase if negotiation happened at all.
        ///
        /// It's possible that negotiation didn't have to happen as no reference of interest changed on the server.
        negotiate: Option<outcome::Negotiate>,
        /// However, depending on the refspecs, references might have been updated nonetheless to point to objects as
        /// reported by the remote.
        update_refs: refs::update::Outcome,
    },
    /// There was at least one tip with a new object which we received.
    Change {
        /// Information about the pack negotiation phase.
        negotiate: outcome::Negotiate,
        /// Information collected while writing the pack and its index.
        write_pack_bundle: gix_pack::bundle::write::Outcome,
        /// Information collected while updating references.
        update_refs: refs::update::Outcome,
    },
}

/// The outcome of receiving a pack via [`Prepare::receive()`].
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The result of the initial mapping of references, the prerequisite for any fetch.
    pub ref_map: RefMap,
    /// The outcome of the handshake with the server.
    pub handshake: gix_protocol::Handshake,
    /// The status of the operation to indicate what happened.
    pub status: Status,
    /// The mappings that were dropped because updating them would have required adopting a new
    /// shallow root, git's `REF_STATUS_REJECT_SHALLOW`.
    ///
    /// They are not part of [`ref_map`](Self::ref_map) anymore, matching how git skips such refs
    /// when reporting updates and when writing `FETCH_HEAD`. Callers are expected to warn about
    /// each of them, as `git fetch` does.
    pub rejected_shallow: Vec<gix_protocol::fetch::refmap::Mapping>,
}

/// Additional types related to the outcome of a fetch operation.
pub mod outcome {
    /// Information about the negotiation phase of a fetch.
    ///
    /// Note that negotiation can happen even if no pack is ultimately produced.
    #[derive(Default, Debug, Clone)]
    pub struct Negotiate {
        /// The negotiation graph indicating what kind of information 'the algorithm' collected in the end.
        pub graph: gix_negotiate::IdMap,
        /// Additional information for each round of negotiation.
        pub rounds: Vec<gix_protocol::fetch::negotiate::Round>,
    }
}

pub use gix_protocol::fetch::ProgressId;

///
pub mod prepare {
    /// The error returned by [`prepare_fetch()`][super::Connection::prepare_fetch()].
    #[derive(Debug, thiserror::Error)]
    #[expect(missing_docs)]
    pub enum Error {
        #[error("Cannot perform a meaningful fetch operation without any configured ref-specs")]
        MissingRefSpecs,
        #[error(transparent)]
        RefMap(#[from] crate::remote::ref_map::Error),
    }

    impl gix_protocol::transport::IsSpuriousError for Error {
        fn is_spurious(&self) -> bool {
            match self {
                Error::RefMap(err) => err.is_spurious(),
                _ => false,
            }
        }
    }
}

impl<'auth, 'repo, T> Connection<'_, 'auth, 'repo, T>
where
    T: Transport,
{
    /// Perform a handshake with the remote and obtain a ref-map with `options`, and from there one
    /// Note that at this point, the `transport` should already be configured using the [`transport_mut()`][Self::transport_mut()]
    /// method, as it will be consumed here.
    ///
    /// From there additional properties of the fetch can be adjusted to override the defaults that are configured via git-config.
    ///
    /// # Async Experimental
    ///
    /// Note that this implementation is currently limited correctly in blocking mode only as it relies on Drop semantics to close the connection
    /// should the fetch not be performed. Furthermore, there the code doing the fetch is inherently blocking and it's not offloaded to a thread,
    /// making this call block the executor.
    /// It's best to unblock it by placing it into its own thread or offload it should usage in an async context be truly required.
    #[gix_protocol::maybe_async::maybe_async]
    pub async fn prepare_fetch(
        self,
        progress: impl Progress,
        options: ref_map::Options,
    ) -> Result<Prepare<'auth, 'repo, T>, prepare::Error> {
        let repo = self.remote.repo;
        let inner = self.into_detached().prepare_fetch(repo, progress, options).await?;
        Ok(Prepare { inner, repo })
    }
}

impl<'remote, T> ConnectionDetached<'remote, T>
where
    T: Transport,
{
    #[gix_protocol::maybe_async::maybe_async]
    pub(crate) async fn prepare_fetch(
        mut self,
        repo: &crate::Repository,
        progress: impl Progress,
        options: ref_map::Options,
    ) -> Result<PrepareDetached<'remote, T>, prepare::Error> {
        if self.remote.fetch_refspecs().is_empty() && options.extra_refspecs.is_empty() {
            return Err(prepare::Error::MissingRefSpecs);
        }
        let ref_map = self.ref_map_by_ref(repo, progress, options).await?;
        Ok(PrepareDetached {
            con: Some(self),
            ref_map,
            dry_run: DryRun::No,
            write_refs: true,
            reflog_message: None,
            write_packed_refs: WritePackedRefs::Never,
            shallow: Default::default(),
            negotiation: Default::default(),
            refetch: false,
            keep_pack: false,
            atomic: false,
            show_forced_updates: true,
            filter: None,
            shallow_update: shallow::Mode::Reject,
            queue: Default::default(),
        })
    }
}

impl<T> Prepare<'_, '_, T>
where
    T: Transport,
{
    /// Return the `ref_map` (that includes the server handshake) which was part of listing refs prior to fetching a pack.
    pub fn ref_map(&self) -> &RefMap {
        &self.inner.ref_map
    }

    /// The protocol version the server answered the handshake with.
    pub fn protocol_version(&self) -> gix_protocol::transport::Protocol {
        self.inner
            .con
            .as_ref()
            .and_then(|con| con.handshake.as_ref())
            .expect("prepare_fetch() always performs the handshake")
            .server_protocol_version
    }

    /// Map the refs this connection already listed onto `refspecs` instead of the remote's own, and
    /// fetch through those from now on.
    ///
    /// `fetch-pack` reads the advertisement once and picks its wants from it on the same connection
    /// (`get_remote_heads()`/`get_remote_refs()` then `fetch_pack()`, builtin/fetch-pack.c:226-259),
    /// so the refs to want are only known after the listing this instance carries.
    pub fn with_fetch_refspecs(
        mut self,
        refspecs: Vec<gix_refspec::RefSpec>,
    ) -> Result<Self, gix_protocol::fetch::refmap::init::Error> {
        let con = self.inner.con.as_mut().expect("refspecs can only be replaced before receive()");
        let capabilities = &con
            .handshake
            .as_ref()
            .expect("prepare_fetch() always performs the handshake")
            .capabilities;
        let remote_refs = std::mem::take(&mut self.inner.ref_map.remote_refs);
        self.inner.ref_map = RefMap::from_refs(
            remote_refs,
            capabilities,
            gix_protocol::fetch::refmap::init::Context {
                fetch_refspecs: refspecs.clone(),
                extra_refspecs: Vec::new(),
                opportunistic_refspecs: Vec::new(),
            },
        )?;
        con.remote.fetch_specs = refspecs;
        Ok(self)
    }

    /// Close the connection without the end-of-interaction flush-packet should this instance be
    /// dropped before [`receive()`](Self::receive()) ran, as git's `die()` between `get_ref_map()`
    /// and `fetch_pack()` never reaches `disconnect_git()` (transport.c:1020-1030).
    /// `receive()` itself decides whether the flush is written after all.
    pub fn skip_end_of_interaction(&mut self) {
        if let Some(con) = self.inner.con.as_mut() {
            con.transport.skip_end_of_interaction();
        }
    }

    /// Keep only the mappings `keep` accepts, before anything is fetched.
    ///
    /// The ref map holds every remote tag under automatic tag following, where git's
    /// `get_ref_map()` appends only those `find_non_local_tags()` proposes (builtin/fetch.c:608-609),
    /// and deciding which needs the local repository this map was built without.
    pub fn retain_mappings(&mut self, keep: impl FnMut(&gix_protocol::fetch::refmap::Mapping) -> bool) {
        self.inner.ref_map.mappings.retain(keep);
    }
}

impl<T> PrepareDetached<'_, T>
where
    T: Transport,
{
    /// Return the `ref_map` (that includes the server handshake) which was part of listing refs prior to fetching a pack.
    pub(crate) fn ref_map(&self) -> &RefMap {
        &self.ref_map
    }
}

mod config;
pub mod connected;
mod receive_pack;
///
#[path = "update_refs/mod.rs"]
pub mod refs;

/// A structure to hold the result of the handshake with the remote and configure the upcoming fetch operation.
pub struct Prepare<'remote, 'repo, T>
where
    T: Transport,
{
    inner: PrepareDetached<'remote, T>,
    repo: &'repo crate::Repository,
}

/// A repository-detached preparation for a fetch operation.
pub(crate) struct PrepareDetached<'remote, T>
where
    T: Transport,
{
    con: Option<ConnectionDetached<'remote, T>>,
    ref_map: RefMap,
    dry_run: DryRun,
    /// Whether the ref updates are applied; see [`Prepare::with_write_refs()`].
    write_refs: bool,
    reflog_message: Option<RefLogMessage>,
    write_packed_refs: WritePackedRefs,
    shallow: remote::fetch::Shallow,
    negotiation: gix_protocol::fetch::negotiate::Restrictions,
    refetch: bool,
    keep_pack: bool,
    atomic: bool,
    show_forced_updates: bool,
    filter: Option<gix_protocol::fetch::filter::Filter>,
    shallow_update: shallow::Mode,
    queue: refs::Queue,
}

/// Builder
impl<T> Prepare<'_, '_, T>
where
    T: Transport,
{
    /// Control what happens when the remote turns out to be shallow itself and asks us to adopt new
    /// shallow roots, the decision git makes in `update_shallow()` of `fetch-pack.c`.
    ///
    /// The default is [`ShallowUpdate::Reject`], which leaves `.git/shallow` alone and refuses to
    /// update the refs that would depend on a new root, exactly as `git fetch` does without
    /// `--update-shallow`.
    pub fn with_shallow_update(mut self, mode: ShallowUpdate) -> Self {
        self.inner.shallow_update = mode;
        self
    }

    /// If dry run is enabled, refs will not be updated.
    ///
    /// The pack is still received and written, as `git fetch --dry-run` does, so that the fast-forward and
    /// object-exists checks see the same objects a real fetch would.
    pub fn with_dry_run(mut self, enabled: bool) -> Self {
        self.inner.dry_run = if enabled { DryRun::Yes } else { DryRun::No };
        self
    }

    /// If disabled, the pack is received and checked as for any fetch, but the refs are left for the caller
    /// to write: the updates are worked out as a dry run would, and reported in the outcome.
    ///
    /// `git clone` fetches through the transport and then writes the refs itself, in transactions of its
    /// own (`update_remote_refs()`, `update_head()`, builtin/clone.c:534-613).
    pub fn with_write_refs(mut self, enabled: bool) -> Self {
        self.inner.write_refs = enabled;
        self
    }

    /// If enabled, don't write ref updates to loose refs, but put them exclusively to packed-refs.
    ///
    /// This improves performance and allows case-sensitive filesystems to deal with ref names that would otherwise
    /// collide.
    pub fn with_write_packed_refs_only(mut self, enabled: bool) -> Self {
        let changed = self.inner.with_write_packed_refs_only(enabled);
        self.inner = changed;
        self
    }

    /// Set the reflog message to use when updating refs after fetching a pack.
    pub fn with_reflog_message(mut self, reflog_message: RefLogMessage) -> Self {
        self.inner.reflog_message = reflog_message.into();
        self
    }

    /// Define what to do when the current repository is a shallow clone.
    ///
    /// *Has no effect if the current repository is not as shallow clone.*
    pub fn with_shallow(mut self, shallow: remote::fetch::Shallow) -> Self {
        self.inner.shallow = shallow;
        self
    }

    /// Restrict which local commits seed the negotiation, and name commits that are always claimed
    /// as `have`.
    ///
    /// This is git's `--negotiation-restrict`/`--negotiation-tip` and `--negotiation-include`.
    pub fn with_negotiation_restrictions(
        mut self,
        restrictions: gix_protocol::fetch::negotiate::Restrictions,
    ) -> Self {
        self.inner.negotiation = restrictions;
        self
    }

    /// If enabled, don't negotiate at all and ask for every wanted object as a fresh clone would.
    ///
    /// This is git's `--refetch`: no `have` is sent, so the remote has nothing to exclude from the
    /// pack it builds.
    pub fn with_refetch(mut self, enabled: bool) -> Self {
        self.inner.refetch = enabled;
        self
    }

    /// git's `args->keep_pack` (transport.c:490), set by `fetch --keep` (builtin/fetch.c:1604) and by
    /// every clone (builtin/clone.c:1362). Besides keeping the pack, it silences the protocol v0/v1
    /// "no common commits" warning (fetch-pack.c:1247-1252).
    pub fn with_keep_pack(mut self, enabled: bool) -> Self {
        self.inner.keep_pack = enabled;
        self
    }

    /// If enabled, apply the ref updates in a single all-or-nothing transaction.
    ///
    /// This is git's `--atomic`: should any mapping be rejected, no ref is updated at all, and
    /// [`refs::update::Outcome::rejected_atomically`] says so.
    pub fn with_atomic(mut self, enabled: bool) -> Self {
        self.inner.atomic = enabled;
        self
    }

    /// The deletions `--prune` makes, which `--atomic` puts into the very transaction the updates go
    /// into, ahead of them (`prune_refs()`, builtin/fetch.c:1478-1485). Without `--atomic` git
    /// prunes in a transaction of its own before the fetch, which is the caller's to run.
    pub fn with_atomic_prune(mut self, deletions: Vec<gix_ref::transaction::RefEdit>) -> Self {
        self.inner.queue.prune = deletions;
        self
    }

    /// The refs `--prune` already deleted in a transaction of its own, with the values they had.
    ///
    /// `get_ref_map()` reads every destination's old value before `prune_refs()` runs
    /// (builtin/fetch.c:630-652), so git updates such a ref from that value - and the update then
    /// fails to lock a ref that is gone. Each is taken as still holding its value when the update
    /// is worked out.
    pub fn with_pruned(mut self, pruned: std::collections::HashMap<gix_ref::FullName, gix_hash::ObjectId>) -> Self {
        self.inner.queue.pruned = pruned;
        self
    }

    /// The position of each local ref's update in the transaction, lowest first; a ref not named
    /// goes after every one that is, in ref-map order.
    ///
    /// git queues the updates as `store_updated_refs()` visits the ref map, one pass per
    /// `fetch_head_status` (builtin/fetch.c:1241-1249), and `backfill_tags()` adds its tags last,
    /// so the `reference-transaction` hook sees them in that order and not the ref map's.
    pub fn with_update_order(mut self, order: std::collections::HashMap<gix_ref::FullName, u32>) -> Self {
        self.inner.queue.order = order;
        self
    }

    /// Whether to check each updated ref for a forced update (the default).
    ///
    /// This is git's `--[no-]show-forced-updates` / `fetch.showForcedUpdates`. Disabled, the
    /// ancestry walk is skipped and every update counts as a fast-forward (`fast_forward = 1`,
    /// `builtin/fetch.c:1047-1056`): it is neither rejected for being non-fast-forward nor logged
    /// as `forced-update`.
    pub fn with_show_forced_updates(mut self, enabled: bool) -> Self {
        self.inner.show_forced_updates = enabled;
        self
    }

    /// Ask the remote to withhold the objects `filter` selects against, making this a *partial* fetch.
    ///
    /// This is git's `--filter`. The pack that arrives is marked `.promisor`, recording that it is
    /// missing objects on purpose, and reading one of those objects later requires the repository to
    /// have a promisor remote configured - see [`crate::promisor`].
    pub fn with_filter(mut self, filter: Option<gix_protocol::fetch::filter::Filter>) -> Self {
        self.inner.filter = filter;
        self
    }
}

/// Builder
impl<T> PrepareDetached<'_, T>
where
    T: Transport,
{
    pub(crate) fn with_write_packed_refs_only(mut self, enabled: bool) -> Self {
        self.write_packed_refs = if enabled {
            WritePackedRefs::Only
        } else {
            WritePackedRefs::Never
        };
        self
    }

    pub(crate) fn with_reflog_message(mut self, reflog_message: RefLogMessage) -> Self {
        self.reflog_message = reflog_message.into();
        self
    }

    pub(crate) fn with_shallow(mut self, shallow: remote::fetch::Shallow) -> Self {
        self.shallow = shallow;
        self
    }

    pub(crate) fn with_shallow_update(mut self, mode: ShallowUpdate) -> Self {
        self.shallow_update = mode;
        self
    }

    pub(crate) fn with_filter(mut self, filter: Option<gix_protocol::fetch::filter::Filter>) -> Self {
        self.filter = filter;
        self
    }

    pub(crate) fn with_keep_pack(mut self, enabled: bool) -> Self {
        self.keep_pack = enabled;
        self
    }

    pub(crate) fn with_write_refs(mut self, enabled: bool) -> Self {
        self.write_refs = enabled;
        self
    }
}
