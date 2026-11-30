//! `convert_to_git()` (convert.c): the content filters a worktree file passes
//! through on its way into the object database.
//!
//! `.gitattributes` `clean` drivers, `working-tree-encoding`, `ident` and the EOL
//! normalization `text`/`core.autocrlf` ask for all run here, so a repository that
//! normalizes line endings gets the same blob out of this port that it gets out of
//! git. Every command that hashes worktree content — `add`, `stage` — goes through
//! one [`WorktreeFilter`], because a blob that differs by a single `\r` is a
//! different object id and the two commands are the same command in git.

use anyhow::Result;

/// The filter pipeline plus the attribute stack and index state it needs.
///
/// This is `gix::filter::Pipeline` taken apart with `into_parts()`: the plumbing
/// pipeline has to be driven directly because [`WorktreeFilter::convert`] needs to
/// vary the `index_object` callback, which the facade hard-codes.
pub(crate) struct WorktreeFilter {
    pipeline: gix::filter::plumbing::Pipeline,
    attrs: gix::worktree::Stack,
    index: gix::index::State,
    /// `HASH_RENORMALIZE`: see [`WorktreeFilter::convert`].
    renormalize: bool,
    /// `attrs` answers `convert_attrs()`' check, whose one stack the process shares
    /// ([`crate::unpack_sparse::convert_attrs`]): it parses quietly, and every lookup asks that
    /// stack first, which reports what a frame it reads refuses. A pipeline handed a stack of its
    /// own ([`WorktreeFilter::with_attributes`]) reports through that stack instead.
    convert_check: bool,
}

impl WorktreeFilter {
    /// Build the pipeline for `repo`.
    ///
    /// `roundtrip_check` turns on the `core.safecrlf` round-trip test — the
    /// `in the working copy of '<p>', CRLF will be replaced by LF …` warning and,
    /// under `core.safecrlf=true`, the refusal that goes with it.
    ///
    /// In git that test rides on `INDEX_WRITE_OBJECT` (`get_conv_flags()`), which
    /// `add_to_index()` computes as `pretend ? 0 : INDEX_WRITE_OBJECT`
    /// (read-cache.c:723) — so a dry run and an intent-to-add never raise it, and
    /// `INDEX_RENORMALIZE` bypasses it outright by returning `CONV_EOL_RENORMALIZE`
    /// on its own. That is a property of the *caller's mode*, not of who happens to
    /// deposit the blob: git hashes and stores in one `index_path()` call, while
    /// this port splits the run into a scan that only computes ids and a later pass
    /// that writes them. Tying the check to "this pipeline writes objects" put it on
    /// the wrong half — the scan is the pass that stands in for `index_path()`, so
    /// the flag is the caller's to set and is deliberately independent of any write.
    pub(crate) fn new(
        repo: &gix::Repository,
        roundtrip_check: bool,
        renormalize: bool,
    ) -> Result<Self> {
        // The stack built here parses quietly for good: `convert_check`.
        let (pipeline, index) = gix::attrs::search::without_parse_reports(|| repo.filter_pipeline(None))?;
        let (mut pipeline, attrs) = pipeline.into_parts();
        if !roundtrip_check || renormalize {
            pipeline.options_mut().crlf_roundtrip_check =
                gix::filter::plumbing::pipeline::CrlfRoundTripCheck::Skip;
        }
        Ok(WorktreeFilter {
            pipeline,
            attrs,
            // `gix_index::File` derefs to the `State` the pipeline reads.
            index: index.into_owned().into(),
            renormalize,
            convert_check: true,
        })
    }

    /// The pipeline `ce_compare_data()` hashes a file through (read-cache.c:231-245), its
    /// `index_fd()` passing no flags, so without the round-trip check, and reading attributes from
    /// `attrs` rather than as a check-in does.
    pub(crate) fn with_attributes(repo: &gix::Repository, attrs: gix::worktree::Stack) -> Result<Self> {
        let mut filter = Self::new(repo, false, false)?;
        filter.attrs = attrs;
        filter.convert_check = false;
        Ok(filter)
    }

    /// The pipeline `diff_populate_filespec()` reads a worktree side through
    /// (diff.c:4483-4489):
    ///
    /// ```c
    /// int conv_flags = global_conv_flags_eol;
    /// /*
    ///  * demote FAIL to WARN to allow inspecting the situation
    ///  * instead of refusing.
    ///  */
    /// if (conv_flags & CONV_EOL_RNDTRP_DIE)
    ///         conv_flags = CONV_EOL_RNDTRP_WARN;
    /// ```
    ///
    /// so `core.safecrlf=true` warns where `git add` would die.
    pub(super) fn for_diff(repo: &gix::Repository) -> Result<Self> {
        let mut filter = Self::new(repo, true, false)?;
        demote_roundtrip_die(filter.pipeline.options_mut());
        Ok(filter)
    }

    /// The pipeline `git apply` reads a worktree pre-image through — `read_old_data()`,
    /// apply.c:2401-2427.
    ///
    /// It passes `istate = NULL` deliberately ("git apply" without "--index/--cached" should never
    /// look at the index), which is what `renormalize` models here: no index version of the file is
    /// offered, so `crlf_to_git()`'s `has_crlf_in_index()` guard cannot fire. `keep_crlf` is
    /// `patch->crlf_in_old` (apply.c:2404): when the patch's own context and removed lines already
    /// end `\r\n`, the end-of-line conversion is skipped whole, because normalizing a CRLF file
    /// the patch was made against would make every one of those lines miss.
    ///
    /// The round-trip check is off: the flags `read_old_data()` passes carry neither
    /// `CONV_EOL_RNDTRP_WARN` nor `CONV_EOL_RNDTRP_DIE`, and nothing here is written to the object
    /// database.
    pub(super) fn for_apply_preimage(repo: &gix::Repository, keep_crlf: bool) -> Result<Self> {
        let mut filter = Self::new(repo, false, true)?;
        if keep_crlf {
            filter.pipeline.options_mut().eol_conversion =
                gix::filter::plumbing::pipeline::EolConversion::KeepCrlf;
        }
        Ok(filter)
    }

    /// `would_convert_to_git_filter_fd()` (convert.c:1386-1403): `rela_path` has a `required`
    /// filter driver, so `index_fd()` hashes it through `index_stream_convert_blob()` and never
    /// reads `core.bigFileThreshold` for it (object-file.c:952-957). A lookup that fails counts as
    /// no driver; the conversion that follows reports it.
    pub(crate) fn would_convert_to_git_filter_fd(&mut self, repo: &gix::Repository, rela_path: &std::path::Path) -> bool {
        self.convert_attrs(repo, rela_path);
        let Ok(entry) = self.attrs.at_path(rela_path, None, &repo.objects) else {
            return false;
        };
        self.pipeline
            .would_convert_to_git_filter_fd(rela_path, &mut |_, attrs| {
                entry.matching_attributes(attrs);
            })
            .unwrap_or(false)
    }

    /// Convert the worktree bytes of `rela_path` to their stored form.
    ///
    /// Under `--renormalize` the `text=auto` guard is switched off: git normally
    /// leaves a file's line endings alone when the blob already in the index holds
    /// CRLF, so that a mixed-ending file is not rewritten behind the user's back
    /// (`crlf_to_git()` consults `has_crlf_in_index()`). `CONV_EOL_RENORMALIZE`
    /// skips that check — it is the whole purpose of the flag — which here means
    /// telling the pipeline that no index version of the file is available.
    pub(crate) fn convert(
        &mut self,
        repo: &gix::Repository,
        rela_path: &std::path::Path,
        bytes: &[u8],
    ) -> std::result::Result<Vec<u8>, ConvertError> {
        use std::io::Read;
        self.convert_attrs(repo, rela_path);
        let entry = self
            .attrs
            .at_path(rela_path, None, &repo.objects)
            .map_err(|e| ConvertError(e.to_string()))?;
        let renormalize = self.renormalize;
        let index = &self.index;
        let mut index_object =
            |buf: &mut Vec<u8>| -> std::result::Result<Option<()>, Box<dyn std::error::Error + Send + Sync>> {
                if renormalize {
                    return Ok(None);
                }
                use gix::objs::Find as _;
                let unix = gix::path::to_unix_separators_on_windows(gix::path::into_bstr(rela_path));
                let Some(entry) = index.entry_by_path(unix.as_ref()) else {
                    return Ok(None);
                };
                let obj = repo.objects.try_find(&entry.id, buf)?;
                Ok(obj.filter(|obj| obj.kind == gix::object::Kind::Blob).map(|_| ()))
            };
        let mut outcome = self
            .pipeline
            .convert_to_git(
                bytes,
                rela_path,
                &mut |_, attrs| {
                    entry.matching_attributes(attrs);
                },
                &mut index_object,
            )
            .map_err(|e| ConvertError(e.to_string()))?;
        let mut converted = Vec::with_capacity(bytes.len());
        outcome.read_to_end(&mut converted).map_err(|e| ConvertError(e.to_string()))?;
        Ok(converted)
    }

    /// `convert_attrs()` (convert.c:1325-1337) of `rela_path` on the stack the process shares,
    /// ahead of this pipeline's own quiet lookup.
    fn convert_attrs(&self, repo: &gix::Repository, rela_path: &std::path::Path) {
        if self.convert_check {
            crate::unpack_sparse::convert_attrs(
                repo,
                gix::path::to_unix_separators_on_windows(gix::path::into_bstr(rela_path)).as_ref(),
                crate::unpack_sparse::Istate::Current,
                crate::unpack_sparse::Direction::Checkin,
            );
        }
    }
}

/// `diff_populate_filespec()`'s `CONV_EOL_RNDTRP_DIE` → `CONV_EOL_RNDTRP_WARN`
/// (diff.c:4483-4489) on a pipeline's options. See [`WorktreeFilter::for_diff`].
pub(super) fn demote_roundtrip_die(options: &mut gix::filter::plumbing::pipeline::Options) {
    use gix::filter::plumbing::pipeline::CrlfRoundTripCheck;
    if options.crlf_roundtrip_check == CrlfRoundTripCheck::Fail {
        options.crlf_roundtrip_check = CrlfRoundTripCheck::Warn;
    }
}

/// A conversion that could not be performed — in practice `core.safecrlf=true`
/// refusing a round trip, which git reports as a `fatal:` naming the path and
/// exits 128 with nothing staged.
pub(crate) struct ConvertError(String);

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
