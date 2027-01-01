//! `handle_revision_arg()` (revision.c:2053-2265) over the process-wide object
//! table, for the operands whose outcome depends on *reading* what they name.
//!
//! [`crate::objname`] answers what a name resolves to. What happens next depends
//! on `obj->parsed`, which outlives the operand: `parse_object()` checks the hash
//! of an object it reads (object.c:378-385) and returns at once for one that is
//! parsed (object.c:335-337); `get_nth_ancestor()` parses every commit it steps
//! over but not the one it lands on (object-name.c:857-880); `get_reference()`
//! skips the hash check and asks the commit-graph first (revision.c:354-357,
//! object.c:339-343). [`Operands`] keeps that table for one command, so the
//! `error:` lines and `fatal:` of a missing, corrupt, bogus or misfiled object
//! come out at the operand git reads it for.
//!
//! An operand of sound objects is left to the caller ([`Answer::Sound`]), whose
//! own resolution answers it.

use std::collections::{HashMap, HashSet};
use std::process::ExitCode;

use gix::objs::Kind;
use gix::ObjectId;

use super::fsck;

/// A `die()`: the message after `fatal: `.
pub struct Died(pub String);

impl Died {
    /// Print the message and give `die()`'s status.
    pub fn exit(self) -> ExitCode {
        eprintln!("fatal: {}", self.0);
        ExitCode::from(128)
    }
}

/// One `revs->pending` entry an operand added.
#[derive(Clone)]
pub struct Pend {
    /// The object, unpeeled.
    pub id: ObjectId,
    /// The name `add_pending_object_with_path()` was given.
    pub name: String,
    /// `UNINTERESTING`, with `--not` already applied.
    pub uninteresting: bool,
    /// `SYMMETRIC_LEFT`.
    pub left: bool,
    /// The commit `handle_commit()` peels the entry to, or `None` when it drops
    /// the entry (or dies, which [`Operands::prepare`] reports).
    pub commit: Option<ObjectId>,
}

/// What `handle_revision_arg()` made of one operand.
pub enum Answer {
    /// Every object read was sound: the caller resolves the operand itself.
    Sound,
    /// It returned 0 having pended these. The caller must not resolve the operand
    /// again: an object behind it is unreadable, or is a tree or blob endpoint.
    Pended(Vec<Pend>),
    /// It returned -1 over a failed read, and what that read printed is out. A name
    /// that merely resolves to nothing is [`Answer::Sound`].
    Unresolved,
}

/// How an operand is read.
#[derive(Clone, Copy, Default)]
pub struct Flags {
    /// `--not` is in force.
    pub not: bool,
    /// `REVARG_CANNOT_BE_FILENAME`.
    pub cant_be_filename: bool,
    /// `REVARG_COMMITTISH`.
    pub committish: bool,
}

/// What the object table knows about one object.
#[derive(Default)]
struct Entry {
    kind: Option<Kind>,
    parsed: bool,
    parents: Vec<ObjectId>,
    tagged: Option<ObjectId>,
}

/// Where a tag chain ends.
enum Peel {
    Commit(ObjectId),
    Other,
    Broken,
}

/// `struct rev_info`'s side of operand parsing, and the object table behind it.
pub struct Operands {
    /// A handle of its own: the caller goes on configuring its one.
    repo: gix::Repository,
    objects: HashMap<ObjectId, Entry>,
    graph: Option<Option<gix::commitgraph::Graph>>,
    /// Commits only the commit-graph has: the caller's own read of one fails.
    graph_only: HashSet<ObjectId>,
    pending: Vec<Pend>,
    uninteresting: HashSet<ObjectId>,
    /// `revs->ignore_missing`.
    pub ignore_missing: bool,
    /// `revs->verify_objects`.
    pub verify_objects: bool,
    /// `revs->do_not_die_on_missing_objects`, `revs->exclude_promisor_objects` or
    /// `revs->ignore_missing_links`: a failed read is the caller's to handle.
    pub tolerant: bool,
    /// Answer [`Answer::Pended`] for every operand that resolves.
    pub always: bool,
    /// Keep the `error:` lines back.
    pub silent: bool,
    /// Something about the operand being read was not sound.
    odd: bool,
    /// An operand named no revision: git died on it, or took it and everything
    /// after it for paths (revision.c:3073-3100), and reads no more of them.
    stopped: bool,
    /// An object was pended UNINTERESTING since [`Operands::take_excluded`].
    excluded: bool,
}

impl Operands {
    /// An empty object table for `repo`.
    pub fn new(repo: &gix::Repository) -> Self {
        Operands {
            repo: repo.clone(),
            objects: HashMap::new(),
            graph: None,
            graph_only: HashSet::new(),
            pending: Vec::new(),
            uninteresting: HashSet::new(),
            ignore_missing: false,
            verify_objects: false,
            tolerant: false,
            always: false,
            silent: false,
            odd: false,
            stopped: false,
            excluded: false,
        }
    }

    /// `handle_revision_arg_1()` (revision.c:2159-2257).
    pub fn revision_arg(&mut self, arg: &str, flags: Flags) -> Result<Answer, Died> {
        if self.stopped {
            return Ok(Answer::Sound);
        }
        self.odd = false;
        let first = self.pending.len();
        let resolved = self.revision_arg_1(arg, flags)?;
        if !resolved && !self.ignore_missing {
            self.stopped = true;
            if self.odd && !flags.cant_be_filename && !arg.starts_with('^') {
                self.read_again(arg)?;
            }
            return Ok(match self.odd {
                true => Answer::Unresolved,
                false => Answer::Sound,
            });
        }
        // The commands read a tree or blob endpoint as no revision at all.
        Ok(self.answer(first, crate::objname::split_range(arg).is_some()))
    }

    /// The commit `handle_commit()` walks `id` as, or `None` when it drops it.
    pub fn commit_of(&mut self, id: ObjectId) -> Option<ObjectId> {
        match self.peel_quietly(id) {
            Peel::Commit(commit) => Some(commit),
            Peel::Other | Peel::Broken => None,
        }
    }

    /// Flag everything pended so far UNINTERESTING, as `cmd_format_patch()` does to
    /// a lone `<since>` (builtin/log.c).
    pub fn exclude_pending(&mut self) {
        self.uninteresting.extend(self.pending.iter().map(|pend| pend.id));
    }

    /// Whether an object of any type was pended UNINTERESTING since the last call,
    /// which clears `revs->no_walk` (revision.c:303-304).
    pub fn take_excluded(&mut self) -> bool {
        std::mem::take(&mut self.excluded)
    }

    /// [`Self::get_oid`], with whether a read behind the name failed.
    pub fn get_oid_checked(&mut self, name: &str, want: Option<&'static str>) -> Result<(Option<ObjectId>, bool), Died> {
        self.odd = false;
        let id = self.get_oid(name, want)?;
        Ok((id, self.odd))
    }

    /// `die_verify_filename()` resolving an operand that is no file once more, for
    /// what `maybe_die_on_misspelt_object_name()` can say of it (setup.c:192-235,
    /// object-name.c:1880-1889): the reads that failed fail, and print, again.
    pub fn read_again(&mut self, arg: &str) -> Result<(), Died> {
        if !crate::setup::looks_like_pathspec(arg) && crate::setup::verify_non_filename(&self.repo, arg).is_none() {
            self.get_oid(arg, None)?;
        }
        Ok(())
    }

    /// `handle_one_ref()` (revision.c:1625-1644): the ref `name` at `id`, pended
    /// through the same `get_reference()` as an operand.
    pub fn one_ref(&mut self, name: &str, id: ObjectId, not: bool) -> Result<Answer, Died> {
        self.odd = false;
        let first = self.pending.len();
        if self.get_reference(name, id)? {
            self.pend(id, name, not, false);
        }
        Ok(self.answer(first, false))
    }

    fn say(&self, line: std::fmt::Arguments<'_>) {
        if !self.silent {
            crate::progress::write_stderr(format!("{line}\n").as_bytes());
        }
    }

    /// The commits whose parents the operands read so far have parsed.
    pub fn parsed_commits(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.objects
            .iter()
            .filter(|(_, entry)| entry.parsed && entry.kind == Some(Kind::Commit))
            .map(|(id, _)| *id)
    }

    /// The entries pended from `first` on, unless the caller's own reads will do.
    fn answer(&mut self, first: usize, other_is_odd: bool) -> Answer {
        let mut pends = self.pending[first..].to_vec();
        for pend in &mut pends {
            match self.peel_quietly(pend.id) {
                Peel::Commit(commit) => {
                    pend.commit = Some(commit);
                    self.odd |= self.graph_only.contains(&commit);
                }
                Peel::Other => self.odd |= other_is_odd,
                Peel::Broken => self.odd = true,
            }
        }
        match (self.odd || self.always) && !self.tolerant {
            true => Answer::Pended(pends),
            false => Answer::Sound,
        }
    }

    fn revision_arg_1(&mut self, arg: &str, flags: Flags) -> Result<bool, Died> {
        if crate::objname::is_parent_directory_pathspec(arg, flags.cant_be_filename) {
            return Ok(false);
        }
        if let Some(range) = crate::objname::split_range(arg) {
            if self.dotdot(&range, arg, flags)? {
                return Ok(true);
            }
        }
        let mut arg = arg;
        match crate::objname::parents_only(arg) {
            crate::objname::ParentsOnly::Absent => {}
            crate::objname::ParentsOnly::BadParent => return Ok(false),
            crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
                let not = if replaces { flags.not } else { !flags.not };
                if self.add_parents_only(base, not, nth)? {
                    if replaces {
                        return Ok(true);
                    }
                    arg = base;
                }
            }
        }
        let (name, marked) = crate::objname::uninteresting_mark(arg);
        let want = match flags.committish {
            true => Some("committish"),
            false => crate::objname::disambiguate_filter(&self.repo),
        };
        let Some(id) = self.get_oid(name, want)? else { return Ok(false) };
        self.verify_non_filename(name, flags)?;
        if self.get_reference(name, id)? {
            self.pend(id, name, flags.not ^ marked, false);
        }
        Ok(true)
    }

    /// `handle_dotdot_1()` (revision.c:2063-2129): whether it returned 0.
    fn dotdot(&mut self, range: &crate::objname::Range<'_>, full: &str, flags: Flags) -> Result<bool, Died> {
        let Some(a) = self.get_oid(range.a, Some("committish"))? else { return Ok(false) };
        let Some(b) = self.get_oid(range.b, Some("committish"))? else { return Ok(false) };
        self.verify_non_filename(full, flags)?;
        let read_a = self.parse_object(a, false, false)?;
        let read_b = self.parse_object(b, false, false)?;
        if !read_a || !read_b {
            return self.dotdot_missing(range, full);
        }
        if !range.symmetric {
            self.pend(a, range.a, !flags.not, false);
            self.pend(b, range.b, flags.not, false);
            return Ok(true);
        }
        let left = self.lookup_commit_reference(a, true)?;
        let right = self.lookup_commit_reference(b, true)?;
        let (Some(left), Some(right)) = (left, right) else {
            return self.dotdot_missing(range, full);
        };
        // The bases of sound endpoints are the caller's to compute, once.
        if self.odd || self.always {
            let Some(bases) = self.merge_bases(left, right) else {
                self.odd = true;
                return Ok(false);
            };
            for base in bases {
                self.pend(base, &base.to_string(), !flags.not, false);
            }
        }
        self.pend(a, range.a, flags.not, true);
        self.pend(b, range.b, flags.not, false);
        Ok(true)
    }

    /// `dotdot_missing()` (revision.c:2053-2061).
    fn dotdot_missing(&mut self, range: &crate::objname::Range<'_>, full: &str) -> Result<bool, Died> {
        self.odd = true;
        match self.ignore_missing {
            true => Ok(true),
            false => Err(Died(crate::objname::dotdot_missing_message(full, range.symmetric))),
        }
    }

    /// `repo_get_merge_bases()`, or `None` after what it printed for a commit
    /// `paint_down_to_common()` cannot parse (commit-reach.c:252-266).
    pub fn merge_bases(&mut self, left: ObjectId, right: ObjectId) -> Option<Vec<ObjectId>> {
        match self.repo.merge_bases_many(left, &[right]) {
            Ok(bases) => Some(bases.into_iter().map(|id| id.detach()).collect()),
            Err(gix::repository::merge_bases_many::Error::MergeBase(
                gix::revision::plumbing::merge_base::Simple::UnparsableCommit(id),
            )) => {
                if !self.silent {
                    super::log::report_parse_failure(&self.repo, id);
                }
                self.say(format_args!("error: could not parse commit {id}"));
                None
            }
            Err(err) => {
                self.say(format_args!("error: {err}"));
                None
            }
        }
    }

    /// `add_parents_only()` (revision.c:1895-1944).
    fn add_parents_only(&mut self, arg: &str, not: bool, exclude_parent: usize) -> Result<bool, Died> {
        let (arg, marked) = crate::objname::uninteresting_mark(arg);
        let Some(mut id) = self.get_oid(arg, Some("committish"))? else { return Ok(false) };
        loop {
            if !self.get_reference(arg, id)? {
                return Ok(false);
            }
            match self.tagged(id) {
                Some(tagged) => id = tagged,
                None => break,
            }
        }
        if self.kind(id) != Some(Kind::Commit) {
            return Ok(false);
        }
        let parents = self.parents(id).to_vec();
        if exclude_parent > parents.len() {
            return Ok(false);
        }
        for (n, parent) in parents.into_iter().enumerate() {
            if exclude_parent == 0 || n + 1 == exclude_parent {
                self.pend(parent, arg, not ^ marked, false);
            }
        }
        Ok(true)
    }

    /// `verify_non_filename()` unless `cant_be_filename`.
    fn verify_non_filename(&self, name: &str, flags: Flags) -> Result<(), Died> {
        match flags.cant_be_filename {
            true => Ok(()),
            false => crate::setup::verify_non_filename(&self.repo, name).map_or(Ok(()), |message| Err(Died(message))),
        }
    }

    fn pend(&mut self, id: ObjectId, name: &str, uninteresting: bool, left: bool) {
        if uninteresting {
            self.uninteresting.insert(id);
            self.excluded = true;
        }
        self.pending.push(Pend { id, name: name.to_string(), uninteresting, left, commit: None });
    }

    /// `get_reference()` (revision.c:348-373): whether there is an object.
    pub fn get_reference(&mut self, name: &str, id: ObjectId) -> Result<bool, Died> {
        if self.parse_object(id, !self.verify_objects, true)? {
            return Ok(true);
        }
        self.odd = true;
        match self.ignore_missing || self.tolerant {
            true => Ok(false),
            false => Err(Died(format!("bad object {name}"))),
        }
    }

    /// `prepare_revision_walk()`'s `handle_commit()` (revision.c:382-475) over the
    /// operands read so far: the reads that are left to it, and its `die()`s.
    pub fn prepare(&mut self) -> Result<(), Died> {
        for pend in std::mem::take(&mut self.pending) {
            let uninteresting = self.uninteresting.contains(&pend.id);
            let mut id = pend.id;
            let mut dropped = false;
            while let Some(tagged) = self.tagged(id) {
                if !self.parse_object(tagged, false, false)? {
                    if !uninteresting && !self.tolerant {
                        return Err(Died(format!("bad object {tagged}")));
                    }
                    dropped = true;
                    break;
                }
                if uninteresting {
                    self.uninteresting.insert(tagged);
                }
                id = tagged;
            }
            if !dropped && self.kind(id) == Some(Kind::Commit) && !self.parse_commit(id)? && !self.tolerant {
                return Err(Died(format!("unable to parse commit {}", pend.name)));
            }
        }
        Ok(())
    }

    /// Whether the table has parsed `id` as a commit.
    pub fn is_commit(&self, id: ObjectId) -> bool {
        self.is_parsed(id) && self.kind(id) == Some(Kind::Commit)
    }

    /// `handle_commit()` parsing the pending commit `id`, named `name`
    /// (revision.c:419-422); any other object is none of its business here.
    pub fn parse_pended(&mut self, id: ObjectId, name: &str) -> Result<(), Died> {
        if self.kind(id) == Some(Kind::Commit) && !self.parse_commit(id)? {
            return Err(Died(format!("unable to parse commit {name}")));
        }
        Ok(())
    }

    /// Where `handle_commit()` will find `id`'s tag chain to end, saying nothing
    /// and remembering nothing.
    fn peel_quietly(&mut self, mut id: ObjectId) -> Peel {
        // `handle_commit()` checks the hash of what a tag names (revision.c:400).
        let mut verify = false;
        loop {
            if let Some(entry) = self.objects.get(&id).filter(|entry| entry.parsed) {
                match (entry.kind, entry.tagged) {
                    (Some(Kind::Commit), _) => return Peel::Commit(id),
                    (_, Some(tagged)) => (id, verify) = (tagged, true),
                    _ => return Peel::Other,
                }
                continue;
            }
            let Ok(real) = self.replacement(id) else { return Peel::Broken };
            let (object, _) = gix::odb::store::capture_errors(|| self.repo.find_object(id).ok());
            let Some(object) = object else {
                let known = self.graph.as_ref().and_then(Option::as_ref).is_some_and(|graph| graph.lookup(id).is_some());
                if known && !verify {
                    self.graph_only.insert(id);
                    return Peel::Commit(id);
                }
                return Peel::Broken;
            };
            if verify && !signature_matches(real, object.kind, &object.data) {
                return Peel::Broken;
            }
            match object.kind {
                Kind::Commit => {
                    let hexsz = self.repo.object_hash().len_in_hex();
                    return match fsck::parse_commit_buffer(id, &object.data, hexsz) {
                        Ok(_) => Peel::Commit(id),
                        Err(_) => Peel::Broken,
                    };
                }
                Kind::Tag => match tag_target(&object.data, id.kind()) {
                    Some((tagged, _)) => (id, verify) = (tagged, true),
                    None => return Peel::Broken,
                },
                _ => return Peel::Other,
            }
        }
    }

    // ---- object-name.c -----------------------------------------------------

    /// `get_oid_with_context()` as far as it reads objects: the `~<n>`, `^<n>` and
    /// `^{<type>}` steps of `get_oid_1()` (object-name.c:1083-1165). The name under
    /// them, and a `<rev>:<path>` or `:/<text>` spelling, is [`crate::objname`]'s.
    pub fn get_oid(&mut self, name: &str, want: Option<&'static str>) -> Result<Option<ObjectId>, Died> {
        if name.contains(':') || name.contains("^{/") || crate::objname::has_walk_mark(name) {
            return Ok(crate::objname::resolve_quiet_as(&self.repo, name, want));
        }
        self.get_oid_1(name, want)
    }

    fn get_oid_1(&mut self, name: &str, want: Option<&'static str>) -> Result<Option<ObjectId>, Died> {
        let head = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if let Some(base) = head.strip_suffix(['~', '^']) {
            let digits = &name[head.len()..];
            let count = match digits.is_empty() {
                true => 1,
                false => match digits.parse::<u64>() {
                    Ok(count) if count <= i32::MAX as u64 => count as usize,
                    _ => return Ok(None),
                },
            };
            return match head.ends_with('^') {
                true => self.get_parent(base, count),
                false => self.get_nth_ancestor(base, count),
            };
        }
        if let Some((base, kind)) = peel_suffix(name) {
            let inner = match kind {
                "commit" => Some("committish"),
                "tree" => Some("treeish"),
                _ => None,
            };
            if let Some(outer) = self.get_oid_1(base, inner)? {
                if let Some(id) = self.peel_onion(base, outer, kind)? {
                    return Ok(Some(id));
                }
            }
            // `get_oid_basic()` may still read the name as a reflog selector.
            if !crate::objname::resolves_through_reflog(name) {
                return Ok(None);
            }
        }
        Ok(crate::objname::resolve_quiet_as(&self.repo, name, want))
    }

    /// `get_parent()` (object-name.c:827-855).
    fn get_parent(&mut self, base: &str, idx: usize) -> Result<Option<ObjectId>, Died> {
        let Some(id) = self.get_oid_1(base, Some("committish"))? else { return Ok(None) };
        let Some(commit) = self.lookup_commit_reference(id, false)? else { return Ok(None) };
        Ok(match idx {
            0 => Some(commit),
            _ => self.parents(commit).get(idx - 1).copied(),
        })
    }

    /// `get_nth_ancestor()` (object-name.c:857-880), which leaves the commit it
    /// returns unparsed.
    fn get_nth_ancestor(&mut self, base: &str, generation: usize) -> Result<Option<ObjectId>, Died> {
        let Some(id) = self.get_oid_1(base, Some("committish"))? else { return Ok(None) };
        let Some(mut commit) = self.lookup_commit_reference(id, false)? else { return Ok(None) };
        for _ in 0..generation {
            if !self.parse_commit(commit)? {
                return Ok(None);
            }
            let Some(parent) = self.parents(commit).first() else { return Ok(None) };
            commit = *parent;
        }
        Ok(Some(commit))
    }

    /// The object half of `peel_onion()` (object-name.c:961-980), which parses
    /// each object it peels. A type it cannot reach is left to
    /// [`crate::objname::peel_type_error`] to report; `<base>^{}` goes through
    /// `deref_tag()`, which reports the object it is missing (tag.c:70-90).
    fn peel_onion(&mut self, base: &str, outer: ObjectId, kind: &str) -> Result<Option<ObjectId>, Died> {
        let want = Kind::from_bytes(kind.as_bytes()).ok();
        let mut id = outer;
        loop {
            if !self.parse_object(id, false, false)? {
                if kind.is_empty() && id != outer {
                    self.say(format_args!("error: missing object referenced by '{base}'"));
                }
                return Ok(None);
            }
            let got = self.kind(id);
            if kind == "object" || (want.is_some() && want == got) {
                return Ok(Some(id));
            }
            match (got, self.tagged(id)) {
                (_, Some(tagged)) => id = tagged,
                _ if want.is_none() => return Ok(Some(id)),
                (Some(Kind::Commit), _) => {
                    match self.repo.find_commit(id).ok().and_then(|c| c.tree_id().ok().map(|t| t.detach())) {
                        Some(tree) => id = tree,
                        None => return Ok(None),
                    }
                }
                _ => return Ok(None),
            }
        }
    }

    // ---- commit.c, object.c ------------------------------------------------

    /// `lookup_commit_reference()` (commit.c:42-79). `report` prints its `object
    /// %s is a %s, not a %s`, which [`crate::objname`] prints for a navigated name.
    pub fn lookup_commit_reference(&mut self, id: ObjectId, report: bool) -> Result<Option<ObjectId>, Died> {
        let known = match self.kind(id) {
            Some(kind) => Some(kind),
            None => self.probe(id)?,
        };
        let Some(mut kind) = known else { return Ok(None) };
        self.objects.entry(id).or_default().kind = Some(kind);
        let mut at = id;
        // `peel_object_ext()` (object.c:211-250).
        while kind == Kind::Tag {
            if !self.parse_object(at, false, false)? {
                return Ok(None);
            }
            let Some(tagged) = self.tagged(at) else { return Ok(None) };
            let Some(tagged_kind) = self.kind(tagged) else { return Ok(None) };
            (at, kind) = (tagged, tagged_kind);
        }
        if kind != Kind::Commit {
            if report {
                self.say(format_args!("error: object {id} is a {kind}, not a commit"));
            }
            return Ok(None);
        }
        Ok(self.parse_commit(at)?.then_some(at))
    }

    /// The parents a parsed commit was given.
    pub fn parents(&self, id: ObjectId) -> &[ObjectId] {
        self.objects.get(&id).map_or(&[], |entry| &entry.parents)
    }

    fn kind(&self, id: ObjectId) -> Option<Kind> {
        self.objects.get(&id).and_then(|entry| entry.kind)
    }

    fn tagged(&self, id: ObjectId) -> Option<ObjectId> {
        self.objects.get(&id).and_then(|entry| entry.tagged)
    }

    fn is_parsed(&self, id: ObjectId) -> bool {
        self.objects.get(&id).is_some_and(|entry| entry.parsed)
    }

    /// `lookup_commit()` and friends: give `id` a type unless it has one.
    fn note_kind(&mut self, id: ObjectId, kind: Kind) {
        self.objects.entry(id).or_default().kind.get_or_insert(kind);
    }

    fn set_parsed(&mut self, id: ObjectId, kind: Kind, parents: Vec<ObjectId>, tagged: Option<ObjectId>) {
        for parent in &parents {
            self.note_kind(*parent, Kind::Commit);
        }
        self.objects.insert(id, Entry { kind: Some(kind), parsed: true, parents, tagged });
    }

    /// `repo_parse_commit()` (commit.c:600-660): whether it returned 0.
    pub fn parse_commit(&mut self, id: ObjectId) -> Result<bool, Died> {
        self.parse_commit_gently(id, false)
    }

    /// `repo_parse_commit_gently()`, which says nothing of a commit that is not there
    /// under `quiet_on_missing`.
    pub fn parse_commit_gently(&mut self, id: ObjectId, quiet_on_missing: bool) -> Result<bool, Died> {
        if self.is_parsed(id) || self.parse_commit_in_graph(id) {
            return Ok(true);
        }
        let Some((kind, data)) = self.read(id)? else {
            if !quiet_on_missing {
                self.say(format_args!("error: Could not read {id}"));
            }
            return Ok(false);
        };
        if kind != Kind::Commit {
            self.odd = true;
            self.say(format_args!("error: Object {id} not a commit"));
            return Ok(false);
        }
        Ok(self.parse_commit_buffer(id, &data))
    }

    /// `parse_commit_buffer()` (commit.c:516-598).
    fn parse_commit_buffer(&mut self, id: ObjectId, data: &[u8]) -> bool {
        match fsck::parse_commit_buffer(id, data, self.repo.object_hash().len_in_hex()) {
            Ok((_, parents)) => {
                let parents = self.repo.commit_grafts().parents_of(&id).map_or(parents, <[ObjectId]>::to_vec);
                self.set_parsed(id, Kind::Commit, parents, None);
                true
            }
            Err(failed) => {
                self.odd = true;
                self.note_kind(id, Kind::Commit);
                if let Some(line) = failed.diagnostic {
                    self.say(format_args!("{line}"));
                }
                false
            }
        }
    }

    /// `parse_object_with_flags()` (object.c:322-396): whether it found an object.
    pub fn parse_object(&mut self, id: ObjectId, skip_hash: bool, discard_tree: bool) -> Result<bool, Died> {
        // `lookup_replace_object()` comes ahead of everything else (object.c:331).
        let real = self.replacement(id)?;
        if self.is_parsed(id) || (skip_hash && self.parse_commit_in_graph(id)) {
            return Ok(true);
        }
        let known = self.kind(id);
        if matches!(known, None | Some(Kind::Blob)) && self.probe(id)? == Some(Kind::Blob) {
            if !skip_hash {
                let Some((kind, data)) = self.read(id)? else { return Ok(false) };
                if !self.check_signature(real, kind, &data, id) {
                    return Ok(false);
                }
            }
            self.set_parsed(id, Kind::Blob, Vec::new(), None);
            return Ok(true);
        }
        if skip_hash
            && discard_tree
            && matches!(known, None | Some(Kind::Tree))
            && self.probe(id)? == Some(Kind::Tree)
        {
            self.note_kind(id, Kind::Tree);
            return Ok(true);
        }
        let Some((kind, data)) = self.read(id)? else { return Ok(false) };
        if !skip_hash && !self.check_signature(real, kind, &data, real) {
            return Ok(false);
        }
        match kind {
            Kind::Commit => return Ok(self.parse_commit_buffer(id, &data)),
            Kind::Tag => {
                let Some((tagged, tagged_kind)) = tag_target(&data, id.kind()) else {
                    self.odd = true;
                    return Ok(false);
                };
                self.note_kind(tagged, tagged_kind);
                self.set_parsed(id, Kind::Tag, Vec::new(), Some(tagged));
            }
            kind => self.set_parsed(id, kind, Vec::new(), None),
        }
        Ok(true)
    }

    /// `repo_parse_tree_gently(r, tree, 1)` of a tree that could not be read: nothing for
    /// one that is not there, and the death of reading a corrupt loose object.
    pub fn unread_tree(&mut self, id: ObjectId) -> Result<(), Died> {
        self.read(id).map(drop)
    }

    /// What `process_tree()` dies of over a tree `repo_parse_tree_gently()` cannot
    /// parse (list-objects.c:173-189, tree.c:185-210).
    pub fn bad_tree(&mut self, id: ObjectId) -> Died {
        match self.read(id) {
            Err(died) => return died,
            Ok(Some((kind, _))) if kind != Kind::Tree => self.say(format_args!("error: Object {id} not a tree")),
            Ok(_) => {}
        }
        Died(format!("bad tree object {id}"))
    }

    /// `check_object_signature()` against `real`, and `hash mismatch` for `shown`.
    fn check_signature(&mut self, real: ObjectId, kind: Kind, data: &[u8], shown: ObjectId) -> bool {
        let matches = signature_matches(real, kind, data);
        if !matches {
            self.odd = true;
            self.say(format_args!("error: hash mismatch {shown}"));
        }
        matches
    }

    // ---- odb.c, commit-graph.c ---------------------------------------------

    /// `lookup_replace_object()` (replace-object.c:62-83).
    fn replacement(&self, id: ObjectId) -> Result<ObjectId, Died> {
        if self.repo.objects.ignore_replacements {
            return Ok(id);
        }
        let store = self.repo.objects.store_ref();
        let mut current = id;
        for _ in 0..5 {
            match store.replacements().find(|(from, _)| *from == current) {
                Some((_, to)) => current = to,
                None => return Ok(current),
            }
        }
        Err(Died(format!("replace depth too high for object {id}")))
    }

    /// `odb_read_object()` (odb.c:540-615): a corrupt loose object and an absent
    /// replacement die.
    fn read(&mut self, id: ObjectId) -> Result<Option<(Kind, Vec<u8>)>, Died> {
        let real = self.replacement(id)?;
        let (object, lines) = gix::odb::store::capture_errors(|| {
            self.repo.find_object(id).ok().map(|object| (object.kind, object.data.clone()))
        });
        if object.is_some() {
            return Ok(object);
        }
        self.odd = true;
        for line in lines {
            self.say(format_args!("{line}"));
        }
        if let Some(corrupt) = fsck::corrupt_loose_object(&self.repo, real) {
            for line in corrupt.errors {
                self.say(format_args!("{line}"));
            }
            return Err(Died(corrupt.fatal));
        }
        match real == id {
            true => Ok(None),
            false => Err(Died(format!("replacement {real} not found for {id}"))),
        }
    }

    /// `odb_read_object_info()`, which prints what a corrupt loose header earns and
    /// returns -1 rather than dying.
    fn probe(&mut self, id: ObjectId) -> Result<Option<Kind>, Died> {
        let real = self.replacement(id)?;
        let (header, _) = gix::odb::store::capture_errors(|| self.repo.find_header(id).ok());
        if let Some(header) = header {
            return Ok(Some(header.kind()));
        }
        self.odd = true;
        if let Some(corrupt) = fsck::corrupt_loose_object(&self.repo, real) {
            for line in corrupt.errors {
                self.say(format_args!("{line}"));
            }
        }
        Ok(None)
    }

    /// `parse_commit_in_graph()` / `lookup_commit_in_graph()` (commit-graph.c:1020-1079).
    fn parse_commit_in_graph(&mut self, id: ObjectId) -> bool {
        let repo = &self.repo;
        let graph = self.graph.get_or_insert_with(|| repo.commit_graph_if_enabled().ok().flatten());
        let Some(graph) = graph else { return false };
        let Some(commit) = graph.commit_by_id(id) else { return false };
        let Ok(parents) = commit.iter_parents().collect::<Result<Vec<_>, _>>() else { return false };
        let parents = parents.into_iter().map(|pos| graph.id_at(pos).to_owned()).collect();
        // git goes on with the graph's copy where the caller's own read would fail.
        if gix::odb::store::capture_errors(|| repo.find_header(id).is_err()).0 {
            self.odd = true;
            if crate::setup::git_env_bool("GIT_COMMIT_GRAPH_PARANOIA", false) {
                return false;
            }
            self.graph_only.insert(id);
        }
        self.set_parsed(id, Kind::Commit, parents, None);
        true
    }
}

fn signature_matches(real: ObjectId, kind: Kind, data: &[u8]) -> bool {
    gix::objs::compute_hash(real.kind(), kind, data).is_ok_and(|hash| hash == real)
}

/// `parse_tag_buffer()`'s `object` and `type` headers.
fn tag_target(data: &[u8], hash: gix::hash::Kind) -> Option<(ObjectId, Kind)> {
    gix::objs::TagRef::from_bytes(data, hash).ok().map(|tag| (tag.target(), tag.target_kind))
}

/// The name and type of a trailing `^{<type>}` `peel_onion()` cuts
/// (object-name.c:923-950).
fn peel_suffix(name: &str) -> Option<(&str, &str)> {
    let body = name.strip_suffix('}')?;
    let at = body.rfind("^{").filter(|at| *at > 0)?;
    let kind = &body[at + 2..];
    matches!(kind, "" | "commit" | "tag" | "tree" | "blob" | "object").then_some((&body[..at], kind))
}
