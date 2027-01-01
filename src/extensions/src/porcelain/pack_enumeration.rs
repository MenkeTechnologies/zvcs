//! The two enumerations of `pack-objects` that read a list of packs from stdin:
//! `read_stdin_packs()` and `read_cruft_objects()` (builtin/pack-objects.c).
//!
//! `pack-objects` runs them for its own `--stdin-packs` and `--cruft`. `repack`
//! runs them for what it hands a `pack-objects` child under those options: the
//! geometric, filtered and cruft packs. The order they add objects in is the
//! order the delta search and `compute_write_order()` work from, so it decides
//! the pack's bytes and its name.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use gix::ObjectId;
use gix::object::Kind;
use gix::odb::HeaderExt;

use super::pack_objects::{
    Enumeration, EntryNames, KnownPack, PackInventory, Shown, WalkLimits, platform_qsort, strmap_iteration_order, walk_named,
};

/// `to_pack` while one of the enumerations fills it.
struct PackingList<'a> {
    inventory: &'a PackInventory,
    ids: Vec<ObjectId>,
    listed: HashSet<ObjectId>,
    names: HashMap<ObjectId, Vec<u8>>,
    mtimes: HashMap<ObjectId, u32>,
    seen: usize,
}

impl<'a> PackingList<'a> {
    fn new(inventory: &'a PackInventory) -> Self {
        PackingList {
            inventory,
            ids: Vec::new(),
            listed: HashSet::new(),
            names: HashMap::new(),
            mtimes: HashMap::new(),
            seen: 0,
        }
    }

    fn create(&mut self, id: ObjectId, name: Option<&[u8]>) {
        self.listed.insert(id);
        self.ids.push(id);
        if let Some(name) = name {
            self.names.insert(id, name.to_vec());
        }
    }

    /// `add_object_entry()` (builtin/pack-objects.c:1875-1899).
    fn add(&mut self, id: ObjectId, name: Option<&[u8]>) {
        self.seen += 1;
        if !self.listed.contains(&id) && self.inventory.want_dated(&id, 0) {
            self.create(id, name);
        }
    }

    /// `add_cruft_object_entry()` (:4155-4207).
    fn add_cruft(&mut self, repo: &gix::Repository, id: ObjectId, kind: Option<Kind>, name: Option<&[u8]>, mtime: u32) {
        self.seen += 1;
        if self.listed.contains(&id) {
            if let Some(name) = name {
                self.names.insert(id, name.to_vec());
            }
        } else {
            if !self.inventory.want_dated(&id, mtime) {
                return;
            }
            // A blob only a tree names may be missing.
            if kind == Some(Kind::Blob) && !self.inventory.has_object_pack(&id) && !repo.has_object(id) {
                return;
            }
            self.create(id, name);
        }
        let dated = self.mtimes.entry(id).or_insert(0);
        *dated = (*dated).max(mtime);
    }

    fn finish(self, traversed: Option<usize>, seen: usize) -> Enumeration {
        Enumeration {
            ids: self.ids,
            names: EntryNames::Listed(self.names),
            mtimes: self.mtimes,
            seen,
            traversed,
        }
    }
}

/// `strbuf_getline()` over the whole of `stdin`, empty lines left out: `\n` and
/// one preceding `\r` stripped.
fn lines(stdin: &[u8]) -> impl Iterator<Item = &[u8]> {
    stdin
        .split_inclusive(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\n").map_or(line, |l| l.strip_suffix(b"\r").unwrap_or(l)))
        .filter(|line| !line.is_empty())
}

fn missing_pack(name: &[u8]) -> String {
    format!("could not find pack '{}'", String::from_utf8_lossy(name))
}

/// `p->pack_name`.
fn pack_name(repo: &gix::Repository, pack: &KnownPack) -> String {
    let dir = pack.index.path().parent().unwrap_or(Path::new(""));
    format!("{}/pack/{}", super::multi_pack_index::source_label(repo, dir), pack.basename)
}

/// `add_unreachable_loose_objects()` (builtin/pack-objects.c:4577-4581): every
/// loose object of this repository's own store in fanout order, with its kind
/// and `st_mtime`. One whose header does not read is warned about and left out.
fn local_loose_objects(repo: &gix::Repository) -> Vec<(ObjectId, Kind, u32)> {
    let objdir = repo.objects.store_ref().path();
    let mut out = Vec::new();
    for id in super::prune::loose_object_ids(repo, objdir) {
        let hex = id.to_string();
        let path = objdir.join(&hex[..2]).join(&hex[2..]);
        let Ok(header) = repo.objects.header(id) else {
            let label = super::multi_pack_index::source_label(repo, &objdir.join("pack"));
            eprintln!("warning: loose object at {label}/{}/{} could not be examined", &hex[..2], &hex[2..]);
            continue;
        };
        // `if (errno == ENOENT) return 0;`
        let Some(mtime) = super::prune::mtime_of(&path) else { continue };
        out.push((id, header.kind(), stamp(mtime)));
    }
    out
}

/// A `time_t` as `oe_set_cruft_mtime()` keeps it.
fn stamp(mtime: i64) -> u32 {
    mtime.clamp(0, i64::from(u32::MAX)) as u32
}

/// `enum stdin_pack_info_kind` (builtin/pack-objects.c:3917-3921).
const INCLUDE: u8 = 1 << 0;
const EXCLUDE_CLOSED: u8 = 1 << 1;
const EXCLUDE_OPEN: u8 = 1 << 2;

/// `read_stdin_packs()` (builtin/pack-objects.c:4093-4153): the objects of the
/// packs `stdin` names, the youngest pack first and each in pack order, minus
/// what a `^` pack also holds; then, under `--unpacked`, every loose object. The
/// revision walk from their commits names what it meets. Under
/// `--stdin-packs=follow` it also adds it, a `!` pack being excluded like a `^`
/// one except that the walk goes on through it.
pub(super) fn read_stdin_packs(
    repo: &gix::Repository,
    inventory: &mut PackInventory,
    stdin: &[u8],
    follow: bool,
    unpacked: bool,
    exclude_promisor: bool,
) -> Result<Enumeration, String> {
    // `stdin_packs_read_input()` (:4004-4089). `strmap_put()` of a present key
    // keeps its first position.
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut kinds: HashMap<Vec<u8>, u8> = HashMap::new();
    for line in lines(stdin) {
        let (kind, key) = match line[0] {
            b'^' => (EXCLUDE_CLOSED, &line[1..]),
            b'!' if follow => (EXCLUDE_OPEN, &line[1..]),
            _ => (INCLUDE, line),
        };
        let kinds = kinds.entry(key.to_vec()).or_insert_with(|| {
            keys.push(key.to_vec());
            0
        });
        *kinds |= kind;
    }

    inventory.ignore_keep_in_core = true;
    inventory.ignore_keep_in_core_open = follow;
    let mut named: HashMap<Vec<u8>, usize> = HashMap::new();
    for (at, pack) in inventory.packs.iter_mut().enumerate() {
        let Some(&kind) = kinds.get(pack.basename.as_bytes()) else { continue };
        if kind & INCLUDE != 0 {
            if exclude_promisor && pack.index.path().with_extension("promisor").exists() {
                return Err(format!(
                    "packfile {} is a promisor but --exclude-promisor-objects was given",
                    pack_name(repo, pack)
                ));
            }
            // `is_pack_valid()`.
            if gix::odb::pack::data::File::at(pack.index.path().with_extension("pack"), repo.object_hash()).is_err() {
                return Err(format!("packfile {} cannot be accessed", pack_name(repo, pack)));
            }
        }
        pack.keep_in_core |= kind & EXCLUDE_CLOSED != 0;
        pack.keep_in_core_open |= kind & EXCLUDE_OPEN != 0;
        named.insert(pack.basename.clone().into_bytes(), at);
    }
    let inventory = &*inventory;

    // `stdin_packs_add_pack_entries()` (:3956-4002).
    let mut unsorted: Vec<(usize, u8)> = Vec::new();
    for key in strmap_iteration_order(&keys) {
        let Some(&at) = named.get(key) else { return Err(missing_pack(key)) };
        unsorted.push((at, kinds[key]));
    }
    // `QSORT(keys.items, keys.nr, pack_mtime_cmp)`.
    let mut order: Vec<usize> = (0..unsorted.len()).collect();
    let mtime = |n: usize| inventory.packs[unsorted[n].0].mtime;
    platform_qsort(&mut order, &|a, b| mtime(b).cmp(&mtime(a)));
    let packs: Vec<(usize, u8)> = order.into_iter().map(|n| unsorted[n]).collect();

    let mut list = PackingList::new(inventory);
    let mut pending: Vec<ObjectId> = Vec::new();
    for &(at, kind) in &packs {
        if kind & (INCLUDE | EXCLUDE_OPEN) == 0 {
            continue;
        }
        let pack = &inventory.packs[at];
        // `add_object_entry_from_pack()` (:3807-3852).
        for (id, _) in pack.in_pack_order() {
            list.seen += 1;
            if list.listed.contains(&id) {
                continue;
            }
            let Ok(header) = repo.objects.header(id) else {
                return Err(format!("could not get type of object {id} in pack {}", pack_name(repo, pack)));
            };
            if header.kind() == Kind::Commit {
                pending.push(id);
            }
            if inventory.want_dated(&id, 0) {
                list.create(id, None);
            }
        }
    }
    if unpacked {
        for (id, kind, _) in local_loose_objects(repo) {
            list.add(id, Some(b""));
            if kind == Kind::Commit {
                pending.push(id);
            }
        }
    }

    // `revs.exclude_promisor_objects`: a promisor pack's objects are
    // `UNINTERESTING` before the walk starts.
    let promised = match exclude_promisor {
        true => super::rev_list::promisor_pack_objects(repo),
        false => HashSet::new(),
    };
    let stops = packs.iter().any(|(_, kind)| kind & EXCLUDE_OPEN != 0);
    let shown = walk_named(
        repo,
        pending,
        false,
        &WalkLimits {
            ignore_commit: &|id| inventory.in_core_kept_pack(id),
            stop_at: &|id| stops && inventory.in_core_kept_pack(id),
            uninteresting: &|id| promised.contains(id),
        },
    );
    // `show_commit_pack_hint()` and `show_object_pack_hint()` (:3854-3896).
    for Shown { id, kind, name } in shown {
        if follow {
            if kind != Kind::Blob || (!promised.contains(&id) && repo.has_object(id)) {
                list.add(id, Some(name.as_deref().unwrap_or_default()));
            }
        } else if let Some(name) = name.filter(|_| list.listed.contains(&id)) {
            list.names.insert(id, name);
        }
    }
    let seen = list.seen;
    Ok(list.finish(None, seen))
}

/// `read_cruft_objects()` (builtin/pack-objects.c:4321-4378): `stdin` names the
/// fresh packs, whose objects are left out, and behind a `-` the packs about to
/// be discarded. Every local object outside the fresh packs and the packs not
/// named at all goes in, dated; with an `expiration`, only those dated after it
/// and what they reach.
pub(super) fn read_cruft_objects(
    repo: &gix::Repository,
    inventory: &mut PackInventory,
    stdin: &[u8],
    expiration: i64,
) -> Result<Enumeration, String> {
    let (mut fresh, mut discard): (Vec<&[u8]>, Vec<&[u8]>) = (Vec::new(), Vec::new());
    for line in lines(stdin) {
        match line.strip_prefix(b"-") {
            Some(name) => discard.push(name),
            None => fresh.push(line),
        }
    }
    fresh.sort_unstable();
    discard.sort_unstable();

    inventory.ignore_keep_in_core = true;
    for pack in &mut inventory.packs {
        let name = pack.basename.as_bytes();
        // A pack neither list names is one the caller did not know about.
        pack.keep_in_core |= fresh.binary_search(&name).is_err() && discard.binary_search(&name).is_err();
    }
    mark_pack_kept_in_core(inventory, &fresh, true)?;
    mark_pack_kept_in_core(inventory, &discard, false)?;

    match expiration {
        0 => enumerate_cruft_objects(repo, inventory),
        _ => enumerate_and_traverse_cruft_objects(repo, inventory, &fresh, expiration),
    }
}

/// `mark_pack_kept_in_core()` (:4247-4258).
fn mark_pack_kept_in_core(inventory: &mut PackInventory, names: &[&[u8]], keep: bool) -> Result<(), String> {
    for name in names {
        let Some(pack) = inventory.packs.iter_mut().rev().find(|p| p.basename.as_bytes() == *name) else {
            return Err(missing_pack(name));
        };
        inventory.keep_in_core_has_cruft |= pack.cruft && keep;
        pack.keep_in_core = keep;
    }
    Ok(())
}

/// The date of each object of `pack` as `packed_object_info()` answers it
/// (packfile.c:1362-1379), by index position: the pack's own, or the `.mtimes`
/// entry of a cruft pack.
fn packed_mtimes(repo: &gix::Repository, pack: &KnownPack) -> Result<Option<Vec<u32>>, String> {
    if !pack.cruft {
        return Ok(None);
    }
    let path = pack.index.path().with_extension("mtimes");
    super::repack::load_pack_mtimes(&path, pack.index.num_objects())
        .map(Some)
        .map_err(|problem| {
            if let Some(problem) = problem {
                let name = pack_name(repo, pack);
                let stem = name.strip_suffix(".pack").unwrap_or(&name);
                eprintln!("error: mtimes file {stem}.mtimes {problem}");
            }
            format!("could not load .mtimes for cruft pack '{}'", pack.basename)
        })
}

/// `enumerate_cruft_objects()` (:4262-4272): the packed objects, then the loose.
fn enumerate_cruft_objects(repo: &gix::Repository, inventory: &PackInventory) -> Result<Enumeration, String> {
    let mut list = PackingList::new(inventory);
    // `add_objects_in_unpacked_packs()` (:4513-4539).
    for pack in inventory.unkept_local() {
        let mtimes = packed_mtimes(repo, pack)?;
        for (id, pos) in pack.in_pack_order() {
            let mtime = mtimes.as_ref().map_or(stamp(pack.mtime), |m| m[pos]);
            list.add_cruft(repo, id, None, None, mtime);
        }
    }
    for (id, kind, mtime) in local_loose_objects(repo) {
        list.add_cruft(repo, id, Some(kind), None, mtime);
    }
    let seen = list.seen;
    Ok(list.finish(None, seen))
}

/// `enumerate_and_traverse_cruft_objects()` (:4274-4319).
fn enumerate_and_traverse_cruft_objects(
    repo: &gix::Repository,
    inventory: &mut PackInventory,
    fresh: &[&[u8]],
    expiration: i64,
) -> Result<Enumeration, String> {
    // `add_unseen_recent_objects_to_traversal()` (reachable.c:247-284): the
    // loose objects, then the packed ones, each put to `want_recent_object()`
    // and `obj_is_recent()`.
    let mut recent: Vec<(ObjectId, Kind, u32)> = Vec::new();
    let mut hook: Option<HashSet<ObjectId>> = None;
    let mut is_recent = |id: &ObjectId, mtime: i64| -> Result<bool, String> {
        if mtime > expiration {
            return Ok(true);
        }
        // `load_gc_recent_objects()` runs when an object first needs it.
        if hook.is_none() {
            hook = Some(super::prune::gc_recent_objects(repo)?.into_iter().collect());
        }
        Ok(hook.as_ref().is_some_and(|ids| ids.contains(id)))
    };
    let objdir = repo.objects.store_ref().path().to_path_buf();
    for id in super::prune::loose_object_ids(repo, &objdir) {
        let hex = id.to_string();
        let Some(mtime) = super::prune::mtime_of(&objdir.join(&hex[..2]).join(&hex[2..])) else { continue };
        if inventory.in_core_kept_pack(&id) || !is_recent(&id, mtime)? {
            continue;
        }
        recent.push((id, recent_kind(repo, id)?, stamp(mtime)));
    }
    for pack in inventory.packs.iter().filter(|p| p.local && !p.keep_in_core) {
        let mtimes = packed_mtimes(repo, pack)?;
        for (id, pos) in pack.in_pack_order() {
            let mtime = mtimes.as_ref().map_or(pack.mtime, |m| i64::from(m[pos]));
            if inventory.in_core_kept_pack(&id) || !is_recent(&id, mtime)? {
                continue;
            }
            recent.push((id, recent_kind(repo, id)?, stamp(mtime)));
        }
    }
    let mut list = PackingList::new(inventory);
    for &(id, kind, mtime) in &recent {
        list.add_cruft(repo, id, Some(kind), None, mtime);
    }
    let enumerated = list.seen;
    let PackingList { ids, listed, names, mtimes, .. } = list;

    // Only the fresh packs stay kept, so that an object in an unknown pack does
    // not halt the traversal.
    for pack in &mut inventory.packs {
        pack.keep_in_core = false;
    }
    mark_pack_kept_in_core(inventory, fresh, true)?;
    let inventory = &*inventory;
    let mut list = PackingList { inventory, ids, listed, names, mtimes, seen: 0 };
    let pending = recent.into_iter().map(|(id, _, _)| id).collect();
    let limits = WalkLimits { stop_at: &|id| inventory.in_core_kept_pack(id), ..WalkLimits::default() };
    // `show_cruft_object()` (:4209-4222): what was not recorded is at least as
    // old as the expiration, and is dated with it.
    for Shown { id, kind, name } in walk_named(repo, pending, false, &limits) {
        list.add_cruft(repo, id, Some(kind), name.as_deref(), stamp(expiration));
    }
    let traversed = list.seen;
    Ok(list.finish(Some(traversed), enumerated))
}

/// The kind of a recent object; `add_recent_object()` parses a commit or a tag
/// (`parse_object_or_die()`, reachable.c:214-218).
fn recent_kind(repo: &gix::Repository, id: ObjectId) -> Result<Kind, String> {
    let unparsable = || format!("unable to parse object: {id}");
    let kind = repo.objects.header(id).map_err(|_| unparsable())?.kind();
    if matches!(kind, Kind::Commit | Kind::Tag) {
        repo.find_object(id).map_err(|_| unparsable())?;
    }
    Ok(kind)
}
