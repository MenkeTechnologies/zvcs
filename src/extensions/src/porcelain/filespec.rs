//! git's `diff_filespec` helpers, shared by every port that renders a diff.
//!
//! `diff_populate_filespec()` (diff.c) is the one place git decides what bytes a
//! tree entry *diffs as*, and it is not always "the blob". A gitlink names a
//! commit in another repository — an object this object database has no reason to
//! contain — so git substitutes the single line `Subproject commit <oid>` and
//! diffs that. Everything downstream (the `--stat` line counts, the binary
//! heuristic, the patch text) is computed over whatever that function produced,
//! which is why these three helpers belong together and are stated once.

use anyhow::Result;
use gix::bstr::BStr;
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use gix::diff::blob::{diff_with_slider_heuristics, Algorithm, InternedInput, UnifiedDiff};
use gix::hash::ObjectId;

/// The bytes to diff for an entry: a real blob is read from the object database; a
/// submodule (commit entry) is rendered as its `Subproject commit <oid>` line. A blob
/// the object database does not produce is `die("unable to read %s")`
/// (diff.c:4596-4598).
///
/// A side that came back with no content is diffed as git diffs a `NULL` `s->data`: xdiff reads a
/// `NULL` buffer as no lines, and `diff_filespec_is_binary()` leaves it text (diff.c:3703-3709).
pub(crate) fn content_of(repo: &gix::Repository, id: ObjectId, is_submodule: bool) -> Result<Vec<u8>> {
    Ok(populate(repo, id, is_submodule)?.unwrap_or_default())
}

/// [`content_of`] with git's `NULL` kept apart: `diff_populate_filespec()` as
/// `diff_filespec_is_binary()` calls it, with `check_binary` set (diff.c:3703-3704), which reads
/// the size alone first and dies when that fails, then the content (diff.c:4580-4617); see
/// [`read_content`] for the `None` it can hand back.
pub(crate) fn populate(repo: &gix::Repository, id: ObjectId, is_submodule: bool) -> Result<Option<Vec<u8>>> {
    if is_submodule {
        return Ok(Some(format!("Subproject commit {}\n", id.to_hex()).into_bytes()));
    }
    populate_blob(&repo.objects, id)
}

/// [`populate`] of a blob side through the object database handle alone.
pub(crate) fn populate_blob(objects: &gix::OdbHandle, id: ObjectId) -> Result<Option<Vec<u8>>> {
    read_size(objects, id)?;
    read_content(objects, id)
}

/// The read `diff_populate_filespec()` makes for `check_binary` or `size_only`: `sizep` alone
/// (diff.c:4580-4598), which `packed_object_info()` answers from the entry's header, or from the
/// delta's own header for a delta (packfile.c:1330-1350), and whose failure is the die.
pub(crate) fn read_size(objects: &gix::OdbHandle, id: ObjectId) -> Result<u64> {
    match objects.try_size(&id) {
        Ok(Some(size)) => Ok(size),
        _ => Err(crate::fatal::die(format!("unable to read {id}"))),
    }
}

/// The read `diff_populate_filespec()` makes for content: `contentp` and `sizep` and no `typep`
/// (diff.c:4580-4617). A packed entry that does not unpack then succeeds with `s->data` `NULL`
/// rather than failing (packfile.c:1323-1327), after the `error()` lines the unpack printed. `None`
/// is that `NULL`; since `diff_populate_filespec()` returns early only for data it holds
/// (diff.c:4496-4497), every later populate of the side reads the object, and prints those lines,
/// again.
pub(crate) fn read_content(objects: &gix::OdbHandle, id: ObjectId) -> Result<Option<Vec<u8>>> {
    use gix::prelude::Find;
    let mut buf = Vec::new();
    let (found, null) = gix::odb::store::find::read_content_without_type(|| {
        objects.try_find(&id, &mut buf).map(|object| object.is_some())
    });
    match (found, null) {
        (_, Some(_size)) => Ok(None),
        (Ok(true), None) => Ok(Some(buf)),
        _ => Err(crate::fatal::die(format!("unable to read {id}"))),
    }
}

/// [`read_content`] for a caller that keeps the size of a `NULL` read: `Err` carries the size
/// `unpack_entry()` left in `*sizep` (packfile.c:1703-1706), which `should_break()` measures
/// (diffcore-break.c:73-80). `None` is an object no source produced.
pub(crate) fn read_content_or_null(objects: &gix::OdbHandle, id: ObjectId) -> Option<std::result::Result<Vec<u8>, u64>> {
    use gix::prelude::Find;
    let mut buf = Vec::new();
    let (found, null) = gix::odb::store::find::read_content_without_type(|| {
        objects.try_find(&id, &mut buf).map(|object| object.is_some())
    });
    match (found, null) {
        (_, Some(size)) => Some(Err(size)),
        (Ok(true), None) => Some(Ok(buf)),
        _ => None,
    }
}

/// `r->index` as `reuse_worktree_file()` (diff.c:4367-4447) consults it, once a command has read
/// it: `cmd_diff_tree()` always does (builtin/diff-tree.c:133), `builtin/diff-pairs.c` only when
/// queueing a gitlink reaches `repo_read_gitmodules()`.
pub(crate) struct Istate {
    index: gix::index::File,
    workdir: std::path::PathBuf,
    stat: gix::index::entry::stat::Options,
    /// `trust_executable_bit` (`core.fileMode`).
    trust_executable_bit: bool,
    /// `has_symlinks` (`core.symlinks`).
    has_symlinks: bool,
}

impl Istate {
    /// `repo_read_index()`. `None` is an `istate->cache` that stays `NULL`: no index file
    /// (`do_read_index()`'s `ENOENT` arm, read-cache.c:2208-2213), an index that cannot be read,
    /// or no work tree whose files could be reused.
    pub(crate) fn read(repo: &gix::Repository) -> Option<Self> {
        let workdir = repo.workdir()?.to_path_buf();
        let index = repo.open_index().ok()?;
        let snapshot = repo.config_snapshot();
        Some(Istate {
            index,
            workdir,
            stat: repo.stat_options().ok()?,
            trust_executable_bit: snapshot.boolean("core.fileMode").unwrap_or(true),
            has_symlinks: snapshot.boolean("core.symlinks").unwrap_or(true),
        })
    }

    /// The top of the work tree.
    pub(crate) fn workdir(&self) -> &std::path::Path {
        &self.workdir
    }

    /// The work-tree file at `name`.
    pub(crate) fn worktree_path(&self, name: &gix::bstr::BStr) -> std::path::PathBuf {
        self.workdir.join(gix::path::from_bstr(name).as_ref())
    }

    /// `reuse_worktree_file()` (diff.c:4367-4447): whether the index says the file checked out at
    /// `name` holds exactly `oid`, so its bytes can stand in for the blob's.
    ///
    /// The `!FAST_WORKING_DIRECTORY && !want_file && has_object_pack()` arm (diff.c:4400-4402)
    /// never fires: `NO_FAST_WORKING_DIRECTORY` is set only for Windows (config.mak.uname:296).
    pub(crate) fn reuse_worktree_file(
        &self,
        repo: &gix::Repository,
        name: &gix::bstr::BStr,
        oid: &ObjectId,
        want_file: bool,
    ) -> bool {
        use gix::index::entry::{Flags, Mode, Stage};
        // `would_convert_to_git()` (diff.c:4405-4410) comes ahead of the index lookup. Its answer
        // can wait, but the attribute files it reads are read, and reported, for every path.
        if !want_file {
            crate::unpack_sparse::convert_attrs(
                repo,
                name,
                crate::unpack_sparse::Istate::Current,
                crate::unpack_sparse::Direction::Checkin,
            );
        }
        // `pos = index_name_pos(istate, name, len); if (pos < 0) return 0;`
        let Some(ce) = self.index.entry_by_path_and_stage(name, Stage::Unconflicted) else {
            return false;
        };
        // "This is not the sha1 we are looking for, or unreusable because it is not a regular
        // file."
        if ce.id != *oid || !matches!(ce.mode, Mode::FILE | Mode::FILE_EXECUTABLE) {
            return false;
        }
        // "If ce is marked as "assume unchanged", there is no guarantee that work tree matches
        // what we are looking for."
        if ce.flags.intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE) {
            return false;
        }
        // "If this path does not match our sparse-checkout definition, then the file will not be
        // in the working directory."
        if !crate::sparse_index::path_in_sparse_checkout(repo, name) {
            return false;
        }
        // "If we'd have to convert the file contents anyway, that makes the optimization not
        // worthwhile." The answer is worked out after the cheaper tests, which only say yes or no.
        if !want_file
            && crate::untracked_cache::Convert::new(repo, &self.index)
                .map_or(true, |mut convert| convert.would_convert_to_git(name))
        {
            return false;
        }
        // `ce_uptodate(ce)` is an in-core mark a fresh `repo_read_index()` never sets, so the
        // answer is `!lstat(name, &st) && !ie_match_stat(istate, ce, &st, 0)`.
        crate::index_racy::ie_match_stat_unchanged(
            &self.index,
            ce,
            &self.worktree_path(name),
            self.stat,
            self.trust_executable_bit,
            self.has_symlinks,
        )
    }

    /// `diff_populate_filespec()`'s read of a reused regular file (diff.c:4505-4560): `lstat()`,
    /// an empty file as `""`, and the bytes. A file that cannot be stat'ed or opened is
    /// `err_empty`, the empty content. No conversion runs: [`Self::reuse_worktree_file`] refused
    /// every path `convert_to_git()` would change.
    pub(crate) fn populate(&self, name: &gix::bstr::BStr) -> Vec<u8> {
        std::fs::read(self.worktree_path(name)).unwrap_or_default()
    }
}

/// `builtin_diffstat()`'s `fill_mmfile()` of each side after `diff_filespec_is_binary()` populated
/// it (diff.c:681-695, 4190-4235): a side whose data is still `NULL` is populated once more, without
/// `check_binary`, which reads its content again. `null_sides` are the ids of the sides that came
/// back `NULL`, old before new.
pub(crate) fn fill_mmfile_again(repo: &gix::Repository, null_sides: impl IntoIterator<Item = ObjectId>) -> Result<()> {
    for id in null_sides {
        read_content(&repo.objects, id)?;
    }
    Ok(())
}

/// git's binary heuristic: a NUL byte within the first 8000 bytes.
pub(crate) fn is_binary(data: &[u8]) -> bool {
    data.iter().take(8000).any(|&b| b == 0)
}

/// `diff_filespec_is_binary()` (diff.c:3712-3734): the path's diff driver decides
/// when it has an opinion — `driver` is [`super::cat_file::diff_attr_binary`]'s
/// answer — and only its `-1` falls through to [`is_binary`] on the bytes. A side
/// with no data is not binary unless its driver says so.
pub(crate) fn filespec_is_binary(driver: Option<bool>, data: &[u8]) -> bool {
    driver.unwrap_or_else(|| is_binary(data))
}

const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFGITLINK: u32 = 0o160000;

impl super::cat_file::Textconv<'_> {
    /// `repo_settings_get_big_file_threshold()` (repo-settings.c:167-173): read by the first ask,
    /// whose `git_config_ulong()` dies on a value that is not a size.
    pub(crate) fn big_file_threshold(&self) -> Result<u64> {
        self.big_file_threshold
            .get_or_init(|| {
                crate::config::config_ulong(self.repo(), "core.bigfilethreshold")
                    .map(|set| set.unwrap_or(512 * 1024 * 1024))
            })
            .clone()
            .map_err(crate::fatal::die)
    }

    /// `diff_filespec_is_binary()` (diff.c:3691-3713) of the side at `path`, whose content is
    /// `data`. The driver decides when it has an opinion. Otherwise a side that is not `judged`
    /// yet is populated with `check_binary`, which calls it binary from its size alone when that
    /// is over `core.bigFileThreshold` (diff.c:4551-4556, :4605-4609).
    pub(crate) fn filespec_is_binary(&mut self, path: &BStr, data: &[u8], judged: bool) -> Result<bool> {
        Ok(match self.binary_attr(path)? {
            Some(binary) => binary,
            None if judged => is_binary(data),
            None => data.len() as u64 > self.big_file_threshold()? || is_binary(data),
        })
    }
}

/// One side of a queued pair, as `diff_fill_oid_info()` and `diff_filespec_is_binary()` meet it.
#[derive(Clone)]
pub(crate) struct Side<'a> {
    /// `one->path`.
    pub(crate) path: &'a BStr,
    /// `one->mode`; 0 is a side that is not `DIFF_FILE_VALID()`.
    pub(crate) mode: u32,
    /// `!one->oid_valid`: the side is the file in the work tree.
    pub(crate) worktree: bool,
    /// `o->flags.allow_textconv`.
    pub(crate) textconv: bool,
    /// `one->is_binary` is settled, or `one->data` held, before the pair is flushed.
    pub(crate) judged: bool,
}

/// A queued pair as the attribute checks of `diff_flush()` meet it, under its full names.
pub(crate) struct FlushPair {
    one: Flushed,
    two: Flushed,
    /// `name_b` of `builtin_diff()`: `two->path` once `strip_prefix()` shortened it for `--relative`.
    name_b: gix::bstr::BString,
}

struct Flushed {
    path: gix::bstr::BString,
    mode: u32,
    worktree: bool,
    judged: bool,
}

impl FlushPair {
    pub(crate) fn new(one: &Side<'_>, two: &Side<'_>, name_b: &BStr) -> Self {
        let flushed = |side: &Side<'_>| Flushed {
            path: side.path.to_owned(),
            mode: side.mode,
            worktree: side.worktree,
            judged: side.judged,
        };
        FlushPair { one: flushed(one), two: flushed(two), name_b: name_b.to_owned() }
    }
}

/// The passes `diff_flush()` makes over its queue, in the order it makes them (diff.c:7166-7265).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    /// `run_checkdiff()`.
    Check,
    /// `run_diffstat()`.
    Stat,
    /// `show_dirstat()` counting changes.
    Dirstat,
    /// `run_diff()`, to the output or quietly.
    Patch,
}

/// The `git_check_attr()` calls `passes` over `pairs` make, pair by pair, where `held` is what the
/// renderer asked: a `whitespace` lookup among them marks a pair `builtin_diff()` takes into its
/// text arm, a conversion one a side written out for a converter or an external driver.
/// `index_read` is `istate->cache` being there for `reuse_worktree_file()` (diff.c:4389).
pub(crate) fn flush_lookups(
    repo: &gix::Repository,
    index_read: bool,
    pairs: &[FlushPair],
    passes: &[Pass],
    held: &[crate::unpack_sparse::Lookup],
) -> Vec<crate::unpack_sparse::Lookup> {
    use crate::unpack_sparse::{Check, Direction, Istate, Lookup};
    use std::collections::HashSet;
    let mut text_arms: HashSet<&BStr> = HashSet::new();
    let mut written_out: HashSet<&BStr> = HashSet::new();
    for lookup in held {
        match lookup {
            Lookup::Check(path, Check::Whitespace) => text_arms.insert(path.as_ref()),
            Lookup::Convert(path, ..) => written_out.insert(path.as_ref()),
            Lookup::Check(..) => false,
        };
    }
    let convert = |side: &Flushed| Lookup::Convert(side.path.clone(), Istate::Current, Direction::Checkin);
    let diff = |side: &Flushed| Lookup::Check(side.path.clone(), Check::Diff);
    // `diff_fill_oid_info()` (diff.c:4969-4986).
    let hashes = |side: &Flushed| side.worktree && side.mode & S_IFMT == S_IFREG;
    // `diff_populate_filespec()` (diff.c:4502-4567).
    let populates = |side: &Flushed| match side.worktree {
        true => side.mode & S_IFMT == S_IFREG && worktree_file_size(repo, side.path.as_ref()).is_some_and(|size| size != 0),
        false => index_read && side.mode != 0 && side.mode & S_IFMT != S_IFGITLINK,
    };
    let mut out: Vec<Lookup> = Vec::new();
    for (n, pass) in passes.iter().enumerate() {
        for FlushPair { one, two, name_b } in pairs {
            let sides = [one, two];
            // `p->one->data` left by `diffcore_std()` is freed once the first pass is done with it.
            let loads = |side: &Flushed| populates(side) && !(n == 0 && side.judged);
            match pass {
                // diff.c:5091-5115, :4268-4300.
                Pass::Check => {
                    out.extend(sides.into_iter().filter(|s| hashes(s)).map(convert));
                    out.push(Lookup::Check(two.path.clone(), Check::Whitespace));
                    out.push(Lookup::Check(two.path.clone(), Check::MarkerSize));
                    out.extend(sides.into_iter().filter(|s| loads(s)).map(convert));
                    out.push(diff(two));
                }
                // diff.c:5057-5089, :4190-4193.
                Pass::Stat => {
                    out.push(diff(one));
                    out.extend(sides.into_iter().filter(|s| hashes(s)).map(convert));
                    for side in sides {
                        out.push(diff(side));
                        out.extend(loads(side).then(|| convert(side)));
                    }
                }
                // diff.c:3391-3450, diffcore-delta.c:125-160.
                Pass::Dirstat => {
                    out.extend(sides.into_iter().filter(|s| loads(s)).map(convert));
                    if one.mode != 0 && two.mode != 0 {
                        out.extend(sides.map(diff));
                    }
                }
                // diff.c:5028-5055, :4940-4967, :3891-3892, :3943-3945, :4009-4038.
                Pass::Patch => {
                    out.extend(sides.into_iter().filter(|s| hashes(s)).map(convert));
                    out.push(diff(one));
                    out.extend(sides.map(diff));
                    out.extend(
                        sides.into_iter().filter(|s| loads(s) || written_out.contains::<BStr>(s.path.as_ref())).map(convert),
                    );
                    if text_arms.contains::<BStr>(name_b.as_ref()) {
                        out.push(Lookup::Check(name_b.clone(), Check::Whitespace));
                    }
                }
            }
        }
    }
    out
}

/// What `diff_flush()` does with a pair, as far as `core.bigFileThreshold` is concerned.
#[derive(Clone, Copy)]
pub(crate) enum Flush {
    /// `run_diffstat()`.
    Stat,
    /// `run_checkdiff()`.
    Check,
    /// `run_diff()` of a pair `builtin_diff()` renders.
    Patch {
        /// `p->status == DIFF_STATUS_MODIFIED && p->score` (diff.c:4927).
        rewrite: bool,
        /// `o->flags.text`.
        text: bool,
        /// `o->flags.binary`, for a pair whose two ids differ: `fill_metainfo()` loads both sides
        /// to choose the `index` line's width (diff.c:4892-4906).
        loads: bool,
        /// `o->irreversible_delete`.
        irreversible_delete: bool,
    },
    /// `run_diff()` of a pair an external driver or a submodule format renders.
    External,
}

/// A `core.bigFileThreshold` that does not parse, for the renderers of a diff queue: the
/// `die()` belongs to the first pair whose flush asks for the value, and what was written for
/// the pairs ahead of it stays.
pub(crate) struct ThresholdRefusal {
    message: String,
    /// The check-in pipeline `would_convert_to_git_filter_fd()` asks.
    filter: Option<super::convert_to_git::WorktreeFilter>,
}

impl ThresholdRefusal {
    /// `None` when the value parses, which is when there is nothing to look for.
    pub(crate) fn new(repo: &gix::Repository) -> Option<Self> {
        let message = crate::config::big_file_threshold_refusal(repo)?;
        Some(ThresholdRefusal { message, filter: None })
    }

    /// The message after `fatal: ` when flushing the pair `one`, `two` asks for the threshold.
    pub(crate) fn at(
        &mut self,
        conv: &mut super::cat_file::Textconv<'_>,
        one: &Side<'_>,
        two: &Side<'_>,
        flush: Flush,
    ) -> Result<Option<String>> {
        // `run_diff()` renders a type change as a deletion and a creation (diff.c:5052-5066).
        if matches!(flush, Flush::Patch { .. }) && one.mode != 0 && two.mode != 0 && (one.mode ^ two.mode) & S_IFMT != 0 {
            let absent = |side: &Side<'_>| Side { path: BStr::new(&[]), mode: 0, ..side.clone() };
            return Ok(match self.at(conv, one, &absent(one), flush)? {
                None => self.at(conv, &absent(two), two, flush)?,
                died => died,
            });
        }
        let repo = conv.repo();
        let asked = self.hashes(repo, one) || self.hashes(repo, two) || judges(conv, one, two, flush)?;
        Ok(asked.then(|| self.message.clone()))
    }

    /// `diff_fill_oid_info()` (diff.c:4969-4986): `index_path()` hashes a regular work-tree file
    /// through `index_fd()`, which asks unless a required filter driver streams the path
    /// (object-file.c:952-957).
    fn hashes(&mut self, repo: &gix::Repository, side: &Side<'_>) -> bool {
        if !side.worktree || side.mode & S_IFMT != S_IFREG || worktree_file_size(repo, side.path).is_none() {
            return false;
        }
        if self.filter.is_none() {
            self.filter = super::convert_to_git::WorktreeFilter::new(repo, false, false).ok();
        }
        !self
            .filter
            .as_mut()
            .is_some_and(|f| f.would_convert_to_git_filter_fd(repo, &gix::path::from_bstr(side.path)))
    }
}

/// [`ThresholdRefusal::at`] for a renderer that looks one pair at a time, with attribute stacks of
/// its own: git's checks have already reported whatever a `.gitattributes` holds.
pub(crate) fn threshold_refusal_at(
    repo: &gix::Repository,
    one: &Side<'_>,
    two: &Side<'_>,
    flush: Flush,
) -> Result<Option<String>> {
    Ok(first_threshold_refusal(repo, std::iter::once(Some((one.clone(), two.clone(), flush))))?.map(|(_, message)| message))
}

/// The first pair of a queue that [`ThresholdRefusal::at`] stops at, with its position. `None` in
/// `pairs` is a pair that is never filled, such as an unmerged one.
pub(crate) fn first_threshold_refusal<'a>(
    repo: &gix::Repository,
    pairs: impl Iterator<Item = Option<(Side<'a>, Side<'a>, Flush)>>,
) -> Result<Option<(usize, String)>> {
    gix::attrs::search::without_parse_reports(|| {
        let Some(mut refusal) = ThresholdRefusal::new(repo) else { return Ok(None) };
        let mut conv = super::cat_file::Textconv::new(repo)?;
        for (i, pair) in pairs.enumerate() {
            let Some((one, two, flush)) = pair else { continue };
            if let Some(message) = refusal.at(&mut conv, &one, &two, flush)? {
                return Ok(Some((i, message)));
            }
        }
        Ok(None)
    })
}

/// Whether the `diff_filespec_is_binary()` calls of one flush ask for the threshold.
fn judges(conv: &mut super::cat_file::Textconv<'_>, one: &Side<'_>, two: &Side<'_>, flush: Flush) -> Result<bool> {
    // Whether a side a converter handles is passed over, as `builtin_diff()` passes it.
    let skip_converted = match flush {
        // `diff_filespec_is_binary(one) || diff_filespec_is_binary(two)` (diff.c:4192-4193).
        Flush::Stat => false,
        // `fill_mmfile()` loads both sides ahead of the one call (diff.c:4283-4293).
        Flush::Check | Flush::External | Flush::Patch { loads: true, .. } => return Ok(false),
        // `goto free_ab_and_return` ahead of the test (diff.c:3938-3942).
        Flush::Patch { irreversible_delete: true, .. } if two.mode == 0 => return Ok(false),
        // diff.c:3925-3927 for a rewrite, :3943-3945 for every pair but `--text`'s.
        Flush::Patch { rewrite: false, text: true, .. } => return Ok(false),
        Flush::Patch { .. } => true,
    };
    for side in [one, two] {
        if skip_converted && side.textconv && side.mode != 0 && conv.has_textconv(side.path)? {
            continue;
        }
        match asks(conv, side)? {
            Ask::Threshold => return Ok(true),
            Ask::Binary => return Ok(false),
            Ask::Settled => {}
        }
    }
    Ok(false)
}

/// What `diff_filespec_is_binary()` consults for a side.
enum Ask {
    /// The driver, which says the side is binary.
    Binary,
    /// Nothing that can die.
    Settled,
    /// `core.bigFileThreshold`.
    Threshold,
}

fn asks(conv: &mut super::cat_file::Textconv<'_>, side: &Side<'_>) -> Result<Ask> {
    Ok(match conv.binary_attr(side.path)? {
        Some(true) => Ask::Binary,
        Some(false) => Ask::Settled,
        // `diff_populate_filespec()` answers a gitlink, a work-tree symlink and an empty
        // work-tree file before it reaches the threshold (diff.c:4502-4531).
        None if side.mode == 0 || side.judged || side.mode & S_IFMT == S_IFGITLINK => Ask::Settled,
        None if side.worktree && worktree_file_size(conv.repo(), side.path).is_none_or(|size| size == 0) => {
            Ask::Settled
        }
        None => Ask::Threshold,
    })
}

/// The size of the regular file `lstat()` finds at `path` in the work tree.
fn worktree_file_size(repo: &gix::Repository, path: &BStr) -> Option<u64> {
    let meta = std::fs::symlink_metadata(repo.workdir()?.join(gix::path::from_bstr(path))).ok()?;
    meta.is_file().then(|| meta.len())
}

/// Total added and removed lines, for `--stat`. Uses the same hunk machinery as
/// the patch so the two can never disagree about what changed.
pub(crate) fn count_changed_lines(old: &[u8], new: &[u8]) -> Result<(usize, usize)> {
    let input = InternedInput::new(old, new);
    let diff = diff_with_slider_heuristics(Algorithm::Myers, &input);
    let counter = LineCounter {
        added: 0,
        deleted: 0,
    };
    Ok(UnifiedDiff::new(&diff, &input, counter, ContextSize::symmetrical(3)).consume()?)
}

/// [`count_changed_lines`] with a whitespace rule applied to the *comparison* only,
/// the way `-w`/`-b`/`--ignore-space-at-eol` work: every line is normalized before
/// the two sides are matched up, so a line whose only change is whitespace pairs
/// with its counterpart and drops out of the tally.
///
/// The history commands need this because git computes their `--stat` counts from
/// the same pairs the patch would print — a commit whose whole diff is whitespace
/// leaves the queue empty under `-w`, and the stat, name and raw formats then have
/// nothing to report.
pub(crate) fn count_changed_lines_ws(
    old: &[u8],
    new: &[u8],
    ws: super::diff::Whitespace,
) -> Result<(usize, usize)> {
    if ws == super::diff::Whitespace::Keep {
        return count_changed_lines(old, new);
    }
    let norm = |data: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for line in super::diff::byte_lines(data) {
            out.extend_from_slice(&super::diff::normalize_line(line, ws));
            out.push(b'\n');
        }
        out
    };
    count_changed_lines(&norm(old), &norm(new))
}

/// Counts changed lines, ignoring context.
struct LineCounter {
    added: usize,
    deleted: usize,
}

impl ConsumeHunk for LineCounter {
    type Out = (usize, usize);

    fn consume_hunk(&mut self, _header: HunkHeader, lines: &[(DiffLineKind, &[u8])]) -> std::io::Result<()> {
        for &(kind, _) in lines {
            match kind {
                DiffLineKind::Add => self.added += 1,
                DiffLineKind::Remove => self.deleted += 1,
                DiffLineKind::Context => {}
            }
        }
        Ok(())
    }

    fn finish(self) -> (usize, usize) {
        (self.added, self.deleted)
    }
}
