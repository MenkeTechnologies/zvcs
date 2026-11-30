//! The diffcore rename/copy/break passes.
//!
//! The port of diffcore-rename.c, diffcore-delta.c and diffcore-break.c lives in
//! [`gix::diff::diffcore_rename`], where merge-ort's rename detection in `gix-merge`
//! runs the same code as `git diff`. What stays here is what needs the repository or
//! the process: reading `diff.renames`, and reading blobs the way
//! `diff_populate_filespec()` does through the object database.

use gix::bstr::ByteSlice;
use gix::hash::ObjectId;

pub use gix::diff::diffcore_rename::*;

/// `diff.c`'s `git_config_rename()`: the `diff.renames` value.  A missing value is
/// `DIFF_DETECT_RENAME`; `copies`/`copy` (case-blind) is `DIFF_DETECT_COPY`; anything
/// else goes through `git_config_bool()`, which reads git's full boolean grammar
/// (`0x1` and `1k` are true, `0x0` is false) and `die()`s on anything outside it.
pub fn config_rename(value: Option<&gix::bstr::BStr>) -> u8 {
    let Some(v) = value else {
        return DETECT_RENAME;
    };
    let s = v.to_str_lossy();
    if s.eq_ignore_ascii_case("copies") || s.eq_ignore_ascii_case("copy") {
        return DETECT_COPY;
    }
    match crate::optint::maybe_bool(&s) {
        Some(true) => DETECT_RENAME,
        Some(false) => 0,
        // `git_config_bool()`'s `die()`: every caller of this is deep inside a
        // diff setup that has no way to report, which is why git exits here too.
        None => {
            eprintln!("fatal: bad boolean config value '{s}' for 'diff.renames'");
            crate::hosted::exit(128);
        }
    }
}

/// [`Content::populate`] of a side the object database holds; `None` is an object no source
/// produced.
pub fn populate_from_odb(repo: &gix::Repository, oid: ObjectId) -> Option<Populated> {
    Some(match super::filespec::read_content_or_null(&repo.objects, oid)? {
        Ok(data) => Populated::Data(data),
        Err(size) => Populated::Null(size),
    })
}

/// The object-database side of `diff_populate_filespec()`: every spec of a
/// tree-to-tree queue names a blob that is already in the odb, so the size comes
/// from the object header and the bytes from the object itself. A spec whose id
/// is not a blob (a gitlink, whose "content" git synthesises elsewhere) reports
/// no size, which is git's `diff_populate_filespec()` failing the same way.
pub struct OdbContent<'a> {
    pub repo: &'a gix::Repository,
}

impl Content for OdbContent<'_> {
    fn size(&mut self, spec: &FileSpec) -> Option<u64> {
        let header = self.repo.find_header(spec.oid).ok()?;
        (header.kind() == gix::object::Kind::Blob).then(|| header.size())
    }

    fn data(&mut self, spec: &FileSpec) -> Option<Vec<u8>> {
        self.repo.find_object(spec.oid).ok().map(|o| o.detach().data)
    }

    fn populate(&mut self, spec: &FileSpec) -> Option<Populated> {
        populate_from_odb(self.repo, spec.oid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `parse_rename_score()` maps the three spellings git accepts onto the same
    /// internal `MAX_SCORE` units.
    #[test]
    fn rename_score_spellings() {
        assert_eq!(parse_rename_score("50").0, 30000);
        assert_eq!(parse_rename_score("50%").0, 30000);
        assert_eq!(parse_rename_score(".5").0, 30000);
        assert_eq!(parse_rename_score("").0, 0);
        // Without a `%`, `parse_num` divides by the scale it accumulated while
        // reading the digits, so `100` is 100/1000 — ten percent, not a hundred.
        // Verified against stock git: `-M100` detects a 50%-similar rename while
        // `-M100%` does not.
        assert_eq!(parse_rename_score("100").0, 6000);
        assert_eq!(parse_rename_score("100%").0, 60000);
        // Anything past the number is handed back for the caller to reject.
        assert_eq!(parse_rename_score("50/70").1, "/70");
    }

    /// `-B<n>/<m>` packs the two scores into one int the way `diff_opt_break_rewrites`
    /// does, and rejects a trailing garbage suffix.
    #[test]
    fn break_opt_packing() {
        assert_eq!(parse_break_opt("").unwrap(), 0);
        assert_eq!(parse_break_opt("50").unwrap(), 30000);
        assert_eq!(parse_break_opt("50/60").unwrap(), 30000 | (36000 << 16));
        assert!(parse_break_opt("50x").is_err());
    }

    /// Identical content is a perfect copy: every chunk of dst came from src.
    #[test]
    fn identical_content_scores_max() {
        let body = b"alpha\nbeta\ngamma\ndelta\n".repeat(20);
        let (copied, added) = diffcore_count_changes(&body, true, &body, true);
        assert_eq!(copied, body.len() as u64);
        assert_eq!(added, 0);
    }

    /// Disjoint content shares nothing.
    #[test]
    fn disjoint_content_scores_zero() {
        let (a, b) = (b"one\ntwo\nthree\n".repeat(30), b"xxx\nyyy\nzzz\n".repeat(30));
        let (copied, _) = diffcore_count_changes(&a, true, &b, true);
        assert_eq!(copied, 0);
    }

    /// Appending to a file leaves every original byte "copied" and counts only the
    /// appended bytes as literally added — the property the whole estimator rests on.
    #[test]
    fn appended_tail_is_literal_added() {
        let base: Vec<u8> = b"line\n".repeat(50);
        let mut grown = base.clone();
        grown.extend_from_slice(&b"new\n".repeat(10));
        let (copied, added) = diffcore_count_changes(&base, true, &grown, true);
        assert_eq!(copied, base.len() as u64);
        assert_eq!(added, 40);
    }

    /// The table grows past its initial 512 buckets without losing counts.
    #[test]
    fn spanhash_rehashes_without_losing_counts() {
        let mut body = Vec::new();
        for i in 0..5000 {
            body.extend_from_slice(format!("unique line number {i}\n").as_bytes());
        }
        let (copied, added) = diffcore_count_changes(&body, true, &body, true);
        assert_eq!(copied, body.len() as u64);
        assert_eq!(added, 0);
    }

    /// CR is skipped inside CRLF for text, so a CRLF file and its LF twin hash alike;
    /// binary content keeps it.
    #[test]
    fn crlf_is_normalized_for_text_only() {
        let lf: Vec<u8> = b"alpha\nbeta\n".repeat(20);
        let crlf: Vec<u8> = b"alpha\r\nbeta\r\n".repeat(20);
        assert_eq!(diffcore_count_changes(&lf, true, &crlf, true), (lf.len() as u64, 0));
        assert_eq!(diffcore_count_changes(&lf, false, &crlf, false).0, 0);
    }

    /// `similarity_index` is what the `similarity index <n>%` header prints.
    #[test]
    fn similarity_index_percentages() {
        assert_eq!(similarity_index(60000), 100);
        assert_eq!(similarity_index(30000), 50);
        assert_eq!(similarity_index(0), 0);
        assert_eq!(similarity_index(59999), 99);
    }
}
