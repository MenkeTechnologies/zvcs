//! `git diff-files` — compare the files in the working tree against the index.
//!
//! ### Why the change *list* is a stat comparison, not a content comparison
//!
//! `run_diff_files()` (diff-lib.c) calls `ie_match_stat()` and queues a filepair
//! for every entry whose cached stat data no longer matches the filesystem, with
//! the destination object id left unset. Nothing is hashed, so a file whose bytes
//! are identical to the staged blob is still listed as modified and the
//! destination column is the null id:
//!
//! ```text
//! $ cp -R repo copy && cd copy && git diff-files
//! :100644 100644 45b983be…  0000000000…  M    a.txt
//! ```
//!
//! gitoxide's high-level `Repository::status()` iterator answers a different
//! question: it re-hashes on a stat mismatch and swallows the resulting
//! `EntryStatus::NeedsUpdate` items inside `Iter::maybe_keep_index_change` so
//! callers only see real content changes. This module therefore drives the
//! lower-level `Repository::index_worktree_status()` with a [`StatOnly`] blob
//! comparator that reports a difference without reading content. gix's own fast
//! path still returns "unchanged" before the comparator is consulted whenever the
//! stat data matches and the entry is not racily clean, so the result is git's
//! rule. The one case where git *does* read content is a racy entry — one whose
//! mtime is at or after the index timestamp, where the stat comparison cannot be
//! trusted — and [`StatOnly`] reproduces `ce_modified_check_fs()` there.
//!
//! ### Content-driven output rides on top of that list
//!
//! Everything that inspects bytes — `-p`, `--stat`, `--numstat`, `--shortstat`,
//! `--dirstat`, `--summary`, `--check`, `-S`/`-G`, and the whitespace-ignoring
//! family — runs a second pass that diffs the staged blob against the worktree
//! file through gix's blob pipeline. That reproduces git's layering exactly:
//!
//!   * `builtin_diffstat()` drops a `M` entry whose add/delete counts are both
//!     zero and whose mode is unchanged, which is why `git diff-files --stat` is
//!     silent on a tree that is merely stat-dirty while `--raw` still lists it.
//!   * `-w`/`-b`/`--ignore-space-at-eol`/`--ignore-cr-at-eol`/`-I` set
//!     `diff_from_contents`, and `diff_flush()` then runs each pair through
//!     `diff_flush_patch_quietly()` before printing it — dropping content-identical
//!     pairs from `--raw`/`--name-only` output and filling in the destination id
//!     that the patch machinery hashed on the way.
//!   * `--dirstat` (without `=lines`) scores damage with `diffcore_count_changes()`
//!     from diffcore-delta.c, ported verbatim below; `--dirstat-by-file` charges
//!     every changed path one unit and never reads content.
//!
//! ### Supported invocations (stdout is byte-identical to stock git)
//!
//!   * `git diff-files` / `--raw` — `:<srcmode> <dstmode> <srcsha> <dstsha> <status>\t<path>`.
//!   * `--name-only`, `--name-status`, `-z`, `--abbrev[=<n>]`, `--no-abbrev`, `--full-index`.
//!   * `-p`/`-u`/`--patch`, `--patch-with-raw`, `--patch-with-stat`, `-U<n>`/`--unified=<n>`.
//!   * `--stat[=<w>[,<n>[,<c>]]]`, `--stat-width=`, `--stat-name-width=`,
//!     `--stat-count=`, `--stat-graph-width=`, `--compact-summary`,
//!     `--numstat`, `--shortstat`.
//!   * `--dirstat[=<params>]`, `--dirstat-by-file[=<params>]`, `--cumulative`.
//!   * `--summary`, `--check`.
//!   * `-w`, `-b`, `--ignore-space-at-eol`, `--ignore-cr-at-eol`.
//!   * `--diff-algorithm=<myers|minimal|patience|histogram|default>` (matched
//!     case-insensitively) and the `--minimal` / `--patience` / `--histogram` aliases
//!     select the xdiff algorithm the content pass runs; an unknown value is exit 129
//!     `error: option diff-algorithm accepts "myers", "minimal", "patience" and
//!     "histogram"`. `diff.algorithm` is deliberately *not* read: it belongs to
//!     `git_diff_ui_config()`, which plumbing never calls.
//!   * `-R`, `--diff-filter=<letters>`, `-S<string>`, `-G<regex>`, `--pickaxe-all`,
//!     `--pickaxe-regex`, `--find-object=<id>`. `-G`, `-I` and `-S --pickaxe-regex`
//!     compile with `regex::bytes` (Unicode off, byte semantics) to mirror git's
//!     `regcomp`; `--find-object` is `pickaxe_match()`'s objfind branch and, because
//!     git never hashes the worktree side for objfind, matches on the staged blob id.
//!   * `-M[<n>]`/`--find-renames[=<n>]`, `-C[<n>]`/`--find-copies[=<n>]` (twice for
//!     `--find-copies-harder`), `-B[<n>[/<m>]]`/`--break-rewrites[=…]`, `-l<n>`,
//!     `--no-renames`, `--[no-]rename-empty`: `diffcore_std()`'s break, rename and
//!     merge-broken passes, run through the shared `diffcore-rename.c` /
//!     `diffcore-break.c` port in [`super::diffcore_rename`] over the queue
//!     `run_diff_files()` builds, after `-R` and the `--relative` narrowing and
//!     before the pickaxe, `-O`, the rotation and `--diff-filter` (whose `B` names a
//!     scored modification). A destination is a worktree file, a source an index
//!     entry; `--find-copies-harder` also queues every unchanged entry as
//!     `diff_same()` does. An unmerged pair is a destination too: given a deleted
//!     file as its source it prints as `U100 <source>` with the hashed worktree id,
//!     and the source drops out. Every format carries the second name:
//!     `R<nnn>`/`C<nnn>` with both paths in `--raw`/`--name-status`,
//!     `pprint_rename()`'s `{old => new}` in `--stat`/`--numstat`, ` rename`/` copy`/
//!     ` rewrite` in `--summary`, and `similarity index`/`dissimilarity index` with a
//!     whole-file `emit_rewrite_diff()` body in the patch. `diff.renameLimit` sets the
//!     `-l` default and a cut-short matrix gets `diff_warn_rename_limit()`'s warning.
//!     One simplification: the patch's funcname and textconv driver is looked up
//!     by `p->one->path` for both sides, where `builtin_diff()` looks `two` up by its
//!     own name; the two differ only for a rename across paths whose attributes
//!     name different drivers.
//!   * `-O<orderfile>` reorders the queued pairs by the order file's glob patterns
//!     (`diffcore_order`); `--output=<file>` writes every rendered byte to `<file>`.
//!   * `-c`/`--cc` and the free combined diff `git diff-files -p` produces for a
//!     conflict: `run_diff_files()` routes an unmerged path that kept both stage #2
//!     and stage #3 through `show_combined_diff()`, so the patch is a `diff --cc`
//!     (or `diff --combined` under a bare `-c`) and, when a raw/name format is also
//!     on, the record is the `::`-prefixed combined form.
//!   * `-0`/`-1`/`-2`/`-3` (any spelling of `--max-count`), `--base`/`--ours`/`--theirs`
//!     (unmerged stage selection).
//!   * `--color[=always|auto|never]`/`--no-color` and `--ws-error-highlight=<kind>`:
//!     the patch and the stat graph are painted from the `color.diff.*` slots, with
//!     git's `ws.c` whitespace-error markup driven by `core.whitespace`.
//!   * `--exit-code`, `--quiet`, `-s`/`--no-patch`.
//!   * `--line-prefix=<s>`, `--rotate-to=<p>`, `--skip-to=<p>`, `--relative[=<p>]`/`--no-relative`.
//!   * `--ignore-submodules[=all|dirty|untracked|none]`.
//!   * `[--] <pathspec>...`, including magic (`:!`, `:(icase)`, `:(glob)`) and globs,
//!     with the same revision-vs-path disambiguation git performs: an argument that
//!     resolves to a revision is a usage error (129), one that is neither a revision
//!     nor an existing path is `fatal: ambiguous argument` (128). A range (`A..B`,
//!     `A...B`) and a `^`-marked operand go through the same `handle_dotdot_1()` /
//!     `handle_revision_arg_1()` ports every other command uses
//!     ([`crate::objname`]): they pend objects like any other revision, so
//!     `cmd_diff_files()`'s "no pending object" check answers them with the usage
//!     text, while a range whose endpoint objects are missing is
//!     `fatal: Invalid revision range …` and `^nosuch` is `fatal: bad revision '^nosuch'`.
//!
//! `--ignore-blank-lines` is `XDF_IGNORE_BLANK_LINES`: `xdl_mark_ignorable_lines()`
//! marks a change group whose every pre- and post-image record is blank, and
//! `xdl_mark_ignorable_regex()` ORs `-I<re>`'s verdict on top ("Do not override
//! --ignore-blank-lines"). It is not one of `XDF_WHITESPACE_FLAGS`, so
//! `diff_from_contents` stays clear and the raw and name listings keep every pair;
//! only the content formats lose a file whose every change group was ignorable —
//! header included, since `builtin_diff()` hands a plain modification's header to
//! `ecbdata.header` and only the first hunk line flushes it.
//!
//! ### Not implemented (bailed on with a precise message, never faked)
//!
//!   * `--binary` for content that is actually binary (the `GIT binary patch`
//!     literal/delta encoding is not produced).
//!
//! `--submodule[=<format>]` is honored in full: `short` renders the gitlink pair as the
//! synthetic `Subproject commit <oid>` blobs, and `log`/`diff` take `builtin_diff()`'s
//! two submodule branches (diff.c:3870) through the renderers shared with `git diff`
//! ([`super::diff_pairs::show_submodule_diff_summary`] and
//! [`super::diff::submodule_inline_section`]).
//!
//! Submodule dirtiness follows `repo_diff_setup()` (diff.c:5169-5170): with no
//! `--ignore-submodules` on the command line, untracked files inside a submodule are
//! *not* damage, so a submodule holding nothing but an untracked file is neither
//! `-dirty` nor a reported pair.

use anyhow::Result;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice};
use gix::diff::blob::pipeline::{Mode, WorktreeRoots};
use gix::diff::blob::platform::prepare_diff::Operation;
use gix::diff::blob::{Algorithm, InternedInput, ResourceKind};
use gix::hash::ObjectId;
use gix::objs::tree::EntryKind;
use gix::prelude::ObjectIdExt;
use regex::bytes::Regex;

use super::diff_color;
use super::diffcore_rename;
use super::diff_pickaxe;
use super::filespec::Flush;
use super::diffstat::{self, StatWidths};
use super::worktree_filespec::{set_absent_resource, subproject_image};

// ---------------------------------------------------------------------------
// output formats — mirrors DIFF_FORMAT_* in diff.h
// ---------------------------------------------------------------------------

const F_RAW: u32 = 1 << 0;
const F_NUMSTAT: u32 = 1 << 1;
const F_DIFFSTAT: u32 = 1 << 2;
const F_SHORTSTAT: u32 = 1 << 3;
const F_DIRSTAT: u32 = 1 << 4;
const F_NAME: u32 = 1 << 5;
const F_NAME_STATUS: u32 = 1 << 6;
const F_CHECKDIFF: u32 = 1 << 7;
const F_SUMMARY: u32 = 1 << 8;
const F_PATCH: u32 = 1 << 9;
const F_NO_OUTPUT: u32 = 1 << 10;

/// Formats whose records depend on file content rather than on stat data.
const F_CONTENT: u32 = F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT | F_DIRSTAT | F_SUMMARY | F_PATCH;

/// Output-format flags whose git option is an `OPT_BITOP` that *clears*
/// `DIFF_FORMAT_NO_OUTPUT` when it fires. `--name-only`/`--name-status`/`--check`
/// are plain `OPT_BIT`s and are deliberately excluded — they never clear it, which
/// is why `-s --name-only` dies while `-s --raw` prints raw.
const F_POSITIVE: u32 = F_RAW | F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT | F_DIRSTAT | F_SUMMARY | F_PATCH;

/// Every output-format bit `-s`/`--no-patch` clears when it sets `NO_OUTPUT`.
const F_ALL_FORMATS: u32 = F_POSITIVE | F_NAME | F_NAME_STATUS | F_CHECKDIFF;

/// How lines are compared, mirroring xdiff's `XDF_*` whitespace flags.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whitespace {
    Keep,
    /// `-w` / `--ignore-all-space`: every whitespace byte is ignored.
    IgnoreAll,
    /// `-b` / `--ignore-space-change`: runs of whitespace collapse to one space,
    /// trailing whitespace is ignored.
    IgnoreChange,
    /// `--ignore-space-at-eol`: only trailing whitespace is ignored.
    IgnoreAtEol,
    /// `--ignore-cr-at-eol`: a single CR before the line terminator is ignored.
    IgnoreCrAtEol,
}

/// How the change list should be rendered.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    /// `:<srcmode> <dstmode> <srcsha> <dstsha> <status>\t<path>` (git's default).
    Raw,
    /// `<path>`
    NameOnly,
    /// `<status>\t<path>`
    NameStatus,
}

/// `--relative[=<p>]` / `--no-relative`: `diffopt.flags.relative_name` and the
/// `diffopt.prefix` it switches on (`diff_opt_relative()`, diff.c:5884-5893).
///
/// `repo_init_revisions()` seeds the prefix with the cwd's, trailing slash
/// included, and `--relative=<p>` replaces it with `<p>` verbatim. `--no-relative`
/// only clears the flag, so `--relative=<p> --no-relative --relative` is `<p>`
/// again. `diff_setup_done()` drops the prefix when the flag is off
/// (diff.c:5270-5275).
#[derive(Default)]
struct Relative {
    name: bool,
    arg: Option<BString>,
}

/// Where the listing should be re-anchored, per `--rotate-to`/`--skip-to`.
enum Anchor {
    /// `--rotate-to=<p>`: move everything before `<p>` to the end.
    Rotate(BString),
    /// `--skip-to=<p>`: drop everything before `<p>`.
    Skip(BString),
}

fn matches_any(pats: &[diff_pickaxe::Needle], line: &[u8]) -> bool {
    pats.iter().any(|p| p.is_match(line))
}

fn strip_terminator(line: &[u8]) -> &[u8] {
    if line.last() == Some(&b'\n') {
        &line[..line.len() - 1]
    } else {
        line
    }
}

/// `-S<string>` counts occurrences; `-G<pattern>` looks at the changed lines;
/// `--find-object=<id>` keeps a pair that touches one of the named object ids.
enum PickaxeKind {
    /// `-S`: a literal count by default, a regex count under `--pickaxe-regex`.
    Occurrences(diff_pickaxe::Needle),
    /// `-G`: a regex over the added and removed lines.
    Grep(diff_pickaxe::Needle),
    /// `--find-object=<id>`: `pickaxe_match()`'s `DIFF_PICKAXE_KIND_OBJFIND` branch.
    ObjFind(Vec<ObjectId>),
}

struct Pickaxe {
    kind: PickaxeKind,
    /// `--pickaxe-all`: keep every pair when any one of them matches.
    all: bool,
}

/// `--diff-filter=<letters>`.
struct Filter {
    /// Status letters to keep.
    keep: Vec<u8>,
    /// `*`: all-or-none.
    all_or_none: bool,
}

/// The `--dirstat` parameter block.
///
/// Shared with `diff-index`, which drives the same `gather_dirstat()` port.
pub(crate) struct DirStat {
    /// Minimum share, in permille, for a directory to be listed.
    pub(crate) permille: u32,
    pub(crate) by_file: bool,
    pub(crate) by_line: bool,
    pub(crate) cumulative: bool,
}

impl Default for DirStat {
    fn default() -> Self {
        DirStat {
            permille: 30,
            by_file: false,
            by_line: false,
            cumulative: false,
        }
    }
}

/// `parse_dirstat_params()` (diff.c:141): fold a comma-separated parameter list into
/// `ds`, returning the accumulated complaint text (empty when every parameter parsed).
/// The caller decides what to do with it — `--dirstat=` dies, `diff.dirstat` warns.
///
/// An empty list is not split at all, so `--dirstat=` simply keeps the defaults.
pub(crate) fn parse_dirstat_params(params: &str, ds: &mut DirStat) -> String {
    let mut errors = String::new();
    if params.is_empty() {
        return errors;
    }
    for p in params.split(',') {
        match p {
            "changes" => {
                ds.by_line = false;
                ds.by_file = false;
            }
            "lines" => {
                ds.by_line = true;
                ds.by_file = false;
            }
            "files" => {
                ds.by_line = false;
                ds.by_file = true;
            }
            "noncumulative" => ds.cumulative = false,
            "cumulative" => ds.cumulative = true,
            _ => match parse_permille(p) {
                Some(permille) => ds.permille = permille,
                // git only reaches its `strtoul` when the first byte is a digit;
                // anything else is an unknown parameter, not a bad number.
                None if p.as_bytes().first().is_some_and(u8::is_ascii_digit) => errors
                    .push_str(&format!("  Failed to parse dirstat cut-off percentage '{p}'\n")),
                None => errors.push_str(&format!("  Unknown dirstat parameter '{p}'\n")),
            },
        }
    }
    errors
}

/// `diff.dirstat` (diff.c:521-532), which lives in `git_diff_basic_config()` and so
/// seeds *every* diff family, plumbing included: the parsed parameters land in
/// `default_diff_options` and `diff_dirstat_permille_default`, both of which
/// `repo_diff_setup()` (diff.c:5138,5150) copies into each fresh `diff_options`
/// before parse-options runs. A `--dirstat=<params>` flag therefore refines what
/// the config already chose rather than starting from git's own defaults.
///
/// The complaint text is discarded here: `crate::diff_config`'s `diff.dirstat` arm
/// already printed the one `warning()` git prints while the config is read, and a
/// second copy at diff-setup time would be a line stock never writes.
pub(crate) fn config_dirstat(repo: &gix::Repository, ds: &mut DirStat) {
    let snap = repo.config_snapshot();
    if let Some(v) = snap.string("diff.dirstat") {
        let _ = parse_dirstat_params(&v.to_str_lossy(), ds);
    }
}

/// A dirstat cut-off percentage: a whole number plus at most one significant decimal
/// digit, with any further digits read and discarded, and nothing left over — exactly
/// what `parse_dirstat_params()`'s `strtoul` walk accepts.
pub(crate) fn parse_permille(p: &str) -> Option<u32> {
    let b = p.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let end = b.iter().position(|c| !c.is_ascii_digit()).unwrap_or(b.len());
    // git reads this with `strtoul`, which saturates rather than failing; a threshold
    // that large simply never matches.
    let whole: u32 = p[..end].parse().unwrap_or(u32::MAX / 10);
    let mut permille = whole.saturating_mul(10);
    let mut rest = &b[end..];
    if rest.first() == Some(&b'.') && rest.get(1).is_some_and(u8::is_ascii_digit) {
        permille = permille.saturating_add(u32::from(rest[1] - b'0'));
        rest = &rest[2..];
        let extra = rest.iter().position(|c| !c.is_ascii_digit()).unwrap_or(rest.len());
        rest = &rest[extra..];
    }
    rest.is_empty().then_some(permille)
}

/// Parsed command-line options for a single `diff-files` invocation.
struct Opts {
    fmt: u32,
    format: Format,                // which of the raw-ish renderings F_RAW/F_NAME* selects
    nul: bool,                     // -z: NUL field/record terminators, no path quoting
    abbrev: Option<Option<usize>>, // --abbrev[=N]: None=full, Some(None)=auto, Some(Some(n))=N
    exit_code: bool,               // --exit-code/--quiet: exit 1 when anything differs
    binary: bool,                  // --binary: emit a GIT binary patch for a binary pair
    /// `-a`/`--text` (`o->flags.text`): `builtin_diff()` renders a binary pair as text.
    text: bool,
    line_prefix: Vec<u8>,          // --line-prefix=<s>, emitted before every record
    /// `--submodule[=<format>]` (`o->submodule_format`). `Short` is git's default.
    submodule_format: super::diff::SubmoduleFormat,
    anchor: Option<Anchor>,
    relative: Relative,
    /// `--ignore-submodules[=<when>]`; `None` leaves gix on its configured default.
    ignore_submodules: Option<gix::submodule::config::Ignore>,
    ctx: u32,
    ws: Whitespace,
    /// `-I<re>`: set with the whitespace family, this forces `diff_from_contents`.
    ignore_lines: Vec<diff_pickaxe::Needle>,
    /// `--ignore-blank-lines`: `XDF_IGNORE_BLANK_LINES`, which
    /// `xdl_mark_ignorable_lines()` uses to mark a change group whose every pre- and
    /// post-image record is blank. It is *not* one of `XDF_WHITESPACE_FLAGS`, so it
    /// leaves `diff_from_contents` alone and the raw and name listings keep every
    /// pair; only the content formats lose the all-blank ones.
    ignore_blank_lines: bool,
    /// A flag that rewrites content output (word diff). Harmless for raw
    /// listings, so it only bails once a content format is requested.
    content_altering: Option<String>,
    /// `--color[=<when>]` / `--no-color`; `None` defers to `color.diff` /
    /// `diff.color` / `color.ui` and the terminal test.
    color_when: Option<diff_color::ColorWhen>,
    /// `--ws-error-highlight=<kind>`, seeded from `diff.wsErrorHighlight`.
    ws_error_highlight: u32,
    /// `--color-moved*` / `--word-diff*` / `--color-words`, resolved against
    /// `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` at render time.
    move_word: diff_color::MoveWordOpts,
    /// `--src-prefix=`/`--dst-prefix=`/`--no-prefix`; `-R` swaps the two.
    src_prefix: String,
    dst_prefix: String,
    /// `--output-indicator-{new,old,context}=<c>`.
    ind_new: u8,
    ind_old: u8,
    ind_ctx: u8,
    /// `-D`/`--irreversible-delete`: a deletion shows its header and nothing else.
    irreversible_delete: bool,
    reverse: bool,
    /// `--textconv` / `--no-textconv` (`o->flags.allow_textconv`). Off by default:
    /// `cmd_diff_files()` calls `git_diff_basic_config()`, never `git_diff_ui_config()`,
    /// so a `diff.<driver>.textconv` reaches the patch only when the flag is given.
    allow_textconv: bool,
    filter: Option<Filter>,
    /// The finalized pickaxe, built after the whole line is read so `--pickaxe-regex`
    /// and `--pickaxe-all` (which may follow the `-S`/`-G`) can fold in.
    pickaxe: Option<Pickaxe>,
    /// The raw `-S`/`-G` argument, kept until the finalize pass: `b'S'` counts
    /// occurrences, `b'G'` greps changed lines. Only the last one on the line wins.
    pickaxe_pending: Option<(u8, Vec<u8>)>,
    /// The object ids every `--find-object=<id>` on the line resolved to — git's one
    /// `options->objfind` oidset, which each occurrence of the flag inserts into as
    /// it is parsed. Resolution happens at the flag's argv position (see
    /// [`crate::objname::find_object`]); only the *use* of the set is deferred to the
    /// finalize pass, where `--pickaxe-all` and `-S`/`-G` have finished arriving.
    find_object_ids: Vec<ObjectId>,
    /// `-O<file>`: reorder the queued pairs by the glob patterns in `<file>`.
    order_file: Option<String>,
    /// `--output=<file>`: write every rendered byte to `<file>` instead of stdout.
    output_file: Option<String>,
    /// `--pickaxe-all`, which may appear before or after the `-S`/`-G` it modifies.
    pickaxe_all: bool,
    /// `--pickaxe-regex`: makes `-S` a regex search rather than a literal count.
    pickaxe_regex: bool,
    /// `-i` / `--regexp-ignore-case`: `DIFF_PICKAXE_IGNORE_CASE`, set by
    /// `setup_revisions()` rather than the diff option table (revision.c:2690-2692).
    pickaxe_icase: bool,
    /// The `DIFF_PICKAXE_KIND_*` bits `diff_setup_done()` tests, accumulated
    /// across the whole command line. Distinct from [`Opts::pickaxe_pending`],
    /// which keeps only the last `-S`/`-G`: the bits are sticky, which is how
    /// `-G<re> -S<s>` is rejected even though only one search would have run.
    pickaxe_kinds: u8,
    stat: StatWidths,
    /// `--compact-summary`: annotate names with `(gone)`, `(new)`, `(mode +x)`, …
    compact_summary: bool,
    dirstat: DirStat,
    /// `-0`/`-1`/`-2`/`-3`, `--base`/`--ours`/`--theirs`. git's default is 2.
    unmerged_stage: u8,
    /// `-M`/`-C`/`-B`/`-l<n>` and their long spellings: the `diff_options` fields
    /// `diffcore_std()` hands to the break, rename and merge-broken passes.
    rename: diffcore_rename::Options,
    /// `run_diff_files()` shows a combined diff (`show_combined_diff()`) for an
    /// unmerged path that still has both stage #2 and stage #3, instead of the
    /// `* Unmerged path` marker plus a two-way diff against one stage. This is on
    /// whenever git's `revs->combine_merges` is: set by `-c`/`--cc`, or set for
    /// free by `diff_merges_set_dense_combined_if_unset()` when no explicit stage
    /// was requested and a patch is being produced.
    combine_merges: bool,
    /// `revs->dense_combined_merges`: `--cc` (and the free default) densify the
    /// header to `diff --cc`; a bare `-c` leaves it `diff --combined`.
    dense_combined: bool,
    /// True once any of `-0`/`-1`/`-2`/`-3`/`--base`/`--ours`/`--theirs` is seen,
    /// i.e. git's `revs->max_count != -1`, which suppresses the free combined diff.
    explicit_stage: bool,
    /// `-c`/`--cc` set `revs->merges_need_diff`, which forces the patch format when
    /// no other output format was requested.
    merges_need_diff: bool,
    /// `--full-index`: the combined header prints full object ids.
    full_index: bool,
    /// `--inter-hunk-context=<n>`: `xecfg.interhunkctxlen`, the extra gap two change
    /// groups may leave between them and still land in one hunk. Applied by the shared
    /// `xdl_emit_diff` port in [`super::diff_pairs::emit_unified`].
    inter_hunk_ctx: usize,
    /// `-W`: a patch hunk grows to the whole enclosing function.
    func_context: bool,
    /// `--diff-algorithm=`/`--minimal`/`--histogram`/`--patience`: the xdiff algorithm
    /// the CLI selected.
    ///
    /// `None` is Myers, not "whatever the repository configured". `diff.algorithm` is
    /// read by `git_diff_ui_config()`, which the porcelain calls and `cmd_diff_files()`
    /// does not — plumbing runs `git_diff_basic_config()` and leaves diff.c's
    /// `diff_algorithm` at its 0 initialiser. Measured against stock 2.55.0:
    /// `git -c diff.algorithm=histogram diff-files -p` is byte-identical to
    /// `git diff-files -p`, while `git diff-files -p --histogram` is not.
    algorithm: Option<Algorithm>,
    /// `XDF_INDENT_HEURISTIC`: where a hunk that can slide freely finally lands.
    /// `git_diff_heuristic_config()` runs from `git_diff_basic_config()`, so
    /// `diff.indentHeuristic` reaches plumbing too, and
    /// `--[no-]indent-heuristic` overrides it.
    indent_heuristic: bool,
}

impl Opts {
    /// `diff_setup_done()`: `-w` and friends force git to look inside contents.
    fn diff_from_contents(&self) -> bool {
        self.ws != Whitespace::Keep || !self.ignore_lines.is_empty()
    }
}

/// One record of git's raw output. A conflicted path produces two of these.
struct Delta {
    src_mode: u32,
    dst_mode: u32,
    src_id: ObjectId,
    dst_id: ObjectId,
    /// `M`, `T`, `D`, `A` or `U`.
    status: u8,
    /// The path as rendered, after `--relative` stripping.
    path: BString,
    /// The repository-root relative path, used for every filesystem/odb lookup.
    disk: BString,
    /// The `U` record git prints ahead of the stage-2 comparison for a conflict.
    unmerged: bool,
    /// git's `p->two->dirty_submodule`: the `DIRTY_SUBMODULE_*` bits describing
    /// local damage inside a submodule's own worktree. Only a gitlink pair sets it.
    dirty_submodule: u8,
    /// The commit a gitlink's worktree currently has checked out
    /// (`sm.checked_out_head_id`). `dst_id` is nulled once the submodule moved, so
    /// this is the only place the real post-image id survives — and
    /// `--submodule=log`/`=diff` need it to name the range they report.
    new_commit: Option<ObjectId>,
    /// git's `p->one->path` when `diffcore_rename()` gave this pair a source at
    /// another path: a rename or copy, or an unmerged pair that took a deleted file
    /// as its source (diffcore-rename.c:1420-1433). `None` means `p->one->path` is
    /// `p->two->path`.
    src: Option<SrcPath>,
    /// git's `p->score`, in `MAX_SCORE` units: the similarity of a rename or copy,
    /// or the dissimilarity `diffcore_break()` left on a pair it broke. Non-zero is
    /// what makes `diff_flush_raw()` print the `%03d` suffix (diff.c:6457).
    score: u32,
    /// A `diff_same()` pair (diff-lib.c:278-281): an up-to-date entry queued only
    /// because `--find-copies-harder` lets it be a copy source. `diffcore_rename()`
    /// drops it again as `diff_unmodified_pair()`.
    same: bool,
    /// `[one, two]`: the side's id was filled in by `hash_filespec()`
    /// (diffcore-rename.c:264-274), which writes `oid` but leaves `oid_valid` clear.
    /// `--raw` prints that id, while every `oid_valid` test downstream still sees
    /// an unknown id.
    hashed: [bool; 2],
    /// `[one, two]`: `diffcore_rename()` settled the side's `is_binary` from its content, so
    /// `core.bigFileThreshold` is not asked about it ([`diffcore_rename::FileSpec::judged`]).
    judged: [bool; 2],
}

/// The `p->one->path` of a pair whose two sides name different paths.
#[derive(Clone)]
struct SrcPath {
    /// As rendered, after `--relative` stripping.
    path: BString,
    /// The repository-root relative path.
    disk: BString,
}

impl Delta {
    /// `p->one->path` as rendered.
    fn src_path(&self) -> &BString {
        self.src.as_ref().map_or(&self.path, |s| &s.path)
    }

    /// `p->one->path`, repository-root relative.
    fn src_disk(&self) -> &BString {
        self.src.as_ref().map_or(&self.disk, |s| &s.disk)
    }

    /// `p->one->oid_valid && p->two->oid_valid && oideq(...)`: both ids known and
    /// equal, so the content cannot differ.
    fn ids_known_equal(&self) -> bool {
        !self.src_id.is_null()
            && !self.dst_id.is_null()
            && self.hashed == [false, false]
            && self.src_id == self.dst_id
    }

    /// `R` or `C`: `diff_flush_raw()` prints both names (diff.c:6470).
    fn renamed(&self) -> bool {
        matches!(self.status, b'R' | b'C')
    }

    fn old_valid(&self) -> bool {
        self.src_mode != 0
    }

    fn new_valid(&self) -> bool {
        self.dst_mode != 0
    }

    /// `run_diff()` (diff.c:5052): both sides are valid and their `S_IFMT` bits differ,
    /// so the patch formats render the pair as a deletion followed by a creation. A
    /// permission-only change (`100644` → `100755`) is *not* one: both modes are
    /// `S_IFREG`, and git keeps that as a single `old mode`/`new mode` section.
    fn type_changed(&self) -> bool {
        !self.unmerged
            && self.old_valid()
            && self.new_valid()
            && self.src_mode & S_IFMT != self.dst_mode & S_IFMT
    }
}

/// The file-type bits `run_diff()` compares (diff.c:5054). `100644` and `100755` share
/// `S_IFREG`; a symlink (`120000`) and a gitlink (`160000`) each get their own class.
const S_IFMT: u32 = 0o170000;

/// The two halves `run_diff()` renders for a type change (diff.c:5052): the pre-image
/// against an invalid post-image, then an invalid pre-image against the post-image. git
/// allocates each null filespec with the *other* side's path, and `run_diff_cmd()` names
/// both halves `one->path`/`two->path`, so a pair `diffcore_rename()` matched across
/// paths keeps its source name on both.
fn split_type_change(d: &Delta) -> Option<(Delta, Delta)> {
    if !d.type_changed() {
        return None;
    }
    let null = ObjectId::null(d.src_id.kind());
    let deletion = Delta {
        src_mode: d.src_mode,
        dst_mode: 0,
        src_id: d.src_id,
        dst_id: null,
        status: b'D',
        path: d.path.clone(),
        disk: d.disk.clone(),
        unmerged: false,
        dirty_submodule: 0,
        new_commit: None,
        src: d.src.clone(),
        score: 0,
        same: false,
        hashed: [false, false],
        judged: [false, false],
    };
    let creation = Delta {
        src_mode: 0,
        dst_mode: d.dst_mode,
        src_id: null,
        dst_id: d.dst_id,
        status: b'A',
        path: d.path.clone(),
        disk: d.disk.clone(),
        unmerged: false,
        dirty_submodule: 0,
        new_commit: None,
        src: d.src.clone(),
        score: 0,
        same: false,
        hashed: [false, false],
        judged: [false, false],
    };
    Some((deletion, creation))
}

/// One unmerged path that `run_diff_files()` routes through `show_combined_diff()`
/// because it kept both stage #2 (ours) and stage #3 (theirs). git records these
/// two stages as `dpath->parent[0]` and `dpath->parent[1]`, with the worktree file
/// as the single result side.
struct CombinedPath {
    path: BString,
    /// `parent[0]` = stage #2, `parent[1]` = stage #3: their staged blob and mode.
    parents: [(ObjectId, u32); 2],
    /// `dpath->mode`: `ce_mode_from_stat()` of the worktree file (`0` when it is
    /// gone), which `show_raw_diff()` prints. The patch header takes the mode
    /// `show_patch_diff()`'s own read gives instead (combine-diff.c:1041-1117).
    wt_mode: u32,
}

/// Per-delta blob analysis: the destination object id plus line counts and the
/// rendered hunks (only computed when a patch is actually requested).
struct Analysis {
    /// The source id as the patch machinery knows it: the staged blob normally,
    /// the hashed worktree file under `-R`. Always in the delta's own orientation.
    src_id: ObjectId,
    /// The destination id in the same orientation.
    dst_id: ObjectId,
    added: u32,
    deleted: u32,
    binary: bool,
    /// `diff_filespec_size()` of each side of a binary pair, in the delta's
    /// orientation: `builtin_diffstat()`'s `Bin <old> -> <new> bytes`
    /// (diff.c:4220-4221). The blob pipeline keeps only the size of content it
    /// classifies as binary, so the buffers below cannot answer it.
    binary_sizes: (u64, u64),
    /// `None` when the two sides compare equal (e.g. a pure mode change).
    hunks: Option<Vec<u8>>,
    /// Both buffers are in the delta's orientation, so `-R` has already swapped
    /// them and every consumer (dirstat, pickaxe, check) sees git's own sides.
    old_data: Vec<u8>,
    new_data: Vec<u8>,
    /// `found_changes` for this pair: what `diff_flush_patch_quietly()` returns.
    changed: bool,
}

impl Analysis {
    fn unmerged(null: ObjectId) -> Analysis {
        Analysis {
            src_id: null,
            dst_id: null,
            added: 0,
            deleted: 0,
            binary: false,
            binary_sizes: (0, 0),
            hunks: None,
            old_data: Vec::new(),
            new_data: Vec::new(),
            // `run_diff()` prints "* Unmerged path" and sets found_changes.
            changed: true,
        }
    }
}

/// A fatal condition that has to reach the shell with git's own exit code,
/// since `anyhow::bail!` would collapse everything to 1.
enum Fatal {
    /// git's `usage(diff_files_usage)`, exit 129.
    Usage,
    /// An already-formatted `verify_filename()` complaint — "option … must come
    /// before non-option arguments", "ambiguous argument …" or "… no such path in
    /// the working tree" — exit 128. Which of the three it is depends on the
    /// argument's position, so the choice is made in [`crate::setup`].
    VerifyFilename(String),
    /// `fatal: '<v>': not a non-negative integer`, exit 128 — `strtol_i`'s failure
    /// inside `--expand-tabs=<n>` (revision.c:2581-2582).
    NotNonNegInteger(String),
    /// `fatal: invalid value for '--diff-merges': '<v>'`, exit 128 —
    /// `set_diff_merges()`'s `die()` (diff-merges.c:94).
    DiffMergesValue(String),
    /// `error: -n requires an argument`, exit 128.
    MissingArgument(&'static str),
    /// A `die()` raised inside `handle_revision_opt()`'s count-and-age arm,
    /// already worded; exit 128. See [`crate::revopt`].
    RevOptDie(String),
    /// `fatal: empty string is not a valid pathspec…`, exit 128.
    EmptyPathspec,
    /// `fatal: No such path '<p>' in the diff` from `--rotate-to`/`--skip-to`, exit 128.
    NoSuchPath(String),
    /// `error: option 'color' expects "always", "auto", or "never"`, exit 129.
    /// This is the parse-options `OPT_COLOR_FLAG` validation error, distinct from
    /// the subcommand usage text, so it carries git's own exit code of 129.
    ColorValue,
    /// `fatal: option '<opt>' must come before non-option arguments`, exit 128.
    /// `setup_revisions()` refuses any dashed option once a pathspec has been seen.
    OptionAfterArg(String),
    /// `fatal: bad --ignore-submodules argument: <v>`, exit 128.
    BadIgnoreSubmodules(String),
    /// `fatal: Failed to parse --dirstat/-X option parameter:\n<errmsg>`, exit 128 —
    /// `parse_dirstat_opt()`'s `die()`, carrying the text `parse_dirstat_params()`
    /// accumulated (which already ends in a newline of its own).
    DirStatParams(String),
    /// `error: option 'inter-hunk-context' expects a numerical value`, exit 129.
    /// The `OPT_MAGNITUDE` empty-value branch.
    Magnitude(&'static str),
    /// `error: option '<opt>' expects a non-negative integer value with an optional
    /// k/m/g suffix`, exit 129. The `OPT_MAGNITUDE` bad-value branch.
    BadMagnitude(&'static str),
    /// `error: unknown value after ws-error-highlight=<prefix>`, exit 129, where
    /// `<prefix>` is the accepted portion of the value before the offending token.
    WsErrorHighlight(String),
    /// An already-formatted `error: …` block from an option callback that git
    /// reports verbatim before parse-options exits 129 — the `--color-moved`,
    /// `--color-moved-ws` and `--word-diff` argument errors.
    OptionError(String),
    /// `fatal: options '--name-only', '--name-status', '--check', and '-s' cannot be
    /// used together`, exit 128. `diff_setup_done()` dies when `-s` (NO_OUTPUT) is
    /// left set alongside a name/status/check format.
    NameStatusNoPatch,
    /// `diff_setup_done()`: more than one of `-G`, `-S` and `--find-object`.
    PickaxeKinds,
    /// `diff_setup_done()`: `-G` together with `--pickaxe-regex`, which only `-S`
    /// takes.
    PickaxeGRegex,
    /// `diff_setup_done()`: `--pickaxe-all` together with `--find-object`.
    PickaxeAllObjfind,
    /// `fatal: invalid regex: <msg>`, exit 128. git compiles the `-G`/`-S --pickaxe-regex`
    /// pattern in `diffcore_pickaxe` setup, after argument validation; the message tail
    /// is what [`diff_pickaxe::compile_regex`] reproduces of the platform `regerror()`.
    InvalidRegexPickaxe(String),
    /// `error: invalid regex given to -I: '<pat>'`, exit 129. `diff_opt_ignore_regex`
    /// compiles inline, so this fires at the flag's own argv position.
    InvalidRegexIgnore(String),
    /// An object-name operand an `objname` helper rejected, carrying that helper's
    /// message *and* the exit status git's callback shape gives it — currently only
    /// `diff_opt_find_object()`'s `error: unable to resolve '<arg>'` at 129, which
    /// `diff_opt_parse()` turns into parse-options' own exit code rather than a
    /// `die()`, so no usage block accompanies it.
    Operand(crate::objname::OperandError),
    /// `fatal: bad object <name>`, exit 128 — `get_reference()`'s `die()` for a name
    /// that resolved (see [`crate::objname`]) to an object the repository lacks.
    /// The name is the operand *after* its `^` mark, which is where git reports from.
    BadObject(String),
    /// A revision operand `handle_revision_arg()` itself died on, already rendered
    /// (newline-terminated, `error:` notes included) by
    /// [`super::log::bad_revision_message_in`] — the range fatals and
    /// `die(_("bad revision '%s'"))`. Exit 128.
    Revision(String),
    /// `init_pathspec_item()`'s `die()` for an element `parse_pathspec()` rejected,
    /// already rendered (`fatal: ` prefix and newline included) by
    /// [`crate::pathspec::parse_pathspec_fatal`]. Exit 128.
    Pathspec(String),
}

/// `diff_files_usage` — the synopsis *and* the `common diff options:` table
/// `usage()` prints under it. The synopsis alone was only its first line.
const USAGE: &str = r"usage: git diff-files [-q] [-0 | -1 | -2 | -3 | -c | --cc] [<common-diff-options>] [<path>...]

common diff options:
  -z            output diff-raw with lines terminated with NUL.
  -p            output patch format.
  -u            synonym for -p.
  --patch-with-raw
                output both a patch and the diff-raw format.
  --stat        show diffstat instead of patch.
  --numstat     show numeric diffstat instead of patch.
  --patch-with-stat
                output a patch and prepend its diffstat.
  --name-only   show only names of changed files.
  --name-status show names and status of changed files.
  --full-index  show full object name on index lines.
  --abbrev=<n>  abbreviate object names in diff-tree header and diff-raw.
  -R            swap input file pairs.
  -B            detect complete rewrites.
  -M            detect renames.
  -C            detect copies.
  --find-copies-harder
                try unchanged files as candidate for copy detection.
  -l<n>         limit rename attempts up to <n> paths.
  -O<file>      reorder diffs according to the <file>.
  -S<string>    find filepair whose only one side contains the string.
  --pickaxe-all
                show all files diff when -S is used and hit is found.
  -a  --text    treat all files as text.

";

impl Fatal {
    /// Report on stderr the way git does and hand back git's exit code.
    fn report(self) -> ExitCode {
        let mut err = std::io::stderr().lock();
        match self {
            Fatal::Usage => {
                let _ = write!(err, "{USAGE}");
                return ExitCode::from(129);
            }
            Fatal::VerifyFilename(msg) => {
                let _ = writeln!(err, "fatal: {msg}");
            }
            Fatal::NotNonNegInteger(v) => {
                let _ = writeln!(err, "fatal: '{v}': not a non-negative integer");
            }
            Fatal::DiffMergesValue(v) => {
                let _ = writeln!(err, "fatal: invalid value for '--diff-merges': '{v}'");
            }
            Fatal::MissingArgument(flag) => {
                let _ = writeln!(err, "error: {flag} requires an argument");
            }
            Fatal::RevOptDie(message) => {
                let _ = writeln!(err, "fatal: {message}");
            }
            Fatal::EmptyPathspec => {
                let _ = writeln!(err, "fatal: {}", crate::pathspec::empty_pathspec());
            }
            Fatal::NoSuchPath(p) => {
                let _ = writeln!(err, "fatal: No such path '{p}' in the diff");
            }
            Fatal::DirStatParams(errors) => {
                let _ = write!(
                    err,
                    "fatal: Failed to parse --dirstat/-X option parameter:\n{errors}\n"
                );
            }
            Fatal::ColorValue => {
                let _ = writeln!(
                    err,
                    "error: option `color' expects \"always\", \"auto\", or \"never\""
                );
                return ExitCode::from(129);
            }
            Fatal::OptionAfterArg(opt) => {
                let _ = writeln!(err, "fatal: option '{opt}' must come before non-option arguments");
            }
            Fatal::BadIgnoreSubmodules(v) => {
                let _ = writeln!(err, "fatal: bad --ignore-submodules argument: {v}");
            }
            Fatal::Magnitude(opt) => {
                let _ = writeln!(err, "error: option `{opt}' expects a numerical value");
                return ExitCode::from(129);
            }
            Fatal::BadMagnitude(opt) => {
                let _ = writeln!(
                    err,
                    "error: option `{opt}' expects a non-negative integer value with an optional k/m/g suffix"
                );
                return ExitCode::from(129);
            }
            Fatal::WsErrorHighlight(prefix) => {
                let _ = writeln!(err, "error: unknown value after ws-error-highlight={prefix}");
                return ExitCode::from(129);
            }
            Fatal::OptionError(msg) => {
                let _ = writeln!(err, "{msg}");
                return ExitCode::from(129);
            }
            Fatal::NameStatusNoPatch => {
                let _ = writeln!(
                    err,
                    "fatal: options '--name-only', '--name-status', '--check', and '-s' cannot be used together"
                );
            }
            Fatal::PickaxeKinds => {
                let _ = writeln!(err, "{}", super::diff_optval::PICKAXE_CONFLICT);
            }
            Fatal::PickaxeGRegex => {
                let _ = writeln!(
                    err,
                    "fatal: options '-G' and '--pickaxe-regex' cannot be used together, \
                     use '--pickaxe-regex' with '-S'"
                );
            }
            Fatal::PickaxeAllObjfind => {
                let _ = writeln!(err, "{}", super::diff_optval::PICKAXE_ALL_OBJFIND_CONFLICT);
            }
            Fatal::InvalidRegexPickaxe(msg) => {
                let _ = writeln!(err, "fatal: invalid regex: {msg}");
            }
            Fatal::InvalidRegexIgnore(pat) => {
                let _ = writeln!(err, "error: invalid regex given to -I: '{pat}'");
                return ExitCode::from(129);
            }
            Fatal::Operand(e) => {
                drop(err);
                return e.report();
            }
            Fatal::BadObject(name) => {
                let _ = writeln!(err, "fatal: bad object {name}");
            }
            Fatal::Revision(msg) | Fatal::Pathspec(msg) => {
                let _ = write!(err, "{msg}");
            }
        }
        ExitCode::from(128)
    }
}

/// Status letters `--diff-filter` understands.
const FILTER_LETTERS: &[u8] = b"ACDMRTUXB";

pub fn diff_files(args: &[String]) -> Result<ExitCode> {
    // `show_usage_if_asked(argc, argv, diff_files_usage)` (builtin/diff-files.c:32):
    // a lone `-h` answers on stdout at exit 0, before anything else runs.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }

    // Dispatch strips the subcommand, but tolerate it being present so the entry
    // point behaves the same either way.
    let args = match args.first() {
        Some(first) if first == "diff-files" => &args[1..],
        _ => args,
    };

    let repo = crate::setup::discover()?;
    init_quote_path(&repo);
    match parse(&repo, args) {
        Ok(Parsed::Run { opts, paths }) => run(&repo, opts, paths),
        // A real `diff-files` flag this port has not implemented. It names the
        // flag and stops there: an inventory of what *is* implemented is this
        // port's state, not anything git would say, and it goes stale the moment
        // a flag lands. A flag git itself does not know never reaches here — it
        // takes parse-options' own `unknown option` path at 129.
        Ok(Parsed::Unsupported(flag)) => anyhow::bail!("unsupported flag {flag:?}"),
        Err(fatal) => Ok(fatal.report()),
    }
}

/// The outcome of argument parsing: either a runnable request, or the first
/// real-git flag we have not ported.
#[allow(clippy::large_enum_variant)] // Boxing would churn every construct/match site.
enum Parsed {
    Run { opts: Opts, paths: Vec<BString> },
    Unsupported(String),
}

/// Parse `args` the way `setup_revisions()` plus `cmd_diff_files()` do.
///
/// Argument classification is strictly left to right, because git reports the
/// first problem it walks into: `git diff-files --bogus does-not-exist` fails on
/// the path (128), never on the flag. Flags we have not ported are therefore
/// recorded and reported only after every argument has been validated.
fn parse(repo: &gix::Repository, args: &[String]) -> Result<Parsed, Fatal> {
    // `parse_short_opt()`'s character loop (parse-options.c:426-461) over the
    // diff table, which is the one pass `diff-files` has: `setup_revisions()`
    // tries `handle_revision_opt()`'s whole-word `strcmp()`s first and only
    // then hands the word to `diff_opt_parse()`. So `-RB` is `-R -B`, while
    // `-01` stays whole and reaches `handle_revision_opt()` as `--max-count=1`.
    //
    // Only a word the diff table owns end to end is rewritten, because the
    // synthetic `-<rest>` token a clump leaves behind (parse-options.c:1095-1096)
    // is *not* offered to `handle_revision_opt()` again: it lands in the
    // leftover argv, where `cmd_diff_files()`'s `while (1 < argc && argv[1][0]
    // == '-')` loop knows only `--base`, `--ours`, `--theirs` and `-q`. That is
    // why `git diff-files -c` prints a combined diff while `git diff-files -Rc`
    // is the usage block, and a single rewrite cannot tell the two `-c`s apart.
    let expanded =
        crate::parseopt::expand_short_owned_words(args, super::diff::DIFF_SHORT_OPTS);
    let args = &expanded[..];

    let mut opts = Opts {
        fmt: 0,
        format: Format::Raw,
        nul: false,
        abbrev: None,
        exit_code: false,
        binary: false,
        line_prefix: Vec::new(),
        submodule_format: super::diff::SubmoduleFormat::Short,
        anchor: None,
        relative: Relative::default(),
        ignore_submodules: None,
        ctx: 3,
        ws: Whitespace::Keep,
        ignore_lines: Vec::new(),
        ignore_blank_lines: false,
        content_altering: None,
        color_when: None,
        // `diff.wsErrorHighlight`, or git's `WSEH_NEW` default.
        ws_error_highlight: diff_color::ws_error_highlight_default(repo)
            .unwrap_or(diff_color::WSEH_NEW),
        move_word: diff_color::MoveWordOpts::default(),
        src_prefix: "a/".to_owned(),
        dst_prefix: "b/".to_owned(),
        ind_new: b'+',
        ind_old: b'-',
        ind_ctx: b' ',
        irreversible_delete: false,
        text: false,
        reverse: false,
        allow_textconv: false,
        filter: None,
        pickaxe: None,
        pickaxe_pending: None,
        find_object_ids: Vec::new(),
        order_file: None,
        output_file: None,
        pickaxe_all: false,
        pickaxe_regex: false,
        pickaxe_icase: false,
        pickaxe_kinds: 0,
        stat: StatWidths::plumbing(),
        compact_summary: false,
        // `diff.dirstat` reaches the plumbing too: it is read by
        // `git_diff_basic_config()`, not the `_ui_` one (diff.c:521).
        dirstat: {
            let mut ds = DirStat::default();
            config_dirstat(repo, &mut ds);
            ds
        },
        unmerged_stage: 2,
        rename: diffcore_rename::Options::default(),
        combine_merges: false,
        dense_combined: false,
        explicit_stage: false,
        merges_need_diff: false,
        full_index: false,
        inter_hunk_ctx: 0,
        func_context: false,
        algorithm: None,
        indent_heuristic: super::diff_pairs::indent_heuristic_default(repo),
    };
    let mut quiet = false;
    let mut paths: Vec<BString> = Vec::new();
    let mut unsupported: Option<String> = None;
    // `setup_revisions()` does not reject an option it does not know: it hands it
    // back in the leftover argv, and only once the whole line has been walked does
    // `cmd_diff_files()`'s `while (1 < argc && argv[1][0] == '-')` loop reach it and
    // call `usage(diff_files_usage)`. So an unknown flag loses to anything the rest
    // of the line dies on — `git diff-files --bogus-flag README.md -not-a-flag`
    // reports the trailing `-not-a-flag` (128), not the bogus flag (129).
    let mut unknown: Option<String> = None;
    // Whether anything landed on `revs->pending`. `cmd_diff_files()` answers a
    // non-empty pending list with `usage(diff_files_usage)`, but only *after*
    // `setup_revisions()` has returned — and `setup_revisions()` ends in
    // `diff_setup_done()`, whose pickaxe `die()`s therefore beat it. Recorded rather
    // than returned on the spot so `--find-object=<id> --pickaxe-all HEAD` reports
    // the option conflict (128) the way stock does, not the synopsis (129).
    let mut pending_objects = false;
    let mut after_dashdash = false;
    // `setup_revisions()`'s `seen_dashdash`, taken from a scan of the whole argument
    // vector before anything resolves (`revision.c`):
    //
    // ```c
    // seen_dashdash = 0;
    // for (i = 1; i < argc; i++) {
    //         const char *arg = argv[i];
    //         if (strcmp(arg, "--"))
    //                 continue;
    //         …
    //         seen_dashdash = 1;
    //         break;
    // }
    // ```
    //
    // Not positional, so it already binds the operands in front of the separator:
    // `git diff-files nosuch..HEAD --` is `fatal: bad revision …` where the same
    // operand on its own would still have been offered to `verify_filename()`.
    let seen_dashdash = args.iter().any(|a| a == "--");
    // `setup_revisions()` records the first pathspec; from then on any dashed
    // option is rejected before it is even classified.
    let mut seen_non_option = false;
    // `--ws-error-highlight <kind>`, `--color-moved-ws <modes>` and
    // `--word-diff-regex <re>` all spell their value as the next argument when it is
    // not glued on with `=`, which parse-options consumes before anything else —
    // `--` included. This holds the flag still waiting for that value.
    let mut pending_value: Option<String> = None;
    // Set when the word just read spent the following argv slot on its value;
    // see the `revopt` arm below.
    let mut consumed_next = false;
    // `revs->max_count` / `max_age` / `min_age` as `handle_revision_opt()` leaves
    // them. diff-files never walks, but `run_diff_files()` reads `max_count` as
    // the unmerged stage to compare (diff-lib.c:112-126), and `cmd_diff_files()`
    // refuses an age or a count above 3 (builtin/diff-files.c:73-76).
    let mut counts = crate::revopt::Counts::default();

    for (idx, a) in args.iter().enumerate() {
        let s = a.as_str();
        if std::mem::take(&mut consumed_next) {
            continue;
        }
        if let Some(flag) = pending_value.take() {
            if flag == "-I" {
                // `OPT_CALLBACK_F('I', "ignore-matching-lines", …)`: a required value,
                // so parse-options takes the next argument when none is glued on.
                record_ignore_lines(s, &mut opts)?;
            } else if flag == "--ws-error-highlight" {
                opts.ws_error_highlight = parse_ws_error_highlight_opt(s)?;
            } else if GLUED_WHEN_SEPARATED.contains(&flag.as_str()) {
                // parse-options has already taken this argument as the option's
                // value, so `--diff-algorithm patience` and `--diff-algorithm=patience`
                // reach the same callback. Re-glued rather than given a second arm so
                // there is one implementation of each callback.
                classify_valued(repo, &format!("{flag}={s}"), &mut opts)?;
            } else if SHORT_GLUED_WHEN_SEPARATED.contains(&flag.as_str()) {
                // The same re-gluing for a short option, whose value carries no `=`:
                // `-S dd` and `-Sdd` are one and the same to parse-options.
                classify_valued(repo, &format!("{flag}{s}"), &mut opts)?;
            } else {
                let Opts { move_word, color_when, .. } = &mut opts;
                if let Some(res) = move_word.parse_flag(&format!("{flag}={s}"), color_when) {
                    res.map_err(Fatal::OptionError)?;
                }
            }
            continue;
        }
        if s == "-I" || s == "--ignore-matching-lines" {
            pending_value = Some("-I".to_string());
            continue;
        }
        if s == "--ws-error-highlight"
            || diff_color::needs_separate_value(s)
            || GLUED_WHEN_SEPARATED.contains(&s)
            || SHORT_GLUED_WHEN_SEPARATED.contains(&s)
        {
            pending_value = Some(s.to_string());
            continue;
        }
        if after_dashdash {
            if s.is_empty() {
                return Err(Fatal::EmptyPathspec);
            }
            paths.push(s.into());
            continue;
        }
        if s == "--" {
            after_dashdash = true;
            continue;
        }
        if s.starts_with('-') && s.len() > 1 {
            // "option '<opt>' must come before non-option arguments": this beats
            // both flag-validity (129) and per-value checks, so it is tested first.
            if seen_non_option {
                return Err(Fatal::OptionAfterArg(s.to_owned()));
            }
            // `handle_revision_opt()`'s count-and-age arm, which
            // `setup_revisions()` reaches for every word this table does not
            // claim (builtin/diff-files.c:50). The walk-only fields change
            // nothing here, but `max_count` is the unmerged-stage selector, so
            // `-0`..`-3`, `-01`, `-n 3` and `--max-count=3` all pick the stage.
            match counts.parse(args, idx) {
                Some(Ok(hit)) => {
                    consumed_next = hit.consumed == 2;
                    continue;
                }
                Some(Err(_)) if s == "-n" => return Err(Fatal::MissingArgument("-n")),
                Some(Err(message)) => return Err(Fatal::RevOptDie(message)),
                None => {}
            }
            let fmt_before = opts.fmt;
            match classify(repo, s, &mut opts, &mut quiet)? {
                Flag::Handled => {}
                Flag::Unsupported => {
                    if unsupported.is_none() {
                        unsupported = Some(s.to_owned());
                    }
                }
                Flag::Unknown => {
                    if unknown.is_none() {
                        unknown = Some(s.to_owned());
                    }
                }
            }
            // `OPT_BITOP`: a positive output-format flag clears `NO_OUTPUT`, so a
            // later `--raw`/`-p`/`--stat` re-enables output after an earlier `-s`.
            if (opts.fmt & !fmt_before) & F_POSITIVE != 0 {
                opts.fmt &= !F_NO_OUTPUT;
            }
            continue;
        }
        // A lone `-` is not an option parse-options recognises, so `setup_revisions()`
        // leaves it in the unhandled set and `cmd_diff_files()`'s `argc > 1` check
        // answers with the usage text. Only while it stands *before* any path,
        // though: past one, `verify_filename()` has already claimed every remaining
        // argument and complains that the option came too late.
        if s == "-" && !seen_non_option {
            unknown.get_or_insert_with(|| s.to_owned());
            continue;
        }
        // A bare argument is a revision, an existing path, or an error — git
        // tries them in that order and dies on the first one that fits none.
        //
        // `handle_revision_arg_1()` reaches `handle_dotdot()` before the single-name
        // path, so a range operand is decided first, by the shared port of
        // `handle_dotdot_1()` in [`crate::objname`]. Both endpoints go through
        // `get_oid_basic()`, so both can earn its ambiguity warning.
        if !crate::objname::is_parent_directory_pathspec(s, seen_dashdash) {
            crate::objname::warn_dotdot_endpoints(repo, s);
            if let Some(fatal) = crate::objname::dotdot_fatal(repo, s) {
                return Err(Fatal::Revision(fatal));
            }
            // A range git accepts puts *both* endpoints on `revs->pending` (and the
            // merge bases too, for `A...B`), and `cmd_diff_files()` usages on any
            // pending object at all — so a resolvable range is the usage text, never
            // a diff.
            if matches!(crate::objname::dotdot(repo, s), crate::objname::Dotdot::Ok { .. }) {
                pending_objects = true;
                continue;
            }
        }
        // `if (*arg == '^') { flags ^= UNINTERESTING | BOTTOM; arg++; }` — the mark is
        // stripped before anything resolves, and `UNINTERESTING` itself is invisible
        // here because `cmd_diff_files()` only counts `revs->pending`.
        let (bare, uninteresting) = crate::objname::uninteresting_mark(s);
        if let Some(id) = crate::objname::resolve(repo, bare) {
            // `get_reference()`'s `die("bad object %s", name)`. A full-length hex
            // resolves without the object database being consulted (see
            // [`crate::objname`]), so `setup_revisions()` gets as far as reading the
            // object and dies there — ahead of `cmd_diff_files()`'s `argc > 1` usage
            // check, which is what a *present* revision runs into instead.
            if repo.find_object(id).is_err() {
                return Err(Fatal::BadObject(bare.to_owned()));
            }
            pending_objects = true;
            continue;
        }
        // `if (seen_dashdash || *arg == '^') die(_("bad revision '%s'"), arg);` — neither
        // shape gets the pathspec fallback below, and both are named with the operand as
        // written (mark included) because `setup_revisions()` still holds `argv[i]`.
        // `seen_dashdash` came from the whole-vector scan this function opens with, so a
        // separator anywhere binds the operands standing in front of it too.
        if uninteresting || seen_dashdash {
            return Err(Fatal::Revision(super::log::bad_revision_message_in_gated(
                repo,
                s,
                seen_dashdash,
            )));
        }
        // `setup_revisions()` hands the argument that failed revision resolution and
        // every one after it to `verify_filename()`, with `diagnose_misspelt_rev` set
        // only for the first — so a second bad path gets the plainer "no such path"
        // wording rather than a second "ambiguous argument".
        if let Some(msg) = crate::setup::verify_filename(s, !seen_non_option) {
            return Err(Fatal::VerifyFilename(msg));
        }
        paths.push(s.into());
        seen_non_option = true;
    }

    // A value-taking option left at the end of the command line never reaches its
    // callback: parse-options reports it and exits 129 before anything else runs.
    if let Some(flag) = pending_value {
        return Err(Fatal::OptionError(format!(
            "error: {}",
            diff_color::missing_value(&flag)
        )));
    }

    // `diff_merges_setup_revs()`: `-c`/`--cc` set `merges_need_diff`, which forces
    // the patch format when nothing else was asked for.
    if opts.merges_need_diff && opts.fmt == 0 {
        opts.fmt |= F_PATCH;
    }

    // `parse_pathspec()`, run by `setup_revisions()` over the collected list just
    // before it returns — so it precedes every `diff_setup_done()` check below and
    // `cmd_diff_files()`'s leftover-argv usage, and follows the bad-revision die and
    // any rejected option value (all measured against stock 2.55.0:
    // `git diff-files -Gx -Sx -- ..` reports the pathspec, not the pickaxe conflict).
    // The rule is [`crate::pathspec`]'s, the same port `diff` and `diff-index` call.
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(repo, &paths) {
        return Err(Fatal::Pathspec(format!("fatal: {msg}\n")));
    }
    // `diff_setup_done()`'s opening `HAS_MULTI_BITS(output_format & check_mask)`:
    // any *two* of `--name-only`, `--name-status`, `--check` and `-s` is fatal.
    // `-s` reaches this with the others still set only when it came first, since
    // its own `OPT_BITOP` clears them in argument order — which is why
    // `--name-only -s` is accepted and `-s --name-only` is not.
    if (opts.fmt & (F_NAME | F_NAME_STATUS | F_CHECKDIFF | F_NO_OUTPUT)).count_ones() > 1 {
        return Err(Fatal::NameStatusNoPatch);
    }
    // Only then does it clear every other content/patch format. `-s` (NO_OUTPUT)
    // is not in this trigger — its `OPT_BITOP` already did the clearing.
    if opts.fmt & (F_NAME | F_NAME_STATUS | F_CHECKDIFF) != 0 {
        opts.fmt &= !F_POSITIVE;
    }
    // The three pickaxe `HAS_MULTI_BITS` fatals `diff_setup_done()` raises next,
    // in its order. Each is "more than one bit of this mask is set", so they fire
    // on the *combination* rather than on either option alone.
    if opts.pickaxe_kinds.count_ones() > 1 {
        return Err(Fatal::PickaxeKinds);
    }
    if opts.pickaxe_kinds & PICKAXE_KIND_G != 0 && opts.pickaxe_regex {
        return Err(Fatal::PickaxeGRegex);
    }
    if opts.pickaxe_kinds & PICKAXE_KIND_OBJFIND != 0 && opts.pickaxe_all {
        return Err(Fatal::PickaxeAllObjfind);
    }
    // `setup_revisions()` has now finished (its closing `diff_setup_done()` is the
    // check just above), so this is where `cmd_diff_files()` walks the leftover argv
    // and answers the first unrecognized option with its usage text — and then, with
    // the same text, refuses a non-empty `revs->pending`.
    if unknown.is_some() || pending_objects {
        return Err(Fatal::Usage);
    }
    // The leftover loop's `--base`/`--ours`/`--theirs` have already overwritten
    // `rev.max_count` by the time it is checked, so a count only stands when none
    // of them was given:
    //
    // ```c
    // if (rev.pending.nr ||
    //     rev.min_age != -1 || rev.max_age != -1 ||
    //     3 < rev.max_count)
    //         usage(diff_files_usage);
    // ```
    //
    // (builtin/diff-files.c:73-76.) A negative count is git's `-1`, "no stage
    // asked for", which `run_diff_files()` turns into stage 2 (diff-lib.c:125).
    if counts.max_age.is_some() || counts.min_age.is_some() {
        return Err(Fatal::Usage);
    }
    if let (false, Some(n)) = (opts.explicit_stage, counts.max_count) {
        opts.unmerged_stage = u8::try_from(n).ok().filter(|&n| n <= 3).ok_or(Fatal::Usage)?;
        opts.explicit_stage = true;
    }
    // `diff_setup_done()` (diff.c:5267-5268): `--find-copies-harder` turns copy
    // detection on by itself.
    if opts.rename.find_copies_harder {
        opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
    }
    if quiet {
        // `--quiet` wins over every other format and turns on the exit status.
        opts.fmt = F_NO_OUTPUT;
        opts.exit_code = true;
        // `flags.quick` (diff.c:5327-5332) drops rename detection rather than pay
        // for it; `-B` stays.
        opts.rename.detect_rename = 0;
        opts.rename.find_copies_harder = false;
    }
    // diff.c:5317-5318: `diff_rename_limit_default` is `diff.renameLimit`, which
    // `git_diff_basic_config()` reads (diff.c:483-486), or 1000.
    if opts.rename.detect_rename != 0 && opts.rename.rename_limit < 0 {
        opts.rename.rename_limit = repo
            .config_snapshot()
            .integer("diff.renameLimit")
            .unwrap_or(diffcore_rename::DEFAULT_RENAME_LIMIT);
    }
    opts.rename.hash_kind = repo.object_hash();
    if opts.fmt == 0 {
        opts.fmt = F_RAW;
    }
    opts.format = if opts.fmt & F_NAME != 0 {
        Format::NameOnly
    } else if opts.fmt & F_NAME_STATUS != 0 {
        Format::NameStatus
    } else {
        Format::Raw
    };

    // `cmd_diff_files()`: "diff-files --base -p should not combine merges because
    // it was not asked to". With no explicit stage and a patch on the way,
    // `diff_merges_set_dense_combined_if_unset()` turns on a dense combined diff
    // for free; `-c`/`--cc` have already set `combine_merges` by this point, so the
    // "if unset" guard leaves their (possibly non-dense) choice alone.
    if !opts.explicit_stage && opts.fmt & F_PATCH != 0 && !opts.combine_merges {
        opts.combine_merges = true;
        opts.dense_combined = true;
    }

    // `--pickaxe-all` / `--pickaxe-regex` may appear on either side of the `-S`/`-G`
    // they modify, so the pickaxe is finalized once the whole line has been read.
    // `-G` is always a regex; `-S` is a literal kwset search unless `--pickaxe-regex`
    // promotes it. git compiles the regex in `diffcore_pickaxe` setup, after argument
    // validation, so a bad pattern is `fatal: invalid regex` (128) only once every
    // earlier argument has passed.
    if let Some((kind, raw)) = opts.pickaxe_pending.take() {
        let needle = diff_pickaxe::compile_needle(raw, kind == b'G' || opts.pickaxe_regex, opts.pickaxe_icase)
            .map_err(Fatal::InvalidRegexPickaxe)?;
        opts.pickaxe = Some(Pickaxe {
            kind: if kind == b'S' {
                PickaxeKind::Occurrences(needle)
            } else {
                PickaxeKind::Grep(needle)
            },
            all: opts.pickaxe_all,
        });
    }
    // `--find-object` is `DIFF_PICKAXE_KIND_OBJFIND`, which takes precedence over
    // `-S`/`-G` in `pickaxe_match()`, so it overwrites any pending occurrence/grep
    // pickaxe. Each argument is resolved to an object id (git's `repo_get_oid`).
    if !opts.find_object_ids.is_empty() {
        opts.pickaxe = Some(Pickaxe {
            kind: PickaxeKind::ObjFind(std::mem::take(&mut opts.find_object_ids)),
            all: opts.pickaxe_all,
        });
    }

    // Forced color and word-diff rewrite every content line but leave a raw
    // listing untouched, so they only have to bail once content is being printed.
    if opts.fmt & (F_CONTENT | F_CHECKDIFF) != 0 {
        if let Some(flag) = opts.content_altering.take() {
            return Ok(Parsed::Unsupported(flag));
        }
    }

    Ok(match unsupported {
        Some(flag) => Parsed::Unsupported(flag),
        None => Parsed::Run { opts, paths },
    })
}

/// What parsing decided about a single dash-prefixed argument.
enum Flag {
    /// Recognized, and either applied or provably a no-op for this output format.
    Handled,
    /// A real git flag that would change the result and is not ported.
    Unsupported,
    /// Not a git flag at all — git answers with its usage text.
    Unknown,
}

/// Options that only configure how a *patch* is rendered in ways this module
/// already matches, or whose effect is unreachable for `diff-files`.
const ACCEPTED_NOOP: &[&str] = &[
    "--submodule",
    // Colored *moves* are not detected by this port; the flag is left in the
    // unsupported list below rather than silently accepted.
    "--ext-diff",
    "--no-ext-diff",
    "--no-prefix",
    "--default-prefix",
    // `revision.c`'s `--no-notes` turns off a display that is off by default here,
    // so it cannot change any output this command produces.
    "--no-notes",
    "--ita-invisible-in-index",
    "--ita-visible-in-index",
    // diff-files' "stay quiet about removed files"; zvcs never warns about them.
    "-q",
    // `--expand-tabs`/`--no-expand-tabs` (revision.c:2575-2578) set only
    // `revs->expand_tabs_in_log`, which nothing but `pretty.c`'s commit-message
    // indenter reads (pretty.c:2235, 2281). `diff-files` never formats a commit
    // message, so both spellings are inert — measured against stock 2.55.0.
    "--expand-tabs",
    "--no-expand-tabs",
    // `--no-text` clears `o->flags.text` and `--no-follow` clears `follow_renames`;
    // this command starts with both clear, so neither can change any output.
    "--no-follow",
];

/// `DIFF_PICKAXE_KIND_S`: a `-S<string>` search was requested.
const PICKAXE_KIND_S: u8 = 1;
/// `DIFF_PICKAXE_KIND_G`: a `-G<regex>` search was requested.
const PICKAXE_KIND_G: u8 = 2;
/// `DIFF_PICKAXE_KIND_OBJFIND`: a `--find-object=<id>` search was requested.
const PICKAXE_KIND_OBJFIND: u8 = 4;

/// Prefixes of valued options in the same category as [`ACCEPTED_NOOP`].
const ACCEPTED_NOOP_VALUED: &[&str] = &[
    "--anchored=",
    "--submodule=",
];

/// Long options declared with a *required* argument (`OPT_CALLBACK_F` without
/// `PARSE_OPT_OPTARG`), so parse-options takes the next argv entry when no value is
/// glued on and `--<name>` at the end of the line is
/// `error: option `<name>' requires a value`.
///
/// Both are handled by re-gluing the pair into `--<name>=<value>` and re-entering
/// [`classify_valued`], so each callback has exactly one implementation. The
/// colour/word-diff members of the same family live in
/// [`diff_color::needs_separate_value`], which predates this list.
const GLUED_WHEN_SEPARATED: &[&str] = &["--diff-algorithm", "--find-object"];

/// The same for the short spellings, whose value is glued on without an `=`.
///
/// `OPT_PICKAXE_S` and `OPT_PICKAXE_G` (`diff.c:6270-6275`) are `OPT_CALLBACK_F`
/// without `PARSE_OPT_OPTARG`, so a bare `-S`/`-G` takes the next argv entry as its
/// pattern. Treating it instead as an *empty* pattern left the real pattern behind
/// to be read as a pathspec or a revision, which is why `git diff-files -S dd` died
/// with `fatal: ambiguous argument 'dd'` where stock filtered on `dd`.
///
/// `-l` (`OPT_INTEGER`, diff.c:6188) and `-O` (`OPT_FILENAME`, diff.c:6291) are the
/// same shape. Since the short-clump expansion splits `-l1` into `-l` `1`, this
/// is also what keeps the glued spelling from losing its value to the operand scan.
const SHORT_GLUED_WHEN_SEPARATED: &[&str] = &["-S", "-G", "-l", "-O"];

/// Real git flags whose effect on the output we do not produce. `--find-object`,
/// `-O` and `--output=` were formerly here and are now implemented.
const KNOWN_UNSUPPORTED: &[&str] = &[];

/// Prefixes of real git flags in the same category as [`KNOWN_UNSUPPORTED`].
const KNOWN_UNSUPPORTED_VALUED: &[&str] = &[];

/// `repo` is threaded in for the one callback that resolves an object name while
/// the option list is being read — `diff_opt_find_object()`. Its `error()` has to
/// fire at the flag's own argv position, ahead of anything a later operand dies on
/// and behind anything an earlier one does.
fn classify(
    repo: &gix::Repository,
    s: &str,
    opts: &mut Opts,
    quiet: &mut bool,
) -> Result<Flag, Fatal> {
    // `--color-moved[=<mode>]`, `--color-moved-ws=<modes>`, `--word-diff[=<mode>]`,
    // `--word-diff-regex=<re>` and `--color-words[=<re>]`.
    {
        let Opts { move_word, color_when, .. } = opts;
        if let Some(res) = move_word.parse_flag(s, color_when) {
            res.map_err(Fatal::OptionError)?;
            return Ok(Flag::Handled);
        }
    }
    match s {
        "--raw" => opts.fmt |= F_RAW,
        "--name-only" => opts.fmt |= F_NAME,
        "--name-status" => opts.fmt |= F_NAME_STATUS,
        "-p" | "-u" | "--patch" => opts.fmt |= F_PATCH,
        // `--binary` turns patch output on and additionally replaces a binary pair's
        // `Binary files … differ` line with the base85 payload.
        "--binary" => {
            opts.fmt |= F_PATCH;
            opts.binary = true;
        }
        "-a" | "--text" => opts.text = true,
        "--no-text" => opts.text = false,
        "--patch-with-raw" => opts.fmt |= F_PATCH | F_RAW,
        "--patch-with-stat" => opts.fmt |= F_PATCH | F_DIFFSTAT,
        "--stat" => opts.fmt |= F_DIFFSTAT,
        "--numstat" => opts.fmt |= F_NUMSTAT,
        "--shortstat" => opts.fmt |= F_SHORTSTAT,
        "--summary" => opts.fmt |= F_SUMMARY,
        "--check" => opts.fmt |= F_CHECKDIFF,
        // `diff_opt_compact_summary()`'s `unset` branch (diff.c:5663) clears
        // `stat_with_summary` and nothing else, so it never turns a format on.
        "--no-compact-summary" => opts.compact_summary = false,
        "--compact-summary" => {
            opts.fmt |= F_DIFFSTAT;
            opts.compact_summary = true;
        }
        // `OPT_CALLBACK_F('X', "dirstat", ..., PARSE_OPT_OPTARG, ...)` (diff.c:6052-6055).
        "--dirstat" | "-X" => opts.fmt |= F_DIRSTAT,
        "--dirstat-by-file" => {
            opts.fmt |= F_DIRSTAT;
            opts.dirstat.by_file = true;
        }
        "--cumulative" => {
            opts.fmt |= F_DIRSTAT;
            opts.dirstat.cumulative = true;
        }
        // `OPT_BITOP('s', "no-patch", …, NO_OUTPUT, all-other-formats)`: sets
        // NO_OUTPUT and clears every other output-format bit, in argument order.
        "-s" | "--no-patch" => {
            opts.fmt &= !F_ALL_FORMATS;
            opts.fmt |= F_NO_OUTPUT;
        }
        // `OPT_SET_INT` carries no `PARSE_OPT_NONEG`, so `--no-no-patch` assigns the
        // unset value: an empty `output_format`, which `cmd_diff_files()` then defaults
        // back to the raw listing.
        "--no-no-patch" => opts.fmt &= !(F_ALL_FORMATS | F_NO_OUTPUT),
        "-z" => opts.nul = true,
        "--abbrev" => opts.abbrev = Some(None),
        "--no-abbrev" => opts.abbrev = None,
        "--exit-code" => opts.exit_code = true,
        // `OPT_BOOL(0, "exit-code", …)` (diff.c:6256) and `OPT_BOOL(0, "quiet", …)`
        // (diff.c:6258) both take a `--no-` form. `--quiet`'s own contribution to the
        // exit status is `diff_setup_done()` reading `flags.quick`, so turning the
        // quiet flag back off takes the forced `--exit-code` with it while leaving an
        // explicit one alone.
        "--no-exit-code" => opts.exit_code = false,
        "--quiet" => {
            opts.exit_code = true;
            *quiet = true;
        }
        "--no-quiet" => {
            if *quiet {
                opts.exit_code = false;
            }
            *quiet = false;
        }
        "--no-full-index" => opts.full_index = false,
        "-R" => opts.reverse = true,
        // `diff_opt_textconv()` (diff.c:5338-5348). Only `builtin_diff()` reads the
        // flag: `builtin_diffstat()`, `builtin_checkdiff()` and `diffcore_pickaxe()`
        // fill their buffers with `fill_mmfile()`, never `fill_textconv()`.
        "--textconv" => opts.allow_textconv = true,
        "--no-textconv" => opts.allow_textconv = false,
        "-D" | "--irreversible-delete" => opts.irreversible_delete = true,
        "--no-prefix" => {
            opts.src_prefix.clear();
            opts.dst_prefix.clear();
        }
        "--default-prefix" => {
            opts.src_prefix = "a/".to_owned();
            opts.dst_prefix = "b/".to_owned();
        }
        // `--color[=<when>]` / `--no-color` (`OPT_COLOR_FLAG`).
        "--color" => opts.color_when = Some(diff_color::ColorWhen::Always),
        "--no-color" => opts.color_when = Some(diff_color::ColorWhen::Never),
        "--pickaxe-all" => opts.pickaxe_all = true,
        "--pickaxe-regex" => opts.pickaxe_regex = true,
        "-i" | "--regexp-ignore-case" => opts.pickaxe_icase = true,
        // The grep dialect flags beside it (revision.c:2686-2696) only choose
        // `grep_filter.pattern_type_option`, which a diff never reads.
        "-E" | "--extended-regexp" | "-F" | "--fixed-strings" | "-P" | "--perl-regexp" | "--basic-regexp" => {}
        "-w" | "--ignore-all-space" => opts.ws = Whitespace::IgnoreAll,
        "-b" | "--ignore-space-change" => opts.ws = Whitespace::IgnoreChange,
        "--ignore-space-at-eol" => opts.ws = Whitespace::IgnoreAtEol,
        "--ignore-cr-at-eol" => opts.ws = Whitespace::IgnoreCrAtEol,
        "--ignore-blank-lines" => opts.ignore_blank_lines = true,
        // `diff_opt_find_renames()`/`diff_opt_find_copies()`/`diff_opt_break_rewrites()`
        // (diff.c:5470-5545) with no value: the default score. A second `-C` is
        // `flags.find_copies_harder`, as `--find-copies-harder` is.
        "-M" | "--find-renames" => set_find_renames(opts, ""),
        "-C" | "--find-copies" => set_find_copies(opts, ""),
        "-B" | "--break-rewrites" => opts.rename.break_opt = 0,
        "--find-copies-harder" => opts.rename.find_copies_harder = true,
        "--no-find-copies-harder" => opts.rename.find_copies_harder = false,
        // `OPT_SET_INT_F(0, "no-renames", &options->detect_rename, …, 0, …)`.
        "--no-renames" => opts.rename.detect_rename = 0,
        "--rename-empty" => opts.rename.rename_empty = true,
        "--no-rename-empty" => opts.rename.rename_empty = false,
        // `-c`/`--cc`: request a combined diff and, per `common_setup()`, imply the
        // patch format when nothing else is asked for. `--cc` also densifies.
        "-c" => {
            opts.combine_merges = true;
            opts.dense_combined = false;
            opts.merges_need_diff = true;
        }
        "--cc" => {
            opts.combine_merges = true;
            opts.dense_combined = true;
            opts.merges_need_diff = true;
        }
        // `diff_merges_parse_opts()` (diff-merges.c:119). `-m` is the default setup
        // with `merges_need_diff` explicitly cleared again, so it leaves the raw
        // format in place; `--no-diff-merges` is `set_none()`, which clears the lot.
        // Neither combines, which is what a conflicted path's `U`+`M` raw records
        // depend on.
        "-m" | "--no-diff-merges" => {
            opts.combine_merges = false;
            opts.dense_combined = false;
            opts.merges_need_diff = false;
        }
        // `--dd` is `set_first_parent()` and `--remerge-diff` is
        // `set_remerge_diff()`; both go through `common_setup()`, so neither
        // combines but both set `merges_need_diff` and force the patch format —
        // which `diff_merges_set_dense_combined_if_unset()` then densifies.
        "--dd" | "--remerge-diff" => {
            opts.combine_merges = false;
            opts.dense_combined = false;
            opts.merges_need_diff = true;
        }
        "--full-index" => opts.full_index = true,
        // `cmd_diff_files()`'s own leftover-argv loop (builtin/diff-files.c:51-62),
        // which runs after `setup_revisions()` and so overrides any `-<n>` count
        // regardless of order. The digit spellings are `revs->max_count` and are
        // folded in by [`parse`].
        "--base" => {
            opts.unmerged_stage = 1;
            opts.explicit_stage = true;
        }
        "--ours" => {
            opts.unmerged_stage = 2;
            opts.explicit_stage = true;
        }
        "--theirs" => {
            opts.unmerged_stage = 3;
            opts.explicit_stage = true;
        }
        // Diff-algorithm aliases. Each is an `OPT_BIT` into the same `xdl_opts`
        // `--diff-algorithm=` writes, so the last algorithm flag on the line wins.
        "--minimal" => opts.algorithm = Some(Algorithm::MyersMinimal),
        "--histogram" => opts.algorithm = Some(Algorithm::Histogram),
        "--patience" => opts.algorithm = Some(Algorithm::Patience),
        // `XDL_EMIT_FUNCCONTEXT` (diff.c:4039-4040).
        "-W" | "--function-context" => opts.func_context = true,
        "--no-function-context" => opts.func_context = false,
        // `XDF_INDENT_HEURISTIC`: where a hunk that can slide freely finally lands.
        "--indent-heuristic" => opts.indent_heuristic = true,
        "--no-indent-heuristic" => opts.indent_heuristic = false,
        "--relative" => opts.relative.name = true,
        "--no-relative" => opts.relative.name = false,
        "--ignore-submodules" => {
            opts.ignore_submodules = Some(gix::submodule::config::Ignore::All);
        }
        _ => return classify_valued(repo, s, opts),
    }
    Ok(Flag::Handled)
}

fn classify_valued(repo: &gix::Repository, s: &str, opts: &mut Opts) -> Result<Flag, Fatal> {
    if let Some(n) = s.strip_prefix("--abbrev=") {
        // `revision.c`'s `--abbrev`, not `parse_opt_abbrev_cb`: `setup_revisions()`
        // claims the option before `diff_opt_parse()` ever sees it and reads the
        // value with `strtoul(optarg, NULL, 10)`, which cannot fail. So a value
        // with no digits is 0 and every value is clamped to `[MINIMUM_ABBREV,
        // hexsz]` — `git diff-files --abbrev=abc` prints 4-character ids, it does
        // not complain. (Commands that reach `OPT__ABBREV` directly, such as
        // `cherry`, do reject it; see `crate::abbrev::parse_opt_abbrev_value`.)
        opts.abbrev = Some(Some(crate::abbrev::parse_abbrev_arg(n, 40)));
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--line-prefix=") {
        opts.line_prefix = v.as_bytes().to_vec();
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--rotate-to=") {
        opts.anchor = Some(Anchor::Rotate(v.into()));
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--skip-to=") {
        opts.anchor = Some(Anchor::Skip(v.into()));
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--relative=") {
        opts.relative.name = true;
        opts.relative.arg = Some(v.into());
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--ignore-submodules=") {
        use gix::submodule::config::Ignore;
        opts.ignore_submodules = Some(match v {
            "all" => Ignore::All,
            "dirty" => Ignore::Dirty,
            "untracked" => Ignore::Untracked,
            "none" => Ignore::None,
            _ => return Err(Fatal::BadIgnoreSubmodules(v.to_owned())),
        });
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--src-prefix=") {
        opts.src_prefix = v.to_owned();
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--dst-prefix=") {
        opts.dst_prefix = v.to_owned();
        return Ok(Flag::Handled);
    }
    for (lead, slot) in [
        ("--output-indicator-new=", 0usize),
        ("--output-indicator-old=", 1),
        ("--output-indicator-context=", 2),
    ] {
        if let Some(v) = s.strip_prefix(lead) {
            // `diff_opt_char()` rejects only a value longer than one byte, and
            // then with its own `error:` line rather than the usage block. The
            // empty value is legal: it stores NUL, which prints as nothing.
            let name = lead.trim_start_matches('-').trim_end_matches('=');
            crate::diffopt::check(name, Some(v))
                .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
            let c = v.as_bytes().first().copied().unwrap_or(0);
            match slot {
                0 => opts.ind_new = c,
                1 => opts.ind_old = c,
                _ => opts.ind_ctx = c,
            }
            return Ok(Flag::Handled);
        }
    }
    // parse-options `OPT_COLOR_FLAG` accepts only a case-insensitive `always`,
    // `auto`, `never` and the boolean spellings `true`/`false`; any other value
    // (including empty) is a usage error with git's own message and exit 129.
    if let Some(v) = s.strip_prefix("--color=") {
        match diff_color::parse_color_when(v) {
            Some(w) => opts.color_when = Some(w),
            None => return Err(Fatal::ColorValue),
        }
        return Ok(Flag::Handled);
    }
    // `set_diff_merges()` (diff-merges.c:89) resolves the value through
    // `func_by_opt()` and dies on an unknown one.
    if let Some(v) = s.strip_prefix("--diff-merges=") {
        match v {
            "off" | "none" => {
                opts.combine_merges = false;
                opts.dense_combined = false;
                opts.merges_need_diff = false;
            }
            "c" | "combined" => {
                opts.combine_merges = true;
                opts.dense_combined = false;
                opts.merges_need_diff = true;
            }
            "cc" | "dense-combined" => {
                opts.combine_merges = true;
                opts.dense_combined = true;
                opts.merges_need_diff = true;
            }
            // `separate`, `first-parent`/`1`, `remerge`/`r` and `on`/`m` all run
            // `common_setup()` without `set_combined()`, so they differ only in
            // fields a worktree diff has no walk to apply them to.
            "separate" | "1" | "first-parent" | "r" | "remerge" | "m" | "on" => {
                opts.combine_merges = false;
                opts.dense_combined = false;
                opts.merges_need_diff = true;
            }
            _ => {
                return Err(Fatal::DiffMergesValue(v.to_owned()));
            }
        }
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--find-copies=") {
        crate::diffopt::check_rename_score("find-copies", v)
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        set_find_copies(opts, v);
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--find-renames=") {
        crate::diffopt::check_rename_score("find-renames", v)
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        set_find_renames(opts, v);
        return Ok(Flag::Handled);
    }
    // `--expand-tabs=<n>`: the value is inert here (see `ACCEPTED_NOOP`) but
    // `strtol_i` still validates it at option-parse time (revision.c:2579-2583) and
    // dies fatally on anything that is not a non-negative integer.
    if let Some(v) = s.strip_prefix("--expand-tabs=") {
        if super::diff_tree::parse_nonneg_int(v).is_none() {
            return Err(Fatal::NotNonNegInteger(v.to_owned()));
        }
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--break-rewrites=") {
        crate::diffopt::check_break_rewrites(v)
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        // `opt1 | (opt2 << 16)` (diff.c:5514); the form was checked just above.
        opts.rename.break_opt = diffcore_rename::parse_break_opt(v).unwrap_or(0);
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--diff-algorithm=") {
        match super::diff_optval::parse_algorithm_value(v) {
            Some(a) => opts.algorithm = Some(a),
            None => {
                return Err(Fatal::OptionError(
                    super::diff_optval::DIFF_ALGORITHM_ERR.to_owned(),
                ));
            }
        }
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--unified=") {
        opts.ctx = v.parse().map_err(|_| Fatal::Usage)?;
        opts.fmt |= F_PATCH;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("-U") {
        opts.ctx = v.parse().map_err(|_| Fatal::Usage)?;
        opts.fmt |= F_PATCH;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--stat=") {
        stat_value_ok(s)?;
        diffstat::parse_stat_geometry(&mut opts.stat, v);
        opts.fmt |= F_DIFFSTAT;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--stat-width=") {
        stat_value_ok(s)?;
        opts.stat.width = v.trim_start().parse().unwrap_or(0);
        opts.fmt |= F_DIFFSTAT;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--stat-name-width=") {
        stat_value_ok(s)?;
        opts.stat.name_width = v.trim_start().parse().unwrap_or(0);
        opts.fmt |= F_DIFFSTAT;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--stat-graph-width=") {
        stat_value_ok(s)?;
        opts.stat.graph_width = v.trim_start().parse().unwrap_or(0);
        opts.fmt |= F_DIFFSTAT;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--stat-count=") {
        stat_value_ok(s)?;
        opts.stat.count = v.trim_start().parse().unwrap_or(0);
        opts.fmt |= F_DIFFSTAT;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--dirstat-by-file=") {
        parse_dirstat_spec(v, &mut opts.dirstat)?;
        opts.dirstat.by_file = true;
        opts.fmt |= F_DIRSTAT;
        return Ok(Flag::Handled);
    }
    // `-X<params>`: the optional value only ever comes attached.
    if let Some(v) = s.strip_prefix("--dirstat=").or_else(|| s.strip_prefix("-X").filter(|v| !v.is_empty())) {
        parse_dirstat_spec(v, &mut opts.dirstat)?;
        opts.fmt |= F_DIRSTAT;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--diff-filter=") {
        opts.filter = Some(parse_filter(v)?);
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--ignore-matching-lines=") {
        return record_ignore_lines(v, opts);
    }
    if let Some(v) = s.strip_prefix("-I") {
        if v.is_empty() {
            return Err(Fatal::MissingArgument("-I"));
        }
        return record_ignore_lines(v, opts);
    }
    if let Some(v) = s.strip_prefix("-S") {
        // Finalized after the line is read, since `--pickaxe-regex` may still follow.
        // The kind bit is set before the empty-argument refusal, exactly as the
        // callback does, so `-S '' -Gx` reports the empty argument and not the
        // two-kind conflict.
        opts.pickaxe_kinds |= PICKAXE_KIND_S;
        if v.is_empty() {
            return Err(Fatal::OptionError(super::diff_optval::pickaxe_empty(b'S')));
        }
        opts.pickaxe_pending = Some((b'S', v.as_bytes().to_vec()));
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("-G") {
        // `-G` is always a regex; it is compiled in the finalize pass so a bad pattern
        // is reported after every earlier argument, as git's `diffcore_pickaxe` does.
        opts.pickaxe_kinds |= PICKAXE_KIND_G;
        if v.is_empty() {
            return Err(Fatal::OptionError(super::diff_optval::pickaxe_empty(b'G')));
        }
        opts.pickaxe_pending = Some((b'G', v.as_bytes().to_vec()));
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--find-object=") {
        // `diff_opt_find_object()` resolves the name and `oidset_insert`s it right
        // here, so its `error()` competes with every other argument in argv order —
        // see [`crate::objname::find_object`], which is the shared port.
        opts.pickaxe_kinds |= PICKAXE_KIND_OBJFIND;
        opts.find_object_ids.push(crate::objname::find_object(repo, v).map_err(Fatal::Operand)?);
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("-O") {
        // `OPT_FILENAME` (diff.c:6270) stores `fix_filename()`, which answers NULL
        // for an empty name (parse-options.c:64-70): `-O ''` clears the order file
        // rather than naming one, and a missing `:(optional)<file>` keeps the
        // earlier one (parse-options.c:226-229). Its `die_errno()` is a plain `fatal:`.
        crate::parseopt::opt_filename(&mut opts.order_file, v, crate::parseopt::discovered_prefix)
            .map_err(|e| Fatal::RevOptDie(e.to_string()))?;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--output=") {
        opts.output_file = Some(v.to_owned());
        return Ok(Flag::Handled);
    }
    // `-B<n>`, `-M<n>`, `-C<n>`: `parse_rename_score()` must consume the whole value
    // or the callback reports it — with the *long* name, since that is
    // `opt->long_name`.
    if let Some(v) = s.strip_prefix("-C") {
        crate::diffopt::check_rename_score("find-copies", v)
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        set_find_copies(opts, v);
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("-M") {
        crate::diffopt::check_rename_score("find-renames", v)
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        set_find_renames(opts, v);
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("-B") {
        crate::diffopt::check_break_rewrites(v)
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        // `opt1 | (opt2 << 16)` (diff.c:5514); the form was checked just above.
        opts.rename.break_opt = diffcore_rename::parse_break_opt(v).unwrap_or(0);
        return Ok(Flag::Handled);
    }
    // `-l<n>`: `OPT_INTEGER('l', NULL, &options->rename_limit, …)` (diff.c:6188).
    if let Some(v) = s.strip_prefix("-l") {
        opts.rename.rename_limit = crate::optint::integer(&crate::optint::short_opt('l'), v)
            .map_err(|e| Fatal::OptionError(format!("error: {e}")))?;
        return Ok(Flag::Handled);
    }
    // `--inter-hunk-context=<n>` is an `OPT_MAGNITUDE` (`xecfg.interhunkctxlen`): two
    // change groups closer than `2 * ctxlen + interhunk` records land in one hunk. git
    // validates the number first and rejects a bad one at 129, so that check runs before
    // the value is taken; zero is git's own default and changes nothing.
    if let Some(v) = s.strip_prefix("--inter-hunk-context=") {
        opts.inter_hunk_ctx = validate_magnitude(v, "inter-hunk-context")? as usize;
        return Ok(Flag::Handled);
    }
    // `--ws-error-highlight=<kinds>`: a comma list drawn from old/new/context/all/
    // default/none, deciding which sides get whitespace-error markup.
    if let Some(v) = s.strip_prefix("--ws-error-highlight=") {
        opts.ws_error_highlight = parse_ws_error_highlight_opt(v)?;
        return Ok(Flag::Handled);
    }
    // `--submodule[=<format>]` (`diff_opt_submodule()`, diff.c:6269): a bare flag is
    // `DIFF_SUBMODULE_LOG`, and a name that is not one of the three is rejected at
    // parse time, before any path is looked at.
    if s == "--submodule" {
        opts.submodule_format = super::diff::SubmoduleFormat::Log;
        return Ok(Flag::Handled);
    }
    if let Some(v) = s.strip_prefix("--submodule=") {
        crate::diffopt::check("submodule", Some(v))
            .map_err(|msg| Fatal::OptionError(format!("error: {msg}")))?;
        if let Some(f) = super::diff::parse_submodule_params(v) {
            opts.submodule_format = f;
        }
        return Ok(Flag::Handled);
    }
    if ACCEPTED_NOOP.contains(&s) || ACCEPTED_NOOP_VALUED.iter().any(|p| s.starts_with(p)) {
        return Ok(Flag::Handled);
    }
    if KNOWN_UNSUPPORTED.contains(&s) || KNOWN_UNSUPPORTED_VALUED.iter().any(|p| s.starts_with(p)) {
        return Ok(Flag::Unsupported);
    }
    Ok(Flag::Unknown)
}

/// `diff_opt_find_renames()` (diff.c:5721) once the value has been checked.
fn set_find_renames(opts: &mut Opts, v: &str) {
    opts.rename.rename_score = diffcore_rename::parse_rename_score(v).0;
    opts.rename.detect_rename = diffcore_rename::DETECT_RENAME;
}

/// `diff_opt_find_copies()` (diff.c:5701) once the value has been checked: a second
/// copy request is `flags.find_copies_harder`.
fn set_find_copies(opts: &mut Opts, v: &str) {
    opts.rename.rename_score = diffcore_rename::parse_rename_score(v).0;
    if opts.rename.detect_rename == diffcore_rename::DETECT_COPY {
        opts.rename.find_copies_harder = true;
    } else {
        opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
    }
}

/// Record one `-I<re>` / `--ignore-matching-lines=<re>`.
fn record_ignore_lines(value: &str, opts: &mut Opts) -> Result<Flag, Fatal> {
    // `diff_opt_ignore_regex` compiles inline, so a bad pattern is git's
    // `error: invalid regex given to -I: '<pat>'` (exit 129) at this argv position.
    match diff_pickaxe::compile_regex(value.as_bytes()) {
        Ok(re) => {
            opts.ignore_lines.push(diff_pickaxe::Needle::Regex(re));
            Ok(Flag::Handled)
        }
        Err(_) => Err(Fatal::InvalidRegexIgnore(value.to_owned())),
    }
}

/// `--stat=<width>[,<name-width>[,<count>]]` (`diff_opt_stat()`).
/// `diff_opt_stat()` (diff.c:5380-5422): the `error()` it returns for a value
/// `strtoul()` does not consume in full, at exit 129 — never the usage dump.
fn stat_value_ok(arg: &str) -> Result<(), Fatal> {
    match super::diff_optval::reject(arg) {
        Some(msg) => Err(Fatal::OptionError(msg)),
        None => Ok(()),
    }
}

/// `parse_dirstat_opt()` (diff.c:5454): fold one `--dirstat=<param>,…` list into `ds`,
/// dying with the complaint `parse_dirstat_params()` accumulated.
fn parse_dirstat_spec(v: &str, ds: &mut DirStat) -> Result<(), Fatal> {
    let errors = parse_dirstat_params(v, ds);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Fatal::DirStatParams(errors))
    }
}

/// `--diff-filter=<letters>` (`diff_opt_diff_filter()` plus `diff_setup_done()`).
fn parse_filter(v: &str) -> Result<Filter, Fatal> {
    let mut include: Vec<u8> = Vec::new();
    let mut exclude: Vec<u8> = Vec::new();
    let mut all_or_none = false;
    for b in v.bytes() {
        if b == b'*' {
            all_or_none = true;
            continue;
        }
        let upper = b.to_ascii_uppercase();
        if !FILTER_LETTERS.contains(&upper) {
            return Err(Fatal::Usage);
        }
        if b.is_ascii_lowercase() {
            exclude.push(upper);
        } else {
            include.push(upper);
        }
    }
    // An exclusion with no inclusion means "everything except these".
    let mut keep = if include.is_empty() && !exclude.is_empty() {
        FILTER_LETTERS.to_vec()
    } else {
        include
    };
    keep.retain(|c| !exclude.contains(c));
    Ok(Filter { keep, all_or_none })
}

/// `OPT_UNSIGNED`'s value, through the shared `parse-options` grammar: base 0
/// (so `0x10` is sixteen and `010` is eight), an optional leading `+`, and one
/// optional `k`/`m`/`g` suffix. The target is a C `int`, which is what makes the
/// range clause read `[0,4294967295]`.
///
/// `None` for anything that does not match, which every caller turns into git's 129.
pub(crate) fn parse_magnitude(v: &str) -> Option<u64> {
    crate::optint::unsigned_prec(&crate::optint::long_opt(""), v, 4).ok()
}

/// `OPT_UNSIGNED` validation. The empty value, the unreadable one and the
/// out-of-range one each carry their own message.
fn validate_magnitude(v: &str, opt: &'static str) -> Result<u64, Fatal> {
    use crate::optint::IntError;
    match crate::optint::unsigned_prec(&crate::optint::long_opt(opt), v, 4) {
        Ok(n) => Ok(n),
        Err(IntError::Empty(_)) => Err(Fatal::Magnitude(opt)),
        Err(IntError::NotANumber(_)) => Err(Fatal::BadMagnitude(opt)),
        Err(IntError::OutOfRange(m)) => Err(Fatal::OptionError(format!("error: {m}"))),
    }
}

/// `diff_opt_ws_error_highlight()`: parse the comma list, turning git's negative
/// return — the length of the value it had already accepted — into the message
/// tail it prints.
fn parse_ws_error_highlight_opt(v: &str) -> Result<u32, Fatal> {
    diff_color::parse_ws_error_highlight(v)
        .map_err(|accepted| Fatal::WsErrorHighlight(v[..accepted].to_owned()))
}

// ---------------------------------------------------------------------------
// driver
// ---------------------------------------------------------------------------

fn run(repo: &gix::Repository, opts: Opts, paths: Vec<BString>) -> Result<ExitCode> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| crate::fatal::need_work_tree())?
        .to_owned();
    let hash_kind = repo.object_hash();
    // `--color[=<when>]` / `--no-color` and, with no switch given, the terminal
    // test alone: `git diff-files` loads `git_diff_basic_config`
    // (`builtin/diff-files.c:34`, `/* no "diff" UI options */`), so `color.diff`
    // and `color.ui` cannot turn color on here. The `color.diff.<slot>` palette
    // that same callback does read still applies.
    let colors = diff_color::DiffColors::resolve(
        repo,
        diff_color::resolve_color_plumbing(opts.color_when),
    );
    let ws_rule = diff_color::whitespace_rule_cfg(repo);
    let extra = match opts.move_word.resolve(repo) {
        Ok(e) => e,
        Err(msg) => {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "{msg}");
            return Ok(ExitCode::from(128));
        }
    };
    let (mut deltas, mut combined) = collect(repo, paths, &opts)?;

    // git emits index order, which for these records is a byte-wise path sort
    // with a conflict's `U` line kept ahead of its stage-2 comparison.
    deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));
    combined.sort_by(|a, b| a.path.cmp(&b.path));

    // `diff_change()` swaps the sides as it queues the pair (diff.c:7667), so `-R`
    // happens before every `diffcore_std()` pass, rename detection included.
    if opts.reverse {
        for d in &mut deltas {
            reverse_delta(d);
        }
    }

    // `--relative` is a queue-time filter too: `run_diff_files()`, `diff_unmerge()`
    // and `diff_same()` all skip a path outside the prefix (diff-lib.c:150-152,
    // diff.c:7712-7714, 7727-7729), so a rename source outside it never exists.
    let prefix = relative_prefix(repo, &opts.relative)?;
    apply_relative(&mut deltas, prefix.as_ref());
    apply_relative_combined(&mut combined, prefix.as_ref());

    // `diffcore_std()` (diff.c:7489-7495): break, rename, then merge-broken, ahead of
    // the pickaxe, the order file, the rotation and the filter. The warning
    // `diff_result_code()` prints for a matrix `-l` cut short waits for the exit.
    let rename_warnings = if opts.rename.detect_rename != 0 || opts.rename.break_opt != -1 {
        apply_rename_detection(repo, &workdir, &mut deltas, &opts, prefix.as_ref())?
    } else {
        diffcore_rename::Warnings::default()
    };

    // `-O<file>` (`diffcore_order`): stably reorder the queue so pairs whose
    // `p->two->path` (diffcore-order.c:105-110) matches an earlier pattern in the
    // order file come first — the repository-root relative path, whatever
    // `--relative` strips. `diffcore_order()` opens with `if (!q->nr) return;`, so an
    // order file that cannot be read is only fatal when there is a queue to reorder.
    if let (Some(of), false) = (&opts.order_file, deltas.is_empty() && combined.is_empty()) {
        let order = read_order_file(of)?;
        deltas.sort_by_cached_key(|d| match_order(&order, d.disk.as_slice()));
        combined.sort_by_cached_key(|c| match_order(&order, c.path.as_slice()));
    }

    // `diffcore_rotate()` compares `q->queue[i]->two->path` (diffcore-rotate.c:21),
    // the unstripped name: `git diff-files --relative=src --rotate-to=src/lib.rs`
    // succeeds while `--rotate-to=lib.rs` fails.
    //
    // `diffcore_rotate()` opens with `if (!q->nr) return;`, so an empty diff is not
    // a missing path: `git diff-files --skip-to=src/lib.rs` on a clean worktree
    // prints nothing and exits 0 rather than dying, even though nothing in the diff
    // is named `src/lib.rs`.
    match &opts.anchor {
        _ if deltas.is_empty() && combined.is_empty() => {}
        None => {}
        Some(Anchor::Rotate(p)) => match deltas.iter().position(|d| &d.disk == p) {
            Some(i) => deltas.rotate_left(i),
            None => return Ok(Fatal::NoSuchPath(p.to_string()).report()),
        },
        Some(Anchor::Skip(p)) => match deltas.iter().position(|d| &d.disk == p) {
            Some(i) => {
                deltas.drain(..i);
            }
            None => return Ok(Fatal::NoSuchPath(p.to_string()).report()),
        },
    }

    // Content is needed by every non-raw format, by the whitespace family's
    // pruning, and by the `-S`/`-G` pickaxe. `--find-object` reads only the recorded
    // object ids (git's objfind never populates a filespec), so it needs no content.
    let pickaxe_needs_content = matches!(
        opts.pickaxe.as_ref().map(|p| &p.kind),
        Some(PickaxeKind::Occurrences(_) | PickaxeKind::Grep(_))
    );
    let want_content = opts.fmt & (F_CONTENT | F_CHECKDIFF) != 0
        || opts.diff_from_contents()
        || pickaxe_needs_content;
    // `-G` inspects the added/removed lines, so it needs the rendered hunks even
    // when the requested output format is raw.
    let want_patch = opts.fmt & (F_PATCH | F_CHECKDIFF) != 0
        || matches!(
            opts.pickaxe.as_ref().map(|p| &p.kind),
            Some(PickaxeKind::Grep(_))
        );

    // `want_patch` implies `want_content`, so the platform the type-change split needs
    // further down is always in hand when the split runs.
    let mut cache = if want_content {
        Some(repo.diff_resource_cache(
            Mode::ToGit,
            WorktreeRoots {
                old_root: None,
                new_root: Some(workdir.clone()),
            },
        )?)
    } else {
        None
    };
    // `userdiff_find_by_path()` for every queued pair, resolved once for the batch: one
    // gitattributes stack and one compiled pattern per driver name rather than per
    // pair. It supplies both `pe` (diff.c:3622-3624) and, under `--textconv`, the
    // `diff.<driver>.textconv` program `builtin_diff()` runs.
    let lookups = crate::unpack_sparse::HeldLookups::new(repo);
    let mut lookup = crate::userdiff::Lookup::new(repo)?;
    // `--summary` reports creations, deletions and mode changes from the queue alone.
    let reads_attributes = want_content
        && (opts.fmt & ((F_CONTENT | F_CHECKDIFF) & !F_SUMMARY) != 0
            || opts.diff_from_contents()
            || pickaxe_needs_content);
    if !reads_attributes {
        // A raw or name-only listing never reads an attribute, so a bad `--attr-source`
        // is not diagnosed (attr.c:1201-1228 runs on the first lookup).
        lookup = lookup.without_attr_source_check();
    }
    let funcnames = resolve_drivers(&mut lookup, &deltas)?;
    // `builtin_diffstat()` runs, for `--dirstat=lines` too.
    let counts = opts.fmt & (F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT) != 0
        || opts.fmt & F_DIRSTAT != 0 && opts.dirstat.by_line;
    let mut analyses: Vec<Analysis> = Vec::with_capacity(deltas.len());
    if let Some(cache) = cache.as_mut() {
        // `--check` and a `--binary` patch load both sides before `diff_filespec_is_binary()`,
        // which then judges the content and not the size (diff.c:4283-4293, :4892-4906).
        if opts.fmt & F_CHECKDIFF != 0 || opts.binary && !counts {
            cache.filter.options.large_file_threshold_bytes = 0;
        }
        for (i, (d, drv)) in deltas.iter().zip(&funcnames).enumerate() {
            // A pair `diff_fill_oid_info()` dies on is never rendered; see below.
            if unhashable_side(&workdir, i, d).is_some() {
                analyses.push(Analysis::unmerged(hash_kind.null()));
                continue;
            }
            let tc = opts
                .allow_textconv
                .then(|| drv.as_ref().and_then(|x| x.settings.textconv.as_deref()))
                .flatten();
            analyses.push(analyze(
                cache,
                &repo.objects,
                d,
                &opts,
                hash_kind,
                &workdir,
                want_patch,
                drv.as_ref().and_then(|x| x.funcname.as_ref()),
                tc,
                &mut lookup,
            )?);
        }
    } else {
        for _ in &deltas {
            analyses.push(Analysis::unmerged(hash_kind.null()));
        }
    }

    // `run_diff_cmd()` (diff.c:4959-4961) sets `found_changes` for every rename and
    // copy, whatever its hunks, so `diff_flush()`'s quiet run keeps an exact `C100`.
    for (d, an) in deltas.iter().zip(analyses.iter_mut()) {
        if d.renamed() {
            an.changed = true;
        }
    }

    // `diffcore_pickaxe()` runs before the filter and before any output.
    if let Some(px) = &opts.pickaxe {
        apply_pickaxe(px, &mut deltas, &mut analyses);
    }
    if let Some(f) = &opts.filter {
        apply_filter(f, &mut deltas, &mut analyses);
    }

    // `run_diff()`, `run_diffstat()` and `run_checkdiff()` start every pair with
    // `diff_fill_oid_info()` (diff.c:5028-5029, :5084-5085, :5109-5110), so the first
    // pair whose worktree file cannot be hashed ends the command there. The quiet
    // patch run of `diff_from_contents` meets it inside the raw/name loop, the stat
    // family before it prints a count, `--check` in its own loop, and the patch after
    // the pairs ahead of it.
    let fills_oids = counts || opts.fmt & (F_PATCH | F_CHECKDIFF) != 0 || opts.diff_from_contents();
    let unhashable = match fills_oids && cache.is_some() {
        true => {
            let open = deltas.iter().enumerate().find_map(|(i, d)| unhashable_side(&workdir, i, d));
            let flush = match () {
                () if opts.fmt & F_CHECKDIFF != 0 => Flush::Check,
                () if counts && !opts.diff_from_contents() => Flush::Stat,
                () => Flush::Patch { rewrite: false, text: opts.text, loads: opts.binary, irreversible_delete: opts.irreversible_delete },
            };
            super::diff::Unhashable::or_threshold(open, repo, deltas.iter().map(|d| threshold_pair(d, &opts, flush)))?
        }
        false => None,
    };
    let mut halted = unhashable.is_some() && (opts.diff_from_contents() || counts);
    let fillable = unhashable.as_ref().map_or(usize::MAX, |u| u.index);
    if let (Some(u), true) = (&unhashable, opts.diff_from_contents()) {
        deltas.truncate(u.index);
        analyses.truncate(u.index);
    }

    // `diff_flush()`: with diff_from_contents each pair is run through the patch
    // machinery quietly first; pairs that produce nothing are not listed at all,
    // and the ones that survive carry the destination id it hashed.
    if opts.diff_from_contents() {
        let keep: Vec<bool> = analyses.iter().map(|a| a.changed).collect();
        retain_by(&mut deltas, &mut analyses, &keep);
        for (d, an) in deltas.iter_mut().zip(&analyses) {
            if d.unmerged {
                continue;
            }
            // Only the side git had left unset gets filled: under `-R` that is
            // the source column, otherwise the destination column.
            if d.old_valid() {
                d.src_id = an.src_id;
            }
            if d.new_valid() {
                d.dst_id = an.dst_id;
            }
        }
    }

    let mut out: Vec<u8> = Vec::new();
    let mut rest: Vec<u8> = Vec::new();
    // The spans of `rest` the painter wrote, already carrying `--line-prefix`.
    let mut painted: Vec<(usize, usize)> = Vec::new();
    let mut separator = false;
    let mut check_failed = false;
    // `whitespace_rule()`'s one `static struct attr_check` (ws.c:84-90), which `--check`
    // and the patch share, built by its first lookup; and the `die()` a lookup ended in.
    let mut ws_rules: Option<super::diff::WsRules<'_>> = None;
    let mut ws_died: Option<String> = None;

    // `show_combined_diff()` runs inline during the index scan, so a combined
    // path's output leads the section the queue then fills. It emits at most one
    // form per path: a `::`-prefixed raw/name record when a raw-ish format is on,
    // otherwise a `diff --cc` patch.
    let combine_raw = opts.fmt & (F_RAW | F_NAME | F_NAME_STATUS) != 0;
    if !combined.is_empty() {
        if combine_raw {
            for c in &combined {
                render_combined_raw(&mut out, repo, c, &opts);
            }
            separator = true;
        } else if opts.fmt & F_PATCH != 0 {
            // `show_patch_diff()` reads each result from the worktree
            // (combine-diff.c:1041-1117) through the reader `git diff` shares: a
            // symlink is its target, a directory its gitlink's `HEAD`, a file its
            // `convert_to_git()` image.
            let items: Vec<_> = combined
                .iter()
                .map(|c| {
                    let wt = (c.wt_mode != 0).then(|| kind_of(c.wt_mode));
                    let stages = c.parents.map(|(id, m)| (id, kind_of(m)));
                    (c.path.clone(), wt, stages)
                })
                .collect();
            let (results, died) = super::diff::worktree_combined_results(repo, &workdir, &items, opts.allow_textconv)?;
            let shown = died.as_ref().map_or(combined.len(), |(at, _)| *at);
            let mut combined_patch: Vec<u8> = Vec::new();
            for (c, result) in combined.iter().zip(&results).take(shown) {
                render_combined_patch(&mut combined_patch, repo, c, result, &opts)?;
            }
            // `convert_to_git()` died inside the index scan: the sections ahead of
            // that path were already printed, and the queue is never flushed.
            if let Some((_, die)) = died {
                let painted = super::diff::colorize_combined(combined_patch, &colors, &opts.line_prefix, 2);
                std::io::stdout().lock().write_all(&painted)?;
                return Err(die);
            }
            // `show_combined_diff()` prints the sections itself, in `dump_sline()`'s
            // own palette (combine-diff.c:752-873), and never through the emitter, so
            // `--word-diff`, `--color-moved` and the whitespace highlighting do not
            // reach them, and they lead whatever `diff_flush()` prints for the queue.
            // They carry `--line-prefix` already, on every line but the bare `mode`
            // one. `run_diff_files()` combines a path only at `num_compare_stages == 2`
            // (diff-lib.c:211), so every section has two sign columns.
            out.extend_from_slice(&super::diff::colorize_combined(
                combined_patch,
                &colors,
                &opts.line_prefix,
                2,
            ));
        }
    }

    if !deltas.is_empty() {
        if opts.fmt & (F_RAW | F_NAME | F_NAME_STATUS) != 0 {
            out.extend_from_slice(&render_raw(repo, &deltas, &opts));
            separator = true;
        }
        if opts.fmt & F_CHECKDIFF != 0 && !halted {
            // `builtin_checkdiff()` asks both attributes per pair (diff.c:4276-4277).
            let check_rules = ws_rules.get_or_insert_with(|| super::diff::WsRules::new(repo));
            // A lookup that dies is `whitespace_rule()`'s `die()` (ws.c:107-109): the
            // pairs ahead of it are checked and printed, and nothing after it is.
            let mut pairs: Vec<CheckPair<'_>> = Vec::with_capacity(deltas.len());
            for (d, an) in deltas.iter().zip(&analyses).take(fillable) {
                // `run_checkdiff()` returns before either lookup for an unmerged pair;
                // `attr_path` is the unstripped name (diff.c:5102-5107).
                let (ws_rule, marker_size) = match d.unmerged {
                    true => (0, DEFAULT_CONFLICT_MARKER_SIZE),
                    false => match check_rules.rule(d.disk.as_bstr()) {
                        Ok(rule) => (rule, check_rules.marker_size(d.disk.as_bstr())),
                        Err(msg) => {
                            ws_died = Some(msg);
                            break;
                        }
                    },
                };
                pairs.push(CheckPair {
                    checkable: !d.unmerged && d.new_valid() && !an.binary,
                    path: &d.path,
                    old_data: &an.old_data,
                    new_data: &an.new_data,
                    ws_rule,
                    marker_size,
                    new_is_link: d.new_valid() && d.dst_mode & S_IFMT == 0o120000,
                });
            }
            check_failed = render_check(&mut rest, &pairs, &colors);
            halted |= ws_died.is_some();
        }

        let dirstat_by_line = opts.fmt & F_DIRSTAT != 0 && opts.dirstat.by_line;
        if !halted && (opts.fmt & (F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT) != 0 || dirstat_by_line) {
            let stats = compute_diffstat(&deltas, &analyses, &opts);
            if opts.fmt & F_NUMSTAT != 0 {
                render_numstat(&mut rest, &stats, &opts);
            }
            if opts.fmt & F_DIFFSTAT != 0 {
                diffstat::show_stats(&mut rest, &stat_rows(&stats), &opts.stat, &colors);
            }
            if opts.fmt & F_SHORTSTAT != 0 {
                diffstat::show_shortstats(&mut rest, &stat_rows(&stats));
            }
            if dirstat_by_line {
                let files: Vec<(BString, u64)> = stats
                    .iter()
                    .map(|f| {
                        let damage = u64::from(f.added) + u64::from(f.deleted);
                        let damage = if f.binary { damage.div_ceil(64) } else { damage };
                        (f.path.clone(), damage)
                    })
                    .collect();
                render_dirstat(&mut rest, files, &opts.dirstat);
            }
            separator = true;
        }
        if !halted && opts.fmt & F_DIRSTAT != 0 && !dirstat_by_line {
            let files = dirstat_damage(&deltas, &analyses, &opts);
            render_dirstat(&mut rest, files, &opts.dirstat);
        }

        if !halted && opts.fmt & F_SUMMARY != 0 && !summary_is_empty(&deltas) {
            for d in &deltas {
                render_summary(&mut rest, d);
            }
            separator = true;
        }
    }

    // `DIFF_SYMBOL_SEPARATOR` goes out ahead of the first pair, whatever becomes of it.
    let queued = !deltas.is_empty();
    if let Some(u) = &unhashable {
        deltas.truncate(u.index);
        analyses.truncate(u.index);
    }
    if !halted && opts.fmt & F_PATCH != 0 && queued {
        if separator {
            rest.push(b'\n');
        }
        // The whole patch is assembled uncolored first, then re-emitted in one pass
        // through git's `fn_out_consume()` chain with each file pair's whitespace
        // state — `diff_flush_patch_all_file_pairs()`'s ordering, which is what lets
        // `--color-moved` and `--word-diff` see every pair at once.
        let paint_opts = diff_color::PaintOptions {
            ws_error_highlight: opts.ws_error_highlight,
            indicators: (opts.ind_new, opts.ind_old, opts.ind_ctx),
            // `diff.suppressBlankEmpty` is not read by this module, so the sign of
            // an empty context line is always kept, as git's default does.
            suppress_blank_empty: false,
            // The painter prefixes what it writes, placing it itself inside the
            // word diff's records; see [`diff_color::PaintOptions::line_prefix`].
            line_prefix: opts.line_prefix.clone(),
            ..Default::default()
        };
        let mut plain: Vec<u8> = Vec::new();
        let mut files: Vec<diff_color::FilePaint> = Vec::new();
        // `fill_metainfo()`'s abbreviation length (diff.c:4915):
        //     int abbrev = o->abbrev ? o->abbrev : DEFAULT_ABBREV;
        //     if (o->flags.full_index) abbrev = hexsz;
        // so `--full-index` wins outright, an explicit `--abbrev=<n>` (already clamped
        // to `[MINIMUM_ABBREV, hexsz]` by the parser) is used verbatim, and every other
        // spelling — no flag, a bare `--abbrev`, `--no-abbrev` — leaves `o->abbrev` at 0
        // and falls back to `DEFAULT_ABBREV`, which `core.abbrev` sets. `--no-abbrev`
        // widens only the raw listing, never this line.
        let hexsz = repo.object_hash().len_in_hex();
        // `--binary`'s payload is deflated at git's `zlib_compression_level`; read it
        // once rather than per file.
        let zlib_level = super::binary_patch::loose_compression_level(repo);
        let patch_abbrev = match (opts.full_index, opts.abbrev) {
            (true, _) => hexsz,
            (false, Some(Some(n))) => n.clamp(crate::abbrev::MINIMUM_ABBREV, hexsz),
            (false, _) => crate::abbrev::configured_abbrev(repo, hexsz),
        };
        // `run_diff()` (diff.c:5052) renders a pair whose two sides differ in `S_IFMT`
        // as a deletion patch followed by a creation patch. Only the patch formats see
        // it: `run_diffstat()` (diff.c:5078) and `diff_flush_raw()` are handed the
        // unsplit pair, which is why `--stat` shows one row and `--raw` one `T` record.
        // So the halves live beside `deltas`, and are analyzed here — after the pickaxe
        // and `--diff-filter` have finished rearranging the queue.
        let mut splits: Vec<Option<(Delta, Analysis, Delta, Analysis)>> =
            Vec::with_capacity(deltas.len());
        for (d, drv) in deltas.iter().zip(&funcnames) {
            // Both halves of the split name the same path as the pair they came from,
            // so `userdiff_find_by_path()` gives them the pair's own driver.
            let ff = drv.as_ref().and_then(|x| x.funcname.as_ref());
            let tc = opts
                .allow_textconv
                .then(|| drv.as_ref().and_then(|x| x.settings.textconv.as_deref()))
                .flatten();
            splits.push(match (split_type_change(d), cache.as_mut()) {
                (Some((del, add)), Some(cache)) => {
                    let del_an = analyze(
                        cache,
                        &repo.objects,
                        &del,
                        &opts,
                        hash_kind,
                        &workdir,
                        true,
                        ff,
                        tc,
                        &mut lookup,
                    )?;
                    let add_an = analyze(
                        cache,
                        &repo.objects,
                        &add,
                        &opts,
                        hash_kind,
                        &workdir,
                        true,
                        ff,
                        tc,
                        &mut lookup,
                    )?;
                    Some((del, del_an, add, add_an))
                }
                _ => None,
            });
        }
        let mut word_res = std::collections::HashMap::new();
        for ((d, an), split) in deltas.iter().zip(&analyses).zip(&splits) {
            let steps: Vec<(&Delta, &Analysis)> = match split {
                Some((del, del_an, add, add_an)) => vec![(del, del_an), (add, add_an)],
                None => vec![(d, an)],
            };
            for (d, an) in steps {
                // `builtin_diff()`'s submodule branches (diff.c:3870), which sit
                // downstream of `run_diff()`'s type-change split so each half is
                // tested on its own. Under the default `short` format a gitlink pair
                // falls through and diffs the synthetic `Subproject commit <oid>`
                // blobs instead, which is why only these two need the branch.
                //
                // The section is emitted already painted, so the plain run collected
                // so far has to be coloured and flushed ahead of it — the same splice
                // `git diff` performs at diff.rs:2428.
                if opts.submodule_format != super::diff::SubmoduleFormat::Short
                    && !d.unmerged
                    && d.src_mode & S_IFMT == 0o160000
                    && d.dst_mode & S_IFMT == 0o160000
                {
                    let at = rest.len();
                    rest.extend_from_slice(&diff_color::colorize_patch_ex(
                        &plain,
                        &colors,
                        &paint_opts,
                        &files,
                        diff_color::FilePaint::new(ws_rule),
                        &extra,
                    ));
                    painted.push((at, rest.len()));
                    plain.clear();
                    files.clear();
                    // `p->two->oid` for a worktree gitlink is the commit the
                    // submodule has checked out; `dst_id` was nulled once it moved.
                    let two = d.new_commit.unwrap_or(d.dst_id);
                    if opts.submodule_format == super::diff::SubmoduleFormat::Log {
                        super::diff_pairs::show_submodule_diff_summary(
                            &mut rest,
                            &repo,
                            &d.path,
                            &d.src_id,
                            &two,
                            d.dirty_submodule,
                            patch_abbrev,
                            &colors,
                        );
                    } else {
                        super::diff::submodule_inline_section(
                            &mut rest,
                            &repo,
                            &d.path,
                            &d.src_id,
                            &two,
                            d.dirty_submodule,
                            patch_abbrev,
                            &colors,
                            opts.src_prefix.as_bytes(),
                            opts.dst_prefix.as_bytes(),
                            hash_kind,
                        );
                    }
                    continue;
                }
                let before = plain.len();
                render_patch(&mut plain, d, an, &opts, patch_abbrev, zlib_level);
                // `builtin_diff()` asks `whitespace_rule(o->repo->index, name_b)` for a
                // pair it takes into its text arm (diff.c:4009-4013), `name_b` being the
                // `strip_prefix()`ed post-image name; an unmerged path, a deletion under
                // `-D` and a binary pair never get there.
                let text_arm = !d.unmerged && !(opts.irreversible_delete && !d.new_valid()) && (!an.binary || opts.text);
                let rule = match text_arm {
                    true => super::diff::pair_ws_rule(
                        ws_rules.get_or_insert_with(|| super::diff::WsRules::new(repo)),
                        d.path.as_bstr(),
                        d.new_valid() && d.dst_mode & S_IFMT == 0o120000,
                    ),
                    false => Ok(ws_rule),
                };
                // `init_diff_words_data()` follows it there (diff.c:4053-4054).
                let want_words = text_arm && extra.wants_driver_word_regex();
                let painted = rule.and_then(|rule| {
                    let one = lookup.for_path(d.src_disk().as_bstr())?;
                    let two = lookup.for_path(d.disk.as_bstr())?;
                    super::diff::driver_word_regex(&mut word_res, one.as_deref(), two.as_deref(), want_words)
                        .map(|re| (rule, re))
                });
                let (file_ws_rule, word_regex) = match painted {
                    Ok(painted) => painted,
                    Err(msg) => {
                        // The `die()` leaves the pairs before this one out, and of this
                        // one only the header `must_show_header` emitted ahead of the
                        // lookup (diff.c:3999-4004).
                        let must_show_header = !d.old_valid()
                            || !d.new_valid()
                            || d.src_mode != d.dst_mode
                            || d.src.is_some()
                            || d.score != 0;
                        let kept = super::diff::patch_header_kept(must_show_header, &plain[before..]);
                        plain.truncate(before + kept);
                        if kept != 0 {
                            files.push(diff_color::FilePaint::new(ws_rule));
                        }
                        ws_died = Some(msg);
                        break;
                    }
                };
                if plain.len() != before {
                    files.push(diff_color::FilePaint {
                        ws_rule: file_ws_rule,
                        blank_at_eof: diff_color::check_blank_at_eof(&an.old_data, &an.new_data),
                        word_regex,
                    });
                }
            }
            if ws_died.is_some() {
                break;
            }
        }
        // Under `--color-moved` the patch is held in `o->emitted_symbols` until the
        // last pair (diff.c:7088-7120), so a `die()` on the way leaves none of it.
        if ws_died.is_some() && colors.enabled() && extra.color_moved.is_some_and(|m| m != diff_color::ColorMoved::No) {
            plain.clear();
            files.clear();
        }
        let at = rest.len();
        rest.extend_from_slice(&diff_color::colorize_patch_ex(
            &plain,
            &colors,
            &paint_opts,
            &files,
            diff_color::FilePaint::new(ws_rule),
            &extra,
        ));
        painted.push((at, rest.len()));
    }

    if !opts.line_prefix.is_empty() {
        rest = super::diff::apply_line_prefix_except(rest, &opts.line_prefix, &painted);
    }
    out.extend_from_slice(&rest);

    lookups.replace(|held| {
        use super::filespec::{FlushPair, Pass};
        let dirstat = opts.fmt & F_DIRSTAT != 0 && !opts.dirstat.by_line && !opts.dirstat.by_file;
        let passes: Vec<Pass> = [
            (opts.diff_from_contents(), Pass::Patch),
            (opts.fmt & F_CHECKDIFF != 0, Pass::Check),
            (counts, Pass::Stat),
            (dirstat, Pass::Dirstat),
            (opts.fmt & F_PATCH != 0, Pass::Patch),
        ]
        .into_iter()
        .filter_map(|(runs, pass)| runs.then_some(pass))
        .collect();
        let pairs: Vec<FlushPair> = deltas
            .iter()
            .filter_map(|d| {
                let (one, two, _) = threshold_pair(d, &opts, Flush::Stat)?;
                Some(FlushPair::new(&one, &two, d.path.as_bstr()))
            })
            .collect();
        super::filespec::flush_lookups(repo, true, &pairs, &passes, &held)
    });

    // `--output=<file>` points git's output `FILE*` at a file; every rendered byte
    // goes there instead of stdout, while the exit status is still computed below.
    match &opts.output_file {
        Some(path) => std::fs::write(path, &out)?,
        None => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&out)?;
            stdout.flush()?;
        }
    }
    if let Some(msg) = ws_died {
        return Err(crate::fatal::die(msg));
    }
    if let Some(u) = unhashable {
        return Err(u.die());
    }

    // `diff_result_code()`: `diff_warn_rename_limit()` first (diff.c:7526-7528), then
    // bit 0 is `--exit-code`, bit 1 is `--check`.
    rename_warnings.emit("diff.renameLimit");
    let mut code = 0u8;
    let has_changes = !combined.is_empty()
        || if opts.diff_from_contents() {
            analyses.iter().any(|a| a.changed)
        } else {
            !deltas.is_empty()
        };
    if opts.exit_code && has_changes {
        code |= 1;
    }
    if opts.fmt & F_CHECKDIFF != 0 && check_failed {
        code |= 2;
    }
    Ok(ExitCode::from(code))
}

/// The pair's side `diff_fill_oid_info()` (diff.c:4969-4985) would hash and cannot:
/// a regular file with no valid id — the worktree side, wherever `-R` put it, or a
/// side `hash_filespec()` filled without setting `oid_valid` — that will not open.
/// `one` is filled first. `run_diff()` returns for an unmerged pair before either.
fn unhashable_side(workdir: &Path, i: usize, d: &Delta) -> Option<super::diff::Unhashable> {
    if d.unmerged {
        return None;
    }
    let worktree = |mode: u32, id: &ObjectId, hashed: bool| mode & S_IFMT == 0o100000 && (id.is_null() || hashed);
    let one = worktree(d.src_mode, &d.src_id, d.hashed[0])
        .then(|| super::diff::unhashable_worktree_file(workdir, i, d.src_disk()))
        .flatten();
    one.or_else(|| {
        worktree(d.dst_mode, &d.dst_id, d.hashed[1])
            .then(|| super::diff::unhashable_worktree_file(workdir, i, &d.disk))
            .flatten()
    })
}

/// The pair as [`super::filespec::ThresholdRefusal`] weighs it in `flush`, or `None` for an
/// unmerged one, which `run_diff()` returns for before it fills anything (diff.c:5022-5026).
fn threshold_pair<'a>(
    d: &'a Delta,
    opts: &Opts,
    flush: Flush,
) -> Option<(super::filespec::Side<'a>, super::filespec::Side<'a>, Flush)> {
    if d.unmerged {
        return None;
    }
    let side = |path: &'a BString, mode: u32, id: &ObjectId, i: usize| super::filespec::Side {
        path: path.as_bstr(),
        mode,
        worktree: id.is_null() || d.hashed[i],
        textconv: opts.allow_textconv,
        judged: d.judged[i],
    };
    let flush = match flush {
        Flush::Patch { text, loads, irreversible_delete, .. } => Flush::Patch {
            rewrite: d.score != 0 && d.src_disk() == &d.disk,
            text,
            loads: loads && d.src_id != d.dst_id,
            irreversible_delete,
        },
        other => other,
    };
    Some((side(d.src_disk(), d.src_mode, &d.src_id, 0), side(&d.disk, d.dst_mode, &d.dst_id, 1), flush))
}

/// `diff_change()` under `--reverse-diff`: the two sides swap wholesale, and the
/// status follows from the swapped validity.
fn reverse_delta(d: &mut Delta) {
    if d.unmerged {
        return;
    }
    std::mem::swap(&mut d.src_mode, &mut d.dst_mode);
    std::mem::swap(&mut d.src_id, &mut d.dst_id);
    d.status = match (d.old_valid(), d.new_valid()) {
        (false, true) => b'A',
        (true, false) => b'D',
        _ if d.status == b'T' => b'T',
        _ => b'M',
    };
}

/// The `diffopt.prefix` `diff_setup_done()` leaves behind, or `None` when it is
/// `NULL` or empty (a bare `--relative` at the top of the worktree).
fn relative_prefix(repo: &gix::Repository, relative: &Relative) -> Result<Option<BString>> {
    if !relative.name {
        return Ok(None);
    }
    let prefix: BString = match &relative.arg {
        Some(arg) => arg.clone(),
        None => match repo.prefix()? {
            Some(p) if !p.as_os_str().is_empty() => {
                let mut p = gix::path::into_bstr(p).into_owned();
                p.push(b'/');
                p
            }
            _ => return Ok(None),
        },
    };
    Ok((!prefix.is_empty()).then_some(prefix))
}

/// `--relative[=<p>]`: keep only the records whose path starts with the prefix —
/// `run_diff_files()`'s `strncmp(ce->name, prefix, prefix_length)` (diff-lib.c:150-152),
/// a byte prefix rather than a directory match — and strip it from the *rendered*
/// path the way `strip_prefix()` does (diff.c:4988-5001): `prefix_length` bytes, then
/// one `/` if that is what follows. The on-disk path is left alone.
fn apply_relative(deltas: &mut Vec<Delta>, prefix: Option<&BString>) {
    let Some(prefix) = prefix else {
        return;
    };
    deltas.retain_mut(|d| {
        if !d.disk.starts_with(prefix) {
            return false;
        }
        d.path = strip_relative(&d.disk, Some(prefix));
        true
    });
}

/// `strip_prefix()` (diff.c:4988-5001) on one repository-root relative name:
/// `prefix_length` bytes, then one `/` if that is what follows.
fn strip_relative(disk: &BString, prefix: Option<&BString>) -> BString {
    let Some(prefix) = prefix else {
        return disk.clone();
    };
    let rest = disk.get(prefix.len()..).unwrap_or_default();
    rest.strip_prefix(b"/").unwrap_or(rest).into()
}

/// `--relative[=<p>]` for the combined-diff paths: the same `strncmp()` narrowing,
/// but no stripping — combine-diff.c never consults `diffopt.prefix`, so `-c`/`--cc`
/// print (and read) the full path.
fn apply_relative_combined(combined: &mut Vec<CombinedPath>, prefix: Option<&BString>) {
    if let Some(prefix) = prefix {
        combined.retain(|c| c.path.starts_with(prefix));
    }
}

/// The `diffcore_std()` break/rename/merge-broken slice (diff.c:7489-7495) over this
/// command's queue, through the shared [`diffcore_rename`] port: build git's
/// filespec/filepair queue from the deltas, run the passes, let
/// `diff_resolve_rename_copy()` assign every status letter, then rebuild the deltas
/// from the pairs that survive.
///
/// The queue is the one `run_diff_files()` builds. A source side is the index entry
/// (`oid_valid`) and a destination side the worktree file, whose id stays unset
/// until `hash_filespec()` fills it mid-pass — that filled-in id is what `--raw`
/// then prints. `-R` has already swapped the two. `diff_unmerge()`'s pair carries
/// no source and the worktree file's mode (diff-lib.c:221-224), so it is a
/// destination (diffcore-rename.c:1420-1433) and may take a deleted path as its
/// `p->one`. A `diff_same()` pair shares one filespec between its sides
/// (diff.c:7716-7719), exactly as the arena index does here.
fn apply_rename_detection(
    repo: &gix::Repository,
    workdir: &Path,
    deltas: &mut Vec<Delta>,
    opts: &Opts,
    prefix: Option<&BString>,
) -> Result<diffcore_rename::Warnings> {
    let null = repo.object_hash().null();
    let spec = |path: &BString, mode: u32, id: ObjectId| match mode {
        0 => diffcore_rename::FileSpec::absent(path.clone()),
        _ => diffcore_rename::FileSpec::new(path.clone(), mode, id, id != null),
    };
    let mut q = diffcore_rename::Queue::default();
    // What a gitlink side carries that no filespec has room for, keyed by its spec.
    let mut submodule_state: BTreeMap<usize, (u8, Option<ObjectId>)> = BTreeMap::new();
    for d in deltas.drain(..) {
        let one = q.add_spec(spec(d.src_disk(), d.src_mode, d.src_id));
        let two = match d.same {
            true => one,
            false => q.add_spec(spec(&d.disk, d.dst_mode, d.dst_id)),
        };
        if d.dirty_submodule != 0 || d.new_commit.is_some() {
            // `-R` moved the worktree side, and its `dirty_submodule`, into `p->one`.
            let side = if opts.reverse { one } else { two };
            q.specs[side].dirty_submodule = d.dirty_submodule;
            submodule_state.insert(side, (d.dirty_submodule, d.new_commit));
        }
        let pair = q.add_pair(one, two);
        q.pairs[pair].unmerged = d.unmerged;
    }

    let mut cache = repo.diff_resource_cache(
        Mode::ToGit,
        WorktreeRoots {
            old_root: None,
            new_root: Some(workdir.to_owned()),
        },
    )?;
    // The port marks a hashed spec `oid_valid`; git does not (see [`Delta::hashed`]).
    let valid_before: Vec<bool> = q.specs.iter().map(|s| s.oid_valid).collect();
    let mut content = super::diff::DeltaContent {
        repo,
        cache: &mut cache,
        workdir: Some(workdir.to_owned()),
    };
    let warnings = diffcore_rename::run(&mut q, &opts.rename, &mut content);
    diffcore_rename::resolve_rename_copy(&mut q);

    for p in &q.pairs {
        let (one, two) = (&q.specs[p.one], &q.specs[p.two]);
        let sub = submodule_state
            .get(&p.two)
            .or_else(|| submodule_state.get(&p.one))
            .copied();
        deltas.push(Delta {
            src_mode: one.mode,
            dst_mode: two.mode,
            src_id: if one.valid() { one.oid } else { null },
            dst_id: if two.valid() { two.oid } else { null },
            status: p.status,
            path: strip_relative(&two.path, prefix),
            disk: two.path.clone(),
            unmerged: p.unmerged,
            dirty_submodule: sub.map_or(0, |s| s.0),
            new_commit: sub.and_then(|s| s.1),
            src: (one.path != two.path).then(|| SrcPath {
                path: strip_relative(&one.path, prefix),
                disk: one.path.clone(),
            }),
            score: p.score,
            same: false,
            hashed: [one.oid_valid && !valid_before[p.one], two.oid_valid && !valid_before[p.two]],
            judged: [one.judged, two.judged],
        });
    }
    Ok(warnings)
}

/// Drop every delta whose `keep` flag is false, in lock step with its analysis.
fn retain_by(deltas: &mut Vec<Delta>, analyses: &mut Vec<Analysis>, keep: &[bool]) {
    let mut i = 0usize;
    deltas.retain(|_| {
        let k = keep.get(i).copied().unwrap_or(false);
        i += 1;
        k
    });
    let mut j = 0usize;
    analyses.retain(|_| {
        let k = keep.get(j).copied().unwrap_or(false);
        j += 1;
        k
    });
}

/// `diffcore_apply_filter()` / `match_filter()`.
fn apply_filter(f: &Filter, deltas: &mut Vec<Delta>, analyses: &mut Vec<Analysis>) {
    // `match_filter()` (diff.c:7272-7281): a modification `diffcore_break()` left a
    // score on answers to `B`, not `M`.
    let letter = |d: &Delta| match (d.status, d.score) {
        (b'M', s) if s != 0 => b'B',
        (st, _) => st,
    };
    let keep: Vec<bool> = deltas.iter().map(|d| f.keep.contains(&letter(d))).collect();
    if f.all_or_none {
        if keep.iter().any(|k| *k) {
            return;
        }
        deltas.clear();
        analyses.clear();
        return;
    }
    retain_by(deltas, analyses, &keep);
}

/// `diffcore_pickaxe()`.
fn apply_pickaxe(px: &Pickaxe, deltas: &mut Vec<Delta>, analyses: &mut Vec<Analysis>) {
    let keep: Vec<bool> = deltas
        .iter()
        .zip(analyses.iter())
        .map(|(d, an)| pickaxe_hit(px, d, an))
        .collect();
    if px.all {
        if keep.iter().any(|k| *k) {
            return;
        }
        deltas.clear();
        analyses.clear();
        return;
    }
    retain_by(deltas, analyses, &keep);
}

/// `has_changes()` for `-S`, `diff_grep()` for `-G`, and `pickaxe_match()`'s objfind
/// branch for `--find-object`.
fn pickaxe_hit(px: &Pickaxe, d: &Delta, an: &Analysis) -> bool {
    // `DIFF_PICKAXE_KIND_OBJFIND`, shared with `diff` and `diff-index`: a pair matches
    // when either valid side's recorded object id is in the set. The worktree side's
    // id is left null at this stage (git never hashes it for objfind), so in practice
    // only the staged side can match.
    if let PickaxeKind::ObjFind(ids) = &px.kind {
        return diff_pickaxe::objfind_hit(
            ids,
            d.old_valid().then_some(d.src_id),
            d.new_valid().then_some(d.dst_id),
        );
    }
    if !d.old_valid() && !d.new_valid() {
        return false;
    }
    match &px.kind {
        PickaxeKind::Occurrences(needle) => {
            if let diff_pickaxe::Needle::Literal(n) = needle {
                if n.is_empty() {
                    return false;
                }
            }
            let old = if d.old_valid() { needle.count(&an.old_data) } else { 0 };
            let new = if d.new_valid() { needle.count(&an.new_data) } else { 0 };
            match (d.old_valid(), d.new_valid()) {
                (false, true) => new != 0,
                (true, false) => old != 0,
                _ => old != new,
            }
        }
        PickaxeKind::Grep(needle) => {
            // With one side missing, git greps the whole surviving blob; otherwise
            // only the added and removed lines are examined.
            if !d.old_valid() {
                return needle.is_match(&an.new_data);
            }
            if !d.new_valid() {
                return needle.is_match(&an.old_data);
            }
            match &an.hunks {
                None => false,
                Some(h) => byte_lines(h).iter().any(|l| {
                    matches!(l.first().copied(), Some(b'+') | Some(b'-')) && needle.is_match(&l[1..])
                }),
            }
        }
        PickaxeKind::ObjFind(_) => unreachable!("objfind handled above"),
    }
}

/// `prepare_order()`: read the order file into a list of glob patterns. Blank lines
/// and lines beginning with `#` are skipped; a leading `\#` is an escaped literal `#`.
/// git silently proceeds with no patterns when the file cannot be read.
pub(crate) fn read_order_file(path: &str) -> anyhow::Result<Vec<Vec<u8>>> {
    read_order_file_at(path, std::path::Path::new(path))
}

/// [`read_order_file`] for a caller whose working directory is not the one git
/// would be standing in: `path` is the name git prints, `open` the file it opens.
pub(crate) fn read_order_file_at(
    path: &str,
    open: &std::path::Path,
) -> anyhow::Result<Vec<Vec<u8>>> {
    // `prepare_order()`'s `die_errno(_("failed to read orderfile '%s'"), orderfile)`:
    // an order file that cannot be opened ends the run at 128 rather than leaving
    // the queue in its original order.
    let data = std::fs::read(open).map_err(|e| {
        // `die_errno`'s `: <strerror>` tail. `std::io::Error`'s Display appends
        // ` (os error N)`, which git does not print.
        let text = e.to_string();
        let reason = match text.find(" (os error ") {
            Some(i) => &text[..i],
            None => text.as_str(),
        };
        crate::fatal::die(format!("failed to read orderfile '{path}': {reason}"))
    })?;
    let mut order = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let pat = if line.starts_with(b"\\#") { &line[1..] } else { line };
        order.push(pat.to_vec());
    }
    Ok(order)
}

/// `diffcore_order()` (diffcore-order.c:112-127) over any queue: a stable sort on
/// the index of the first pattern each pair's path — `p->two->path`, the
/// repository-relative name — matches, so pairs no pattern names keep their
/// place at the end. `compare_objs_order()` breaks ties on the original position.
pub(crate) fn order_queue<T>(order: &[Vec<u8>], queue: &mut [T], path: impl Fn(&T) -> &[u8]) {
    queue.sort_by_cached_key(|item| match_order(order, path(item)));
}

/// `match_order()`: the index of the first order-file pattern that matches `path`,
/// or `order.len()` when none does. git matches the full path, then repeatedly strips
/// the trailing `/component` and retries so a pattern can name a parent directory.
pub(crate) fn match_order(order: &[Vec<u8>], path: &[u8]) -> usize {
    use gix::glob::wildmatch::Mode;
    for (i, pat) in order.iter().enumerate() {
        let mut p = path;
        loop {
            if gix::glob::wildmatch(pat.as_bstr(), p.as_bstr(), Mode::empty()) {
                return i;
            }
            match p.iter().rposition(|&b| b == b'/') {
                Some(idx) => p = &p[..idx],
                None => break,
            }
        }
    }
    order.len()
}

// ---------------------------------------------------------------------------
// change collection
// ---------------------------------------------------------------------------

/// The blob comparator this module drives gix with: `FastEq`, which reports a change
/// only when the content really differs.
///
/// gix consults a comparator in the two cases where the cheap stat check did not settle
/// the entry, and `ie_match_stat()` treats them differently:
///
/// * the stat data genuinely differs (a bare `touch`) — `ce_match_stat_basic()` already
///   returned non-zero, git never opens the file, and `diff-files`, which does not
///   refresh the index, reports the path as modified.
/// * the stat data matches but the entry is *racy* (its mtime is at or after the index
///   timestamp), so the stat comparison cannot be trusted. git falls through to
///   `ce_modified_check_fs()`, which hashes the worktree file and reports the path only
///   when the hash differs.
///
/// gix calls the comparator identically in both, so the split is made afterwards: a
/// content-equal entry comes back as `EntryStatus::NeedsUpdate(new_stat)`, and
/// [`Collector::visit_entry`] re-runs the stat comparison on that payload to tell the
/// racily-clean entry (drop it) from the merely touched one (report `M`).
type StatOnly = gix::status::plumbing::index_as_worktree::traits::FastEq;

/// Accumulates one or two [`Delta`]s per visited index entry.
struct Collector<'a> {
    /// `core.trustCTime`/`core.checkStat`, for re-testing a `NeedsUpdate` payload.
    stat_opts: gix::index::entry::stat::Options,
    /// The index the walk visits, for the stat data of an unmerged path's stages,
    /// which gix's conflict report does not carry.
    index: &'a gix::index::State,
    /// `check_removed()`, `ce_mode_from_stat()` and the ordinary comparison an
    /// unmerged path's selected stage falls through to.
    compare: EntryCompare<'a>,
    /// The first `die()` an entry comparison raised; the walk cannot return it.
    error: Option<anyhow::Error>,
    null: ObjectId,
    /// `-0`/`-1`/`-2`/`-3`: which conflict stage the second record compares.
    unmerged_stage: u8,
    /// `revs->combine_merges`: an unmerged path with both stage #2 and stage #3 is
    /// diverted to [`Collector::combined`] instead of producing a `U` marker plus a
    /// two-way record.
    combine: bool,
    /// `flags.dirty_submodules`, which `diff_setup_done()` raises for a patch
    /// (diff.c:5314-5315): `match_stat_with_submodule()` only asks a submodule whose
    /// `HEAD` moved whether it is dirty when it is set (diff-lib.c:100-103).
    dirty_submodules: bool,
    deltas: Vec<Delta>,
    combined: Vec<CombinedPath>,
}

/// One pair the ordinary `run_diff_files()` comparison queues for an index entry
/// (diff-lib.c:234-310): `diff_addremove('-')` for a removal, else `diff_change()`.
pub(super) struct EntryPair {
    pub(super) src_mode: u32,
    pub(super) dst_mode: u32,
    pub(super) src_id: ObjectId,
    pub(super) dst_id: ObjectId,
    /// `D`, or `T`/`M` as `diff_resolve_rename_copy()` names a change by whether
    /// `S_IFMT` differs (`DIFF_PAIR_TYPE_CHANGED`).
    pub(super) status: u8,
    pub(super) dirty_submodule: u8,
    /// A gitlink over a directory: the commit its checkout has, as
    /// [`Delta::new_commit`] keeps it.
    pub(super) new_commit: Option<ObjectId>,
}

/// The per-entry half of `run_diff_files()` that runs outside gix's status walk:
/// an unmerged path's selected stage, which the C loop leaves in `ce` and hands to
/// the ordinary comparison (diff-lib.c:213-216), and the `wt_mode` of its
/// `diff_unmerge()` pair (diff-lib.c:161-170).
pub(super) struct EntryCompare<'r> {
    repo: &'r gix::Repository,
    workdir: &'r Path,
    stat: super::read_tree::StatCtx,
    /// How `match_stat_with_submodule()` and `is_submodule_ignored()` resolve a
    /// gitlink's ignore level; see [`super::status::gitlink_ignore`].
    submodules: gix::status::Submodule,
    /// `trust_executable_bit` (`core.fileMode`).
    executable_bit: bool,
    /// `has_symlinks` (`core.symlinks`).
    symlinks: bool,
    /// `flags.dirty_submodules` (diff-lib.c:101).
    dirty_submodules: bool,
    null: ObjectId,
}

impl<'r> EntryCompare<'r> {
    pub(super) fn new(
        repo: &'r gix::Repository,
        index: &gix::index::File,
        submodules: gix::status::Submodule,
        dirty_submodules: bool,
    ) -> Result<Self> {
        let caps = repo.filesystem_options()?;
        Ok(Self {
            repo,
            workdir: repo.workdir().ok_or_else(crate::fatal::need_work_tree)?,
            stat: super::read_tree::StatCtx::new(repo, index)?,
            submodules,
            executable_bit: caps.executable_bit,
            symlinks: caps.symlink,
            dirty_submodules,
            null: ObjectId::null(repo.object_hash()),
        })
    }

    /// `check_removed()` (diff-lib.c:42-77): the `lstat()` of a work tree entity
    /// still to be compared with `ce`, or `None` when it was removed. A directory
    /// stands for a gitlink whether or not it is checked out, and for anything
    /// else only when it is a repository whose `HEAD` resolves.
    fn check_removed(&self, ce_mode: u32, rela_path: &gix::bstr::BStr) -> Option<std::fs::Metadata> {
        let md = std::fs::symlink_metadata(self.workdir.join(gix::path::from_bstr(rela_path))).ok()?;
        if super::check_ignore::has_symlink_leading_path(self.workdir, rela_path) {
            return None;
        }
        if md.is_dir()
            && ce_mode != 0o160000
            && super::worktree_filespec::gitlink_head(self.workdir, rela_path).is_none()
        {
            return None;
        }
        Some(md)
    }

    /// `ce_mode_from_stat()` (read-cache.h:16-29) over `create_ce_mode()`
    /// (object.h:133-143): only the owner `x` bit counts, and without
    /// `core.symlinks`/`core.fileMode` a regular file keeps the entry's mode.
    fn ce_mode_from_stat(&self, ce_mode: u32, md: &std::fs::Metadata) -> u32 {
        let ft = md.file_type();
        let ce_is_reg = ce_mode & 0o170000 == 0o100000;
        if ft.is_file() && !self.symlinks && ce_mode == 0o120000 {
            return ce_mode;
        }
        if ft.is_file() && !self.executable_bit {
            return if ce_is_reg { ce_mode } else { 0o100644 };
        }
        if ft.is_symlink() {
            return 0o120000;
        }
        if ft.is_dir() {
            return 0o160000;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if md.permissions().mode() & 0o100 != 0 {
                return 0o100755;
            }
        }
        0o100644
    }

    /// `check_removed()` then `ce_mode_from_stat()` for an entry of mode `ce_mode`,
    /// or `0` when it was removed: the `wt_mode` of an unmerged path's
    /// `diff_unmerge()` pair, taken from its first stage (diff-lib.c:161-170).
    pub(super) fn wt_mode(&self, ce_mode: u32, rela_path: &gix::bstr::BStr) -> u32 {
        self.check_removed(ce_mode, rela_path)
            .map_or(0, |md| self.ce_mode_from_stat(ce_mode, &md))
    }

    /// The ordinary comparison of `ce` (diff-lib.c:234-310), for an entry gix's walk
    /// did not compare. `None` when nothing is queued.
    ///
    /// A removal is `diff_addremove('-')`, which `diff_queue_addremove()` drops for an
    /// ignored gitlink (diff.c:7588-7589). Otherwise `match_stat_with_submodule()`
    /// (diff-lib.c:88-107): `ie_match_stat()` finds a gitlink changed when it is no
    /// directory or `ce_compare_gitlink()` sees its `HEAD` resolve to another commit
    /// (read-cache.c:268-284, :327-333), never under `ignore=all`, and
    /// `is_submodule_modified()` is asked for its dirt unless `ignore=dirty`, when it
    /// is unchanged or `dirty_submodules` is set. The `die()` of the latter over an
    /// unusable `<path>/.git` comes back as the error it is.
    pub(super) fn compare(&self, ce: &gix::index::Entry, rela_path: &gix::bstr::BStr) -> Result<Option<EntryPair>> {
        use gix::index::entry::Flags;
        let ce_mode = ce.mode.bits();
        let is_gitlink = ce_mode == 0o160000;
        // `ce_skip_worktree()`, then `CE_VALID`: `changed = 0` with no submodule asked.
        if ce.flags.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID) {
            return Ok(None);
        }
        let ignore = || super::status::gitlink_ignore(self.repo, self.submodules, rela_path);
        let Some(md) = self.check_removed(ce_mode, rela_path) else {
            if is_gitlink && ignore()? == gix::submodule::config::Ignore::All {
                return Ok(None);
            }
            return Ok(Some(EntryPair {
                src_mode: ce_mode,
                dst_mode: 0,
                src_id: ce.id,
                dst_id: self.null,
                status: b'D',
                dirty_submodule: 0,
                new_commit: None,
            }));
        };
        let mut dirty_submodule = 0;
        let mut new_commit = None;
        let changed = if is_gitlink {
            let head = md
                .is_dir()
                .then(|| super::worktree_filespec::gitlink_head(self.workdir, rela_path))
                .flatten();
            let changed = !md.is_dir() || head.is_some_and(|head| head != ce.id);
            let ignore = ignore()?;
            if md.is_dir() {
                new_commit = Some(head.unwrap_or(ce.id));
            }
            if ignore == gix::submodule::config::Ignore::All {
                false
            } else {
                if ignore != gix::submodule::config::Ignore::Dirty
                    && (!changed || self.dirty_submodules)
                    && md.is_dir()
                {
                    let status = gix::submodule::status::gitlink_status(self.repo, rela_path, ce.id, ignore, false)?;
                    if status.changes.as_ref().is_some_and(|c| !c.is_empty()) {
                        dirty_submodule = super::diff_pairs::DIRTY_SUBMODULE_MODIFIED;
                    }
                }
                changed
            }
        } else {
            matches!(
                self.stat.probe(self.repo, ce, rela_path),
                super::read_tree::Probe::Changed | super::read_tree::Probe::Absent
            )
        };
        if !changed && dirty_submodule == 0 {
            return Ok(None);
        }
        let dst_mode = self.ce_mode_from_stat(ce_mode, &md);
        Ok(Some(EntryPair {
            src_mode: ce_mode,
            dst_mode,
            src_id: ce.id,
            dst_id: if changed { self.null } else { ce.id },
            status: if ce_mode & 0o170000 != dst_mode & 0o170000 { b'T' } else { b'M' },
            dirty_submodule,
            new_commit,
        }))
    }
}

impl<'index> gix::status::plumbing::index_as_worktree_with_renames::VisitEntry<'index>
    for Collector<'_>
{
    type ContentChange = ();
    type SubmoduleStatus = gix::submodule::Status;

    fn visit_entry(
        &mut self,
        entry: gix::status::plumbing::index_as_worktree_with_renames::Entry<
            'index,
            Self::ContentChange,
            Self::SubmoduleStatus,
        >,
    ) {
        use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
        use gix::status::plumbing::index_as_worktree_with_renames::Entry;

        let Entry::Modification {
            entry,
            rela_path,
            status,
            ..
        } = entry
        else {
            // The dirwalk and rename tracking are both disabled below, so no
            // other variant can be produced.
            return;
        };
        let src_mode = entry.mode.bits();
        let path: BString = rela_path.to_owned();

        let delta = match status {
            EntryStatus::Conflict { entries, .. } => {
                // git prints an unmerged marker, then repeats the comparison
                // against whichever stage `diff_unmerged_stage` selects (2 by
                // default). When that stage is absent, only the marker is shown.
                // `wt_mode` is `check_removed()` and `ce_mode_from_stat()` for the
                // path's first stage, before the loop moves `ce` (diff-lib.c:161-170).
                let first_mode = entries.iter().flatten().next().map_or(src_mode, |e| e.mode.bits());
                let wt_mode = self.compare.wt_mode(first_mode, rela_path);

                // `run_diff_files()`: when `combine_merges` is on and both stage #2
                // and stage #3 survive (`num_compare_stages == 2`), the whole path
                // is shown as one combined diff and never enters the ordinary queue.
                if self.combine {
                    if let (Some(s2), Some(s3)) = (entries[1].as_ref(), entries[2].as_ref()) {
                        self.combined.push(CombinedPath {
                            path,
                            parents: [(s2.id, s2.mode.bits()), (s3.id, s3.mode.bits())],
                            wt_mode,
                        });
                        return;
                    }
                }

                self.deltas.push(Delta {
                    src_mode: 0,
                    dst_mode: wt_mode,
                    src_id: self.null,
                    dst_id: self.null,
                    status: b'U',
                    path: path.clone(),
                    disk: path.clone(),
                    unmerged: true,
                    dirty_submodule: 0,
                    new_commit: None,
                    src: None,
                    score: 0,
                    same: false,
                    hashed: [false, false],
                    judged: [false, false],
                });
                if self.unmerged_stage == 0 {
                    return;
                }
                // The stage `diff_unmerged_stage` selects stays in `ce` and falls
                // through to the ordinary comparison (diff-lib.c:213-216); absent, only
                // the marker is shown.
                let stage = u32::from(self.unmerged_stage);
                let Some(ce) = self.index.entry_range(rela_path).and_then(|range| {
                    self.index.entries()[range].iter().find(|e| e.stage_raw() == stage)
                }) else {
                    return;
                };
                let pair = match self.compare.compare(ce, rela_path) {
                    Ok(Some(pair)) => pair,
                    Ok(None) => return,
                    Err(err) => {
                        self.error.get_or_insert(err);
                        return;
                    }
                };
                Delta {
                    src_mode: pair.src_mode,
                    dst_mode: pair.dst_mode,
                    src_id: pair.src_id,
                    dst_id: pair.dst_id,
                    status: pair.status,
                    path: path.clone(),
                    disk: path,
                    unmerged: false,
                    dirty_submodule: pair.dirty_submodule,
                    new_commit: pair.new_commit,
                    src: None,
                    score: 0,
                    same: false,
                    hashed: [false, false],
                    judged: [false, false],
                }
            }
            // gix emits this when the content comparison proved the entry clean even
            // though the cheap check did not settle it, which covers two of git's
            // cases at once. `ie_match_stat()` separates them by *why* it had to look:
            //
            // * the stat data matched and the entry was merely racy — git's
            //   `ce_modified_check_fs()` ran, found the content equal, and reported
            //   nothing. Dropping the entry is right.
            // * the stat data really differs (a bare `touch`) — `ce_match_stat_basic()`
            //   already returned non-zero, git never opened the file, and `diff-files`,
            //   which does not refresh the index, reports `M` with a null worktree id.
            //
            // The new stat is in hand here, so the same comparison decides it.
            EntryStatus::NeedsUpdate(new_stat) => {
                if new_stat.matches(&entry.stat, self.stat_opts) {
                    return;
                }
                Delta {
                    src_mode,
                    dst_mode: src_mode,
                    src_id: entry.id,
                    dst_id: self.null,
                    status: b'M',
                    path: path.clone(),
                    disk: path,
                    unmerged: false,
                    dirty_submodule: 0,
                    new_commit: None,
                    src: None,
                    score: 0,
                    same: false,
                    hashed: [false, false],
                    judged: [false, false],
                }
            }
            // `diff_addremove('+', ce_mode_from_stat(ce, st.st_mode), …)` (diff-lib.c:263-268):
            // the creation carries the worktree file's mode, not the staged one.
            EntryStatus::IntentToAdd => Delta {
                src_mode: 0,
                dst_mode: match self.compare.wt_mode(src_mode, rela_path) {
                    0 => src_mode,
                    m => m,
                },
                src_id: self.null,
                dst_id: self.null,
                status: b'A',
                path: path.clone(),
                disk: path,
                unmerged: false,
                dirty_submodule: 0,
                new_commit: None,
                src: None,
                score: 0,
                same: false,
                hashed: [false, false],
                judged: [false, false],
            },
            // gix reports every non-submodule entry whose path `lstat`s as a directory
            // as a removal; `check_removed()` (diff-lib.c:58) only agrees when that
            // directory is not a repository. When it is one, `check_removed()` returns
            // 0 and `run_diff_files()` gives the pair `ce_mode_from_stat()`'s
            // `S_IFGITLINK` (object.h:140), so the change is a type change to `160000`.
            // The C guards the lookup with `!S_ISGITLINK(ce->ce_mode)`, which is kept
            // here even though gix routes a gitlink entry over a directory to
            // `SubmoduleModification` before this arm can see it.
            EntryStatus::Change(Change::Removed) => {
                let became_gitlink = src_mode != 0o160000
                    && super::worktree_filespec::removed_became_gitlink(self.compare.workdir, rela_path)
                        .is_some();
                Delta {
                    src_mode,
                    dst_mode: if became_gitlink { 0o160000 } else { 0 },
                    src_id: entry.id,
                    dst_id: self.null,
                    status: if became_gitlink { b'T' } else { b'D' },
                    path: path.clone(),
                    disk: path,
                    unmerged: false,
                    dirty_submodule: 0,
                    new_commit: None,
                    src: None,
                    score: 0,
                    same: false,
                    hashed: [false, false],
                    judged: [false, false],
                }
            }
            EntryStatus::Change(Change::Type { worktree_mode }) => Delta {
                src_mode,
                dst_mode: worktree_mode.bits(),
                src_id: entry.id,
                dst_id: self.null,
                status: b'T',
                path: path.clone(),
                disk: path,
                unmerged: false,
                dirty_submodule: 0,
                new_commit: None,
                src: None,
                score: 0,
                same: false,
                hashed: [false, false],
                judged: [false, false],
            },
            EntryStatus::Change(Change::Modification {
                executable_bit_changed,
                ..
            }) => Delta {
                src_mode,
                dst_mode: if executable_bit_changed {
                    toggle_exec(src_mode)
                } else {
                    src_mode
                },
                src_id: entry.id,
                dst_id: self.null,
                status: b'M',
                path: path.clone(),
                disk: path,
                unmerged: false,
                dirty_submodule: 0,
                new_commit: None,
                src: None,
                score: 0,
                same: false,
                hashed: [false, false],
                judged: [false, false],
            },
            EntryStatus::Change(Change::SubmoduleModification(sm)) => {
                // A submodule whose checked-out `HEAD` still matches the index is
                // only "dirty" inside; git leaves the destination id filled in
                // rather than nulling it, since the gitlink itself is unchanged.
                let moved = sm.head_moved();
                Delta {
                    src_mode,
                    dst_mode: src_mode,
                    src_id: entry.id,
                    dst_id: if moved { self.null } else { entry.id },
                    status: b'M',
                    path: path.clone(),
                    disk: path,
                    unmerged: false,
                    // `two->dirty_submodule`: local damage inside the submodule's
                    // worktree, which `--submodule=log`/`=diff` report as `-dirty`
                    // on the affected side of the header.
                    dirty_submodule: if (!moved || self.dirty_submodules)
                        && sm.changes.as_ref().is_some_and(|c| !c.is_empty()) {
                        super::diff_pairs::DIRTY_SUBMODULE_MODIFIED
                    } else {
                        0
                    },
                    new_commit: Some(sm.checked_out_head_id.unwrap_or(entry.id)),
                    src: None,
                    score: 0,
                    same: false,
                    hashed: [false, false],
                    judged: [false, false],
                }
            }
        };
        self.deltas.push(delta);
    }
}

/// `run_diff_files()` stats every entry through `ie_match_stat()`, and a racily clean one is
/// read back by `ce_compare_data()`, whose first attribute lookup dies on a
/// `--attr-source` / `GIT_ATTR_SOURCE` naming no tree-ish — whatever format is asked for.
/// `refresh_index()` and so `require_clean_work_tree()` stat the same way.
///
/// The same read then asks for `core.bigFileThreshold` unless a required filter driver streams the
/// path, so an unparsable value dies there: [`super::read_tree::HashRefusal`].
pub(crate) fn die_on_worktree_hash_refusal_by_stat(
    repo: &gix::Repository,
    index: &gix::index::File,
    patterns: &[BString],
) -> Result<()> {
    let Some(mut refusal) = super::read_tree::HashRefusal::new(repo) else {
        return Ok(());
    };
    let ctx = super::read_tree::StatCtx::new(repo, index)?;
    let mut pathspec = match patterns.is_empty() {
        true => None,
        false => Some(repo.pathspec(
            false,
            patterns,
            false,
            index,
            gix::worktree::stack::state::attributes::Source::IdMapping,
        )?),
    };
    let state: &gix::index::State = index;
    for e in state.entries() {
        let path = e.path(state);
        let included = pathspec.as_mut().map_or(true, |ps| ps.is_included(path, Some(false)));
        if e.stage_raw() == 0 && included && ctx.match_stat_compares_data(e, path) {
            if let Some(message) = refusal.at(repo, path) {
                return Err(crate::fatal::die(message));
            }
        }
    }
    Ok(())
}

/// Run the index↔worktree stat comparison and reduce every entry to [`Delta`]s,
/// diverting combined unmerged paths into a separate list.
fn collect(
    repo: &gix::Repository,
    patterns: Vec<BString>,
    opts: &Opts,
) -> Result<(Vec<Delta>, Vec<CombinedPath>)> {
    let index = repo.index_or_empty()?;
    repo.workdir().ok_or_else(crate::fatal::need_work_tree)?;

    super::diff::racy_content_check_attrs(repo, &index, &patterns)?;

    let submodules = match opts.ignore_submodules {
        Some(ignore) => gix::status::Submodule::Given {
            ignore,
            check_dirty: false,
        },
        // `repo_diff_setup()` (diff.c:5169-5170):
        //
        //     if (!options->flags.ignore_submodule_set)
        //             options->flags.ignore_untracked_in_submodules = 1;
        //
        // so with no `--ignore-submodules` on the command line an untracked file
        // inside a submodule is never damage — `is_submodule_modified()` is asked to
        // skip it (diff-lib.c:102). gix's own default counts untracked content, which
        // would mark a submodule holding nothing but an untracked file as `-dirty` and
        // manufacture a whole gitlink section stock does not print. `git diff` already
        // pins this via [`super::diff::submodule_status`]; `diff-files` is the same
        // index-to-worktree comparison and takes the same default.
        //
        // That default is only the starting point: without `--ignore-submodules`
        // `override_submodule_config` stays clear, so `match_stat_with_submodule()`
        // lets `set_diffopt_flags_from_submodule_config()` apply each gitlink's
        // `submodule.<name>.ignore` over it (diff-lib.c:94-95, submodule.c:180-200).
        None => gix::status::Submodule::PerSubmoduleOr {
            fallback: gix::submodule::config::Ignore::Untracked,
            check_dirty: false,
        },
    };
    let submodule = gix::status::index_worktree::BuiltinSubmoduleStatus::new(
        repo.clone().into_sync(),
        submodules,
    )?;

    let mut collector = Collector {
        stat_opts: repo.stat_options()?,
        index: &index,
        compare: EntryCompare::new(repo, &index, submodules, opts.fmt & F_PATCH != 0)?,
        error: None,
        null: ObjectId::null(repo.object_hash()),
        unmerged_stage: opts.unmerged_stage,
        combine: opts.combine_merges,
        dirty_submodules: opts.fmt & F_PATCH != 0,
        deltas: Vec::new(),
        combined: Vec::new(),
    };
    let mut progress = gix::progress::Discard;
    let should_interrupt = AtomicBool::new(false);
    let comparator: StatOnly = gix::status::plumbing::index_as_worktree::traits::FastEq;

    // `diff_same()` needs the pathspec again once the status walk has consumed it.
    let same_patterns = opts.rename.find_copies_harder.then(|| patterns.clone());
    repo.index_worktree_status(
        &index,
        patterns,
        &mut collector,
        comparator,
        submodule,
        &mut progress,
        &should_interrupt,
        gix::status::index_worktree::Options {
            sorting: Some(
                gix::status::plumbing::index_as_worktree_with_renames::Sorting::ByPathCaseSensitive,
            ),
            // diff-files never reports untracked paths, and rename detection is
            // off by default here, so neither extra pass is worth running.
            dirwalk_options: None,
            rewrites: None,
            thread_limit: None,
            // Quiet: `convert_attrs()`' one check reports, for the racily clean entries the walk
            // hashes ([`super::diff::racy_content_check_attrs`]).
            quiet_attributes: true,
        },
    )?;

    if let Some(err) = collector.error.take() {
        return Err(err);
    }
    if let Some(patterns) = same_patterns {
        queue_same(repo, &index, &patterns, opts, &mut collector.deltas)?;
    }
    Ok((collector.deltas, collector.combined))
}

/// `diff_same()` for every stage-0 entry `run_diff_files()` found unchanged
/// (diff-lib.c:244-248, 276-281), queued only under `--find-copies-harder` so the
/// untouched file can be a copy source. A gitlink is skipped when
/// `is_submodule_ignored()` says so (diff.c:7709-7710), which for this command is
/// `--ignore-submodules=all`.
fn queue_same(
    repo: &gix::Repository,
    index: &gix::index::File,
    patterns: &[BString],
    opts: &Opts,
    deltas: &mut Vec<Delta>,
) -> Result<()> {
    let queued: std::collections::HashSet<BString> = deltas.iter().map(|d| d.disk.clone()).collect();
    let mut pathspec = match patterns.is_empty() {
        true => None,
        false => Some(repo.pathspec(
            false,
            patterns,
            false,
            index,
            gix::worktree::stack::state::attributes::Source::IdMapping,
        )?),
    };
    let skip_gitlinks = opts.ignore_submodules == Some(gix::submodule::config::Ignore::All);
    let state: &gix::index::State = index;
    for e in state.entries() {
        let path = e.path(state);
        let mode = e.mode.bits();
        if e.stage_raw() != 0
            || queued.contains(path)
            || (skip_gitlinks && mode == 0o160000)
            || !pathspec.as_mut().map_or(true, |ps| ps.is_included(path, Some(false)))
        {
            continue;
        }
        deltas.push(Delta {
            src_mode: mode,
            dst_mode: mode,
            src_id: e.id,
            dst_id: e.id,
            status: b'M',
            path: path.to_owned(),
            disk: path.to_owned(),
            unmerged: false,
            dirty_submodule: 0,
            new_commit: None,
            src: None,
            score: 0,
            same: true,
            hashed: [false, false],
            judged: [false, false],
        });
    }
    Ok(())
}

/// Flip the executable bit of a regular-file mode, leaving anything else alone.
fn toggle_exec(mode: u32) -> u32 {
    match mode {
        0o100644 => 0o100755,
        0o100755 => 0o100644,
        other => other,
    }
}

// ---------------------------------------------------------------------------
// blob analysis
// ---------------------------------------------------------------------------

fn kind_of(mode: u32) -> EntryKind {
    match mode {
        0o120000 => EntryKind::Link,
        0o160000 => EntryKind::Commit,
        0o100755 => EntryKind::BlobExecutable,
        _ => EntryKind::Blob,
    }
}

fn mode_str(mode: u32) -> String {
    format!("{mode:06o}")
}

/// `userdiff_find_by_path()` + `xdiff_set_find_func()` for every queued pair.
///
/// `builtin_diff()` asks the pre-image's filespec first and only falls back to the
/// post-image's when that driver carries no pattern (diff.c:3622-3624); a
/// `diff-files` pair names one path on both sides, so the two questions collapse into
/// one lookup. It runs on the repository-relative name (`Delta::disk`), which is what
/// `run_diff()` captures as `attr_path` before `strip_prefix()` shortens the printed
/// one (diff.c:5036-5038).
///
/// A pattern that will not compile is git's
/// `die(_("Invalid regexp to look for hunk header: %s"))`.
fn resolve_drivers(
    lookup: &mut crate::userdiff::Lookup<'_>,
    deltas: &[Delta],
) -> Result<Vec<Option<std::sync::Arc<crate::userdiff::Driver>>>> {
    let mut out = Vec::with_capacity(deltas.len());
    for d in deltas {
        // `attr_path = one->path` in `run_diff()` (diff.c:5014).
        out.push(lookup.for_path(d.src_disk().as_ref()).map_err(crate::fatal::die)?);
    }
    Ok(out)
}

/// `fill_textconv()` (diff.c:7065) for both sides of a pair.
///
/// `get_textconv()` (diff.c:3377) answers NULL for an invalid filespec, so an
/// addition's pre-image and a deletion's post-image are never handed to the program;
/// `fill_textconv()` then returns the empty string for them, which is what
/// `old_valid`/`new_valid` reproduce here.
///
/// `None` means nothing was converted and the raw images stand.
///
/// Not reproduced here: `diff.<driver>.cachetextconv`. `fill_textconv()` consults and
/// fills a `refs/notes/textconv/<driver>` cache for an oid-valid filespec
/// (diff.c:7086-7108); `git diff` runs that cache through [`super::notes::Cache`], but
/// this command re-runs the converter every time. The patch is the same and the notes
/// ref is left unwritten.
fn convert(
    lookup: &mut crate::userdiff::Lookup<'_>,
    program: Option<&str>,
    path: &gix::bstr::BStr,
    old_data: &[u8],
    new_data: &[u8],
    old_valid: bool,
    new_valid: bool,
) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    let Some(pgm) = program else { return Ok(None) };
    let run = |lookup: &mut crate::userdiff::Lookup<'_>, raw: &[u8]| -> Result<Vec<u8>> {
        // `if (!*outbuf) die(_("unable to read files to diff"))` (diff.c:7052-7056).
        match lookup.run_program(pgm, path, raw)? {
            Some(text) => Ok(text),
            None => Err(crate::fatal::die("unable to read files to diff")),
        }
    };
    let one = if old_valid { run(lookup, old_data)? } else { Vec::new() };
    let two = if new_valid { run(lookup, new_data)? } else { Vec::new() };
    Ok(Some((one, two)))
}

/// Diff one delta's staged blob against its worktree file.
fn analyze(
    cache: &mut gix::diff::blob::Platform,
    objects: &gix::OdbHandle,
    d: &Delta,
    opts: &Opts,
    hash_kind: gix::hash::Kind,
    workdir: &Path,
    want_patch: bool,
    // `xecfg.find_func` for this pair, from [`resolve_drivers`].
    funcname: Option<&crate::userdiff::FuncName>,
    // `diff.<driver>.textconv`, already gated on `o->flags.allow_textconv` by the
    // caller. A `diff-files` pair names one path on both sides, so `textconv_one` and
    // `textconv_two` (diff.c:3487-3489) are the same program.
    textconv: Option<&str>,
    // The driver lookup, which owns the filter pipeline `prep_temp_blob()` feeds a
    // converter through.
    lookup: &mut crate::userdiff::Lookup<'_>,
) -> Result<Analysis> {
    let null = hash_kind.null();
    if d.unmerged {
        // `run_diff()` never patches an unmerged pair, so git only ever reads its
        // sides for `--dirstat`'s damage score and for the pickaxe: the worktree
        // file, and the deleted entry `diffcore_rename()` may have given it as its
        // source.
        let mut a = Analysis::unmerged(null);
        if d.new_valid() {
            let full = workdir.join(gix::path::from_bstr(d.disk.as_bstr()));
            a.new_data = std::fs::read(&full).unwrap_or_default();
            a.dst_id = gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, &a.new_data)?;
        }
        if d.old_valid() && !d.src_id.is_null() && d.src_mode & S_IFMT != 0o160000 {
            use gix::prelude::FindExt;
            let mut buf = Vec::new();
            objects.find_blob(&d.src_id, &mut buf)?;
            a.old_data = buf;
            a.src_id = d.src_id;
        }
        return Ok(a);
    }

    // Under `-R` the delta's two sides were already swapped, but the blob to read
    // from the object database is still the staged one and the file to read from
    // the worktree is still the worktree's. `blob_*` names the index side.
    let (blob_id, blob_mode, wt_mode, swapped) = if opts.reverse {
        (d.dst_id, d.dst_mode, d.src_mode, true)
    } else {
        (d.src_id, d.src_mode, d.dst_mode, false)
    };
    let (old_id, old_mode, new_mode) = (blob_id, blob_mode, wt_mode);

    // `p->one->path` and `p->two->path`, which differ for a pair
    // `diffcore_rename()` matched across paths: the index side is read at its own
    // name and the worktree side at its own, each with its own attributes.
    let (blob_path, wt_path) = if swapped {
        (d.disk.as_bstr(), d.src_disk().as_bstr())
    } else {
        (d.src_disk().as_bstr(), d.disk.as_bstr())
    };
    // `attr_path` in `run_diff()` (diff.c:5014) is `one->path`.
    let path = d.src_disk().as_bstr();
    // `builtin_diff()`'s `complete_rewrite` (diff.c:4927): a modification
    // `diffcore_break()` left a score on is shown as a whole-file rewrite, and
    // `builtin_diffstat()` counts it with `count_lines()` (diff.c:4204-4208).
    let rewrite = d.status == b'M' && d.score != 0;
    let old_kind = if old_mode != 0 {
        kind_of(old_mode)
    } else {
        EntryKind::Blob
    };
    let new_kind = if new_mode != 0 {
        kind_of(new_mode)
    } else {
        old_kind
    };

    // A gitlink cannot be read through the blob pipeline. `diff_populate_gitlink()`
    // (diff.c:4470) synthesises a one-line `Subproject commit <oid>` image for it, and
    // the id on that line comes from `diff_fill_oid_info()` (diff.c:4990): the
    // worktree side of a `diff-files` pair carries no id of its own, so git hashes the
    // path with `index_path()`, whose `S_IFDIR` arm is `resolve_gitlink_ref()`. That is
    // why `--raw` still prints all-zero for the post-image while the patch names the
    // submodule's checked-out commit.
    let old_gitlink = old_mode == 0o160000;
    let new_gitlink = new_mode == 0o160000;
    if old_gitlink || new_gitlink {
        let new_commit = if new_gitlink {
            super::worktree_filespec::gitlink_head(workdir, wt_path).unwrap_or(null)
        } else {
            null
        };
        // The blob half of a mixed blob/gitlink pair still goes through the platform so
        // its filters and EOL conversion apply; the gitlink half is handed git's
        // invalid filespec and its synthetic image substituted afterwards. When *no*
        // side is a readable blob — a plain submodule deletion, or the creation half of
        // a type change into a gitlink — the platform is skipped entirely, since it
        // refuses a pair whose two sides are both absent.
        //
        // The platform also refuses `EntryKind::Commit` outright, so an absent side is
        // registered as the blob git's invalid filespec effectively is (mode 0).
        let old_is_blob = !old_gitlink && old_mode != 0;
        let new_is_blob = !new_gitlink && new_mode != 0;
        let prep = if old_is_blob || new_is_blob {
            if old_is_blob {
                cache.set_resource(old_id, old_kind, blob_path, ResourceKind::OldOrSource, objects)?;
            } else {
                set_absent_resource(
                    cache,
                    ResourceKind::OldOrSource,
                    EntryKind::Blob,
                    blob_path,
                    objects,
                    null,
                )?;
            }
            if new_is_blob {
                cache.set_resource(null, new_kind, wt_path, ResourceKind::NewOrDestination, objects)?;
            } else {
                set_absent_resource(
                    cache,
                    ResourceKind::NewOrDestination,
                    EntryKind::Blob,
                    wt_path,
                    objects,
                    null,
                )?;
            }
            Some(cache.prepare_diff()?)
        } else {
            None
        };
        let (blob_old, blob_new, blob_new_id) = match &prep {
            Some(p) => (
                p.old.data.as_slice().unwrap_or_default().to_vec(),
                p.new.data.as_slice().unwrap_or_default().to_vec(),
                p.new.id.to_owned(),
            ),
            None => (Vec::new(), Vec::new(), null),
        };
        let old_img = match (old_gitlink, old_mode) {
            (true, _) => Some(subproject_image(old_id, false)),
            (false, 0) => None,
            (false, _) => Some(blob_old),
        };
        let new_img = match (new_gitlink, new_mode) {
            // `diff_populate_gitlink()` (diff.c:4475) glues `-dirty` on whenever any
            // `dirty_submodule` bit is set. Only the post-image carries it: the
            // pre-image of a `diff-files` pair is the index entry, which cannot be
            // dirty. Under `-R` the sides were swapped before this point, so the
            // marker travels with the side it describes.
            (true, _) => Some(subproject_image(new_commit, d.dirty_submodule != 0)),
            (false, 0) => None,
            (false, _) => Some(blob_new.clone()),
        };
        let wt_id = if new_gitlink {
            new_commit
        } else if new_mode == 0 {
            null
        } else if !blob_new_id.is_null() {
            blob_new_id
        } else {
            gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, &blob_new)?
        };
        let (src_id, dst_id) = if swapped {
            (wt_id, blob_id)
        } else {
            (blob_id, wt_id)
        };
        let (before, after) = if swapped {
            (new_img, old_img)
        } else {
            (old_img, new_img)
        };
        return Ok(analyze_images(
            before,
            after,
            src_id,
            dst_id,
            old_mode != 0 && new_mode != 0 && old_mode != new_mode,
            opts,
            want_patch,
            funcname,
        ));
    }

    // An absent side is git's *invalid filespec*, not a worktree read that happens to
    // come back empty: the name may have been taken by a directory (the read fails) or
    // still be reachable through a symlinked leading path (the read wrongly succeeds).
    // See [`set_absent_resource`].
    // A side whose `is_binary` is settled is not weighed by its size (diff.c:3698-3706).
    let limit = cache.filter.options.large_file_threshold_bytes;
    let (blob_judged, wt_judged) = if swapped { (d.judged[1], d.judged[0]) } else { (d.judged[0], d.judged[1]) };
    cache.filter.options.large_file_threshold_bytes = if blob_judged { 0 } else { limit };
    if old_mode != 0 {
        cache.set_resource(old_id, old_kind, blob_path, ResourceKind::OldOrSource, objects)?;
    } else {
        set_absent_resource(cache, ResourceKind::OldOrSource, old_kind, blob_path, objects, null)?;
    }
    cache.filter.options.large_file_threshold_bytes = if wt_judged { 0 } else { limit };
    if new_mode != 0 {
        // With `new_root` set on the cache, a null id reads from the worktree by path.
        cache.set_resource(null, new_kind, wt_path, ResourceKind::NewOrDestination, objects)?;
    } else {
        set_absent_resource(
            cache,
            ResourceKind::NewOrDestination,
            new_kind,
            wt_path,
            objects,
            null,
        )?;
    }
    cache.filter.options.large_file_threshold_bytes = limit;

    let prep = cache.prepare_diff()?;

    // The hash the patch machinery computes for the worktree file.
    let wt_id: ObjectId = if wt_mode == 0 {
        null
    } else if !prep.new.id.is_null() {
        prep.new.id.to_owned()
    } else if let Some(buf) = prep.new.data.as_slice() {
        gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, buf)?
    } else {
        // Binary worktree content: hash the raw file (filters not applied).
        let full = workdir.join(gix::path::from_bstr(wt_path));
        let bytes = std::fs::read(&full).unwrap_or_default();
        gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, &bytes)?
    };
    // Ids and buffers are handed back in the *delta's* orientation.
    let (src_id, dst_id) = if swapped {
        (wt_id, blob_id)
    } else {
        (blob_id, wt_id)
    };

    let blob_data = prep.old.data.as_slice().unwrap_or_default().to_vec();
    let wt_data = prep.new.data.as_slice().unwrap_or_default().to_vec();
    let (old_data, new_data) = if swapped {
        (wt_data, blob_data)
    } else {
        (blob_data, wt_data)
    };
    let mode_changed = old_mode != 0 && new_mode != 0 && old_mode != new_mode;

    match prep.operation {
        Operation::SourceOrDestinationIsBinary => {
            let size = |d: &gix::diff::blob::platform::resource::Data<'_>| match d {
                gix::diff::blob::platform::resource::Data::Buffer { buf, .. } => buf.len() as u64,
                gix::diff::blob::platform::resource::Data::Binary { size } => *size,
                gix::diff::blob::platform::resource::Data::Missing => 0,
            };
            let (blob_size, wt_size) = (size(&prep.old.data), size(&prep.new.data));
            let binary_sizes = if swapped { (wt_size, blob_size) } else { (blob_size, wt_size) };
            // The blob pipeline hands back only the *size* of content it classified as
            // binary, so `prep.*.data` is empty here. `--binary` needs the real bytes,
            // and so does a `textconv` converter, whose stdout is what `builtin_diff()`
            // diffs in place of the blob (diff.c:3557-3560 lets a converted side through
            // the binary veto).
            // `--text`, `--dirstat` and the pickaxe read them whatever the verdict is.
            let reads = opts.binary || opts.text || opts.fmt & F_DIRSTAT != 0 || opts.pickaxe.is_some();
            let (old_data, new_data) = if reads || textconv.is_some() {
                let staged = if blob_mode == 0 {
                    Vec::new()
                } else {
                    let mut buf = Vec::new();
                    use gix::prelude::FindExt;
                    objects.find_blob(&blob_id, &mut buf)?;
                    buf
                };
                let worktree = if wt_mode == 0 {
                    Vec::new()
                } else {
                    std::fs::read(workdir.join(gix::path::from_bstr(wt_path))).unwrap_or_default()
                };
                if swapped {
                    (worktree, staged)
                } else {
                    (staged, worktree)
                }
            } else {
                (old_data, new_data)
            };
            // A converted side is never binary in `builtin_diff()`'s test, so the pair
            // renders real hunks. The counts stay at zero: `builtin_diffstat()` never
            // calls `fill_textconv()` and prints `Bin <a> -> <b> bytes` for this pair.
            let hunks = match &convert(
                lookup,
                textconv,
                path,
                &old_data,
                &new_data,
                // `DIFF_FILE_VALID()` in the *pair's* orientation. `old_mode`/`new_mode`
                // above name the index and worktree sides, which `-R` has already
                // swapped out of that order, while the two buffers are in the pair's.
                d.old_valid(),
                d.new_valid(),
            )? {
                Some((o, n)) if rewrite => want_patch.then(|| rewrite_body(o, n, opts)),
                Some((o, n)) => internal_diff(o, n, opts, want_patch, funcname).2,
                None if opts.text && rewrite => want_patch.then(|| rewrite_body(&old_data, &new_data, opts)),
                None if opts.text => internal_diff(&old_data, &new_data, opts, want_patch, funcname).2,
                None => None,
            };
            Ok(Analysis {
                src_id,
                dst_id,
                added: 0,
                deleted: 0,
                binary: true,
                binary_sizes,
                hunks,
                old_data,
                new_data,
                changed: old_mode == 0 || new_mode == 0 || mode_changed || src_id != dst_id,
            })
        }
        Operation::ExternalCommand { .. } => Ok(Analysis {
            src_id,
            dst_id,
            added: 0,
            deleted: 0,
            binary: false,
            binary_sizes: (0, 0),
            hunks: None,
            old_data,
            new_data,
            changed: true,
        }),
        Operation::InternalDiff { algorithm: _ } if rewrite => {
            // `emit_rewrite_diff()` (diff.c:1874) over the converted text when a
            // textconv driver applies (diff.c:3925-3927), the raw images otherwise.
            let hunks = match &convert(
                lookup,
                textconv,
                path,
                &old_data,
                &new_data,
                d.old_valid(),
                d.new_valid(),
            )? {
                Some((o, n)) => rewrite_body(o, n, opts),
                None => rewrite_body(&old_data, &new_data, opts),
            };
            Ok(Analysis {
                src_id,
                dst_id,
                added: super::diff_pairs::count_lines(&new_data),
                deleted: super::diff_pairs::count_lines(&old_data),
                binary: false,
                binary_sizes: (0, 0),
                hunks: want_patch.then_some(hunks),
                old_data,
                new_data,
                // `emit_rewrite_diff()`'s caller sets `o->found_changes = 1`.
                changed: true,
            })
        }
        Operation::InternalDiff { algorithm: _ } => {
            let (added, deleted, hunks) =
                internal_diff(&old_data, &new_data, opts, want_patch, funcname);
            // `builtin_diff()` hands `xdl_diff()` the converter's stdout; every other
            // reader of this analysis — the stat family, `--check`, the pickaxe,
            // `--dirstat` — keeps the raw images, so only the body is replaced.
            let hunks = match &convert(
                lookup,
                textconv,
                path,
                &old_data,
                &new_data,
                // `DIFF_FILE_VALID()` in the *pair's* orientation. `old_mode`/`new_mode`
                // above name the index and worktree sides, which `-R` has already
                // swapped out of that order, while the two buffers are in the pair's.
                d.old_valid(),
                d.new_valid(),
            )? {
                Some((o, n)) => internal_diff(o, n, opts, want_patch, funcname).2,
                None => hunks,
            };
            Ok(Analysis {
                src_id,
                dst_id,
                added,
                deleted,
                binary: false,
                binary_sizes: (0, 0),
                hunks,
                old_data,
                new_data,
                changed: added != 0 || deleted != 0 || mode_changed,
            })
        }
    }
}

/// `emit_rewrite_diff()`'s body (diff.c:1939-1960): one hunk spanning both whole
/// images. The markers are git's canonical `-`/`+`; [`render_patch`] maps them onto
/// `--output-indicator-*` with every other hunk's.
fn rewrite_body(old_data: &[u8], new_data: &[u8], opts: &Opts) -> Vec<u8> {
    super::diff_pairs::emit_rewrite_body(old_data, new_data, opts.irreversible_delete, b'-', b'+')
}

/// `xdl_diff()` over two in-core images, with every knob the command line set: the
/// whitespace normalisation, `--ignore-blank-lines`/`-I<re>`, the algorithm,
/// `--indent-heuristic`, `-U<n>` and `--inter-hunk-context=<n>`.
///
/// Shared by the blob-platform path and by [`analyze_images`], which feeds it the
/// synthetic images git builds for a pair the platform cannot read.
fn internal_diff(
    old_data: &[u8],
    new_data: &[u8],
    opts: &Opts,
    want_patch: bool,
    // `xecfg.find_func`: the pair's driver funcname pattern as [`resolve_funcnames`]
    // picked it, or `None` for xdiff's `def_ff` heuristic.
    funcname: Option<&crate::userdiff::FuncName>,
) -> (u32, u32, Option<Vec<u8>>) {
    let before: Vec<&[u8]> = byte_lines(old_data);
    let after: Vec<&[u8]> = byte_lines(new_data);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize(l, opts.ws)));
    input.update_after(after.iter().map(|l| normalize(l, opts.ws)));

    // The algorithm is whatever the command line asked for, defaulting to
    // Myers — gix's `algorithm` here is the repository's `diff.algorithm`,
    // which `cmd_diff_files()` never reads (see [`Opts::algorithm`]).
    // `xdl_change_compact()` scores `xdf->recs[i]->ptr`, the *original*
    // record, so the indents come from `before`/`after` rather than the
    // normalized interner.
    let diff = super::diff_pairs::compute_compacted(
        opts.algorithm.unwrap_or(Algorithm::Myers),
        &input,
        &before,
        &after,
        opts.indent_heuristic,
    );
    // `xdl_mark_ignorable_lines()` (`--ignore-blank-lines`) and
    // `xdl_mark_ignorable_regex()` (`-I<re>`): a change group whose every
    // removed and added line is ignorable is marked so, which keeps it out of
    // the counts and stops `xdl_get_hunk()` from opening a hunk for it.
    // `xdl_diff()` runs the blank-line pass first and the regex pass second,
    // and the regex pass opens with `if (xch->ignore) continue;` under the
    // comment "Do not override --ignore-blank-lines" — so the two predicates
    // are an OR, not a precedence.
    let changes: Vec<super::diff_pairs::Change> = diff
        .hunks()
        .map(|h| {
            let all = |pred: &dyn Fn(&[u8]) -> bool| {
                h.before.clone().all(|i| pred(before[i as usize]))
                    && h.after.clone().all(|i| pred(after[i as usize]))
            };
            let ignore = (opts.ignore_blank_lines
                && all(&|l| is_blank_record(l, opts.ws)))
                || (!opts.ignore_lines.is_empty()
                    && all(&|l| matches_any(&opts.ignore_lines, l)));
            super::diff_pairs::Change {
                i1: h.before.start as usize,
                chg1: h.before.len(),
                i2: h.after.start as usize,
                chg2: h.after.len(),
                ignore,
            }
        })
        .collect();
    // The `xdl_emit_diff` port `git diff`, `diff-pairs` and `--no-index`
    // already share, so `--inter-hunk-context=<n>` merges hunks the same way
    // in every one of them instead of each writer inventing its own geometry.
    //
    // Its `add`/`del` are the counts too, exactly as in `diff-pairs`: git's
    // `diffstat_consume()` counts the lines `xdl_emit_diff()` printed, and a
    // group `xdl_mark_ignorable_*` marked is still *printed* when a
    // neighbouring live group opened a hunk over it. Summing the live change
    // groups instead reported `1 1` where stock counts `2 1` for a blank-line
    // insertion three lines above a real one under `--ignore-blank-lines`.
    let (added, deleted, buf) = super::diff_pairs::emit_unified(
        &before,
        &after,
        &changes,
        &super::diff_pairs::EmitGeometry {
            ctx: opts.ctx as usize,
            inter_hunk_ctx: opts.inter_hunk_ctx,
            func_context: want_patch && opts.func_context,
            // `xdiff_set_find_func(&xecfg, pe->pattern, pe->cflags)` (diff.c:3629-3630):
            // the pair's driver pattern when it has one, and xdiff's `def_ff` when it
            // does not.
            funcname,
        },
    );
    let hunks = (want_patch && (added != 0 || deleted != 0)).then_some(buf);
    (added, deleted, hunks)
}

/// The whole-pair analysis of two images that never went through the blob platform:
/// the gitlink pairs `builtin_diff()` (diff.c:3870) renders from
/// `diff_populate_gitlink()`, and the mixed blob/gitlink pair `builtin_diffstat()`
/// (diff.c:3900) is handed whole. `None` is git's invalid filespec — the side does not
/// exist at all.
fn analyze_images(
    old_data: Option<Vec<u8>>,
    new_data: Option<Vec<u8>>,
    src_id: ObjectId,
    dst_id: ObjectId,
    mode_changed: bool,
    opts: &Opts,
    want_patch: bool,
    funcname: Option<&crate::userdiff::FuncName>,
) -> Analysis {
    let old_data = old_data.unwrap_or_default();
    let new_data = new_data.unwrap_or_default();
    let (added, deleted, hunks) = internal_diff(&old_data, &new_data, opts, want_patch, funcname);
    Analysis {
        src_id,
        dst_id,
        added,
        deleted,
        binary: false,
        binary_sizes: (0, 0),
        hunks,
        old_data,
        new_data,
        changed: added != 0 || deleted != 0 || mode_changed,
    }
}

/// `xdl_blankline()` (`xdiff/xutils.c`): with no whitespace flag in force a record is
/// blank only when it is the bare terminator; with one, when every byte is space.
///
/// The same two lines as [`super::diff_pairs`]' `is_blank_rec` and [`super::diff`]'s
/// `is_blank_record`, neither of which is reachable from here.
fn is_blank_record(line: &[u8], ws: Whitespace) -> bool {
    if ws == Whitespace::Keep {
        return line.len() <= 1;
    }
    line.iter().all(u8::is_ascii_whitespace)
}

/// Split `data` into lines the way `imara_diff::sources::byte_lines` does: the
/// terminator stays attached, and a final line without one is still a line.
fn byte_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let len = rest.find_byte(b'\n').map_or(rest.len(), |i| i + 1);
        let (line, tail) = rest.split_at(len);
        out.push(line);
        rest = tail;
    }
    out
}

/// The form of a line used for *comparison* only; the original bytes are always
/// what gets printed.
fn normalize(line: &[u8], ws: Whitespace) -> Vec<u8> {
    let is_space = |b: u8| matches!(b, b' ' | b'\t' | b'\x0b' | b'\x0c' | b'\r' | b'\n');
    match ws {
        Whitespace::Keep => line.to_vec(),
        Whitespace::IgnoreAll => line.iter().copied().filter(|b| !is_space(*b)).collect(),
        Whitespace::IgnoreAtEol => {
            let end = line.iter().rposition(|b| !is_space(*b)).map_or(0, |i| i + 1);
            line[..end].to_vec()
        }
        Whitespace::IgnoreCrAtEol => {
            let body = strip_terminator(line);
            let end = body.len() - usize::from(body.last() == Some(&b'\r'));
            body[..end].to_vec()
        }
        Whitespace::IgnoreChange => {
            let end = line.iter().rposition(|b| !is_space(*b)).map_or(0, |i| i + 1);
            let mut out = Vec::with_capacity(end);
            let mut in_space = false;
            for &b in &line[..end] {
                if is_space(b) {
                    in_space = true;
                    continue;
                }
                if in_space {
                    out.push(b' ');
                    in_space = false;
                }
                out.push(b);
            }
            out
        }
    }
}

// ---------------------------------------------------------------------------
// raw / name output
// ---------------------------------------------------------------------------

/// Render the raw, name-only or name-status listing into git's exact bytes.
fn render_raw(repo: &gix::Repository, deltas: &[Delta], opts: &Opts) -> Vec<u8> {
    let hexsz = repo.object_hash().len_in_hex();
    let len = abbrev_len(repo, deltas, opts, hexsz);

    // Field separator (between status and path) and record terminator.
    let (sep, term): (u8, u8) = if opts.nul { (0, 0) } else { (b'\t', b'\n') };

    let name = |out: &mut Vec<u8>, path: &BString| match opts.nul {
        true => out.extend_from_slice(path.as_ref()),
        false => out.extend_from_slice(&quoted_name(path)),
    };
    let mut out = Vec::new();
    for d in deltas {
        out.extend_from_slice(&opts.line_prefix);
        // `flush_one_pair()` (diff.c:6713-6729): `--name-only` prints `p->two->path`.
        if opts.format == Format::NameOnly {
            name(&mut out, &d.path);
            out.push(term);
            continue;
        }
        // `diff_flush_raw()` (diff.c:6448-6492).
        if opts.format == Format::Raw {
            out.extend_from_slice(
                format!(
                    ":{:06o} {:06o} {} {} ",
                    d.src_mode,
                    d.dst_mode,
                    hex(repo, &d.src_id, len),
                    hex(repo, &d.dst_id, len),
                )
                .as_bytes(),
            );
        }
        out.push(d.status);
        if d.score != 0 {
            out.extend_from_slice(
                format!("{:03}", diffcore_rename::similarity_index(d.score)).as_bytes(),
            );
        }
        out.push(sep);
        if d.renamed() {
            name(&mut out, d.src_path());
            out.push(sep);
            name(&mut out, &d.path);
        } else {
            // `name_a = p->one->mode ? p->one->path : p->two->path`, which is how an
            // unmerged pair that took a source prints that source's name.
            name(&mut out, if d.src_mode != 0 { d.src_path() } else { &d.path });
        }
        out.push(term);
    }
    out
}

/// The object id column, full or truncated to `len` hex characters, then run
/// through `diff_aligned_abbrev()`'s dot padding (diff.c:6430-6464) — which
/// `GIT_PRINT_SHA1_ELLIPSIS=yes` turns on and which reaches nothing but this
/// column.
fn hex(repo: &gix::Repository, id: &ObjectId, len: Option<usize>) -> String {
    match len {
        None => id.to_hex().to_string(),
        // `diff_abbrev_oid()` (diff.c:4842-4845) goes through
        // `repo_find_unique_abbrev()`, so `--abbrev=<n>` is a floor: a prefix another
        // object in this database shares is widened until it is unique. The dots
        // `GIT_PRINT_SHA1_ELLIPSIS=yes` appends then shrink by one per extra
        // character, so the column keeps its width either way.
        Some(n) => crate::abbrev::aligned_abbrev(repo, id, n),
    }
}

/// Resolve `--abbrev` into a concrete hex length, or `None` for full ids.
///
/// An explicit `--abbrev=<n>` is clamped to git's `[4, hash-length]` range. A bare
/// `--abbrev` follows `core.abbrev`; when that is unset (or the non-numeric `auto`)
/// the length is taken from gitoxide's unique-prefix computation for the first real
/// source id, falling back to git's minimum default of 7 when there is none.
fn abbrev_len(
    repo: &gix::Repository,
    deltas: &[Delta],
    opts: &Opts,
    hexsz: usize,
) -> Option<usize> {
    let n = match opts.abbrev? {
        Some(n) => n,
        None => repo
            .config_snapshot()
            .integer("core.abbrev")
            .and_then(|v| usize::try_from(v).ok())
            .or_else(|| {
                deltas
                    .iter()
                    .find(|d| !d.src_id.is_null())
                    .map(|d| d.src_id.attach(repo).shorten_or_id().hex_len())
            })
            .unwrap_or(7),
    };
    Some(n.clamp(4, hexsz))
}

// ---------------------------------------------------------------------------
// diffstat (--numstat / --stat / --shortstat)
// ---------------------------------------------------------------------------

/// One `struct diffstat_file`.
struct StatFile {
    path: BString,
    /// `from_name`: `p->one->path` when it differs from `p->two->path`, which is
    /// what makes the row `is_renamed` (diff.c:2919-2927).
    from_name: Option<BString>,
    /// The name as printed, quoted and possibly annotated by `--compact-summary`.
    print_name: Vec<u8>,
    added: u32,
    deleted: u32,
    binary: bool,
    is_unmerged: bool,
}

/// `compute_diffstat()`, including `builtin_diffstat()`'s rule that a plain `M`
/// entry with no added, no deleted and an unchanged mode is dropped outright.
fn compute_diffstat(deltas: &[Delta], analyses: &[Analysis], opts: &Opts) -> Vec<StatFile> {
    let mut out = Vec::new();
    for (d, an) in deltas.iter().zip(analyses) {
        if d.unmerged {
            // `run_diffstat()` hands an unmerged pair to `builtin_diffstat()` before
            // `strip_prefix()` runs (diff.c:5071-5075): the row is `p->one->path` in
            // full under `--relative`, and `get_compact_summary()` finds no status or
            // mode change on its two empty filespecs.
            out.push(StatFile {
                path: d.src_disk().clone(),
                from_name: None,
                print_name: quoted_name(d.src_disk()),
                added: 0,
                deleted: 0,
                binary: false,
                is_unmerged: true,
            });
            continue;
        }
        let may_differ = !d.ids_known_equal();
        let (added, deleted) = if !may_differ && (an.binary || d.score == 0) {
            // Nothing is counted for two ids known to be equal, a dirty submodule's say
            // (diff.c:4188-4211).
            (0, 0)
        } else if an.binary {
            // Binary counts are byte sizes, not lines.
            (an.binary_sizes.1 as u32, an.binary_sizes.0 as u32)
        } else {
            (an.added, an.deleted)
        };
        // `builtin_diffstat()` (diff.c:4229-4250) drops an empty modification only on
        // its xdiff branch: not for a binary pair, not for a `complete_rewrite`, and
        // not when both ids are known and equal (`may_differ` is clear).
        if d.status == b'M'
            && d.score == 0
            && may_differ
            && added == 0
            && deleted == 0
            && d.src_mode == d.dst_mode
            && !an.binary
        {
            continue;
        }
        out.push(StatFile {
            path: d.path.clone(),
            from_name: d.src.as_ref().map(|s| s.path.clone()),
            print_name: stat_print_name(d, an, opts),
            added,
            deleted,
            binary: an.binary,
            is_unmerged: false,
        });
    }
    out
}

/// `fill_print_name()` plus `get_compact_summary()`.
fn stat_print_name(d: &Delta, _an: &Analysis, opts: &Opts) -> Vec<u8> {
    // `fill_print_name()` (diff.c:2730): a renamed row is the `pprint_rename()`d pair.
    let renamed = d.src.is_some();
    let mut name = match renamed {
        true => super::diff_pairs::pprint_rename(d.src_path(), &d.path),
        false => quoted_name(&d.path),
    };
    if !opts.compact_summary {
        return name;
    }
    // `get_compact_summary()` (diff.c:4134-4159) tests creation and deletion only
    // for a row that is not renamed.
    let comment: Option<&str> = if !renamed && d.status == b'A' {
        Some(match d.dst_mode {
            0o120000 => "new +l",
            0o100755 => "new +x",
            _ => "new",
        })
    } else if !renamed && d.status == b'D' {
        Some("gone")
    } else if d.src_mode == 0o120000 && d.dst_mode != 0o120000 {
        Some("mode -l")
    } else if d.src_mode != 0o120000 && d.dst_mode == 0o120000 {
        Some("mode +l")
    } else if d.src_mode == 0o100644 && d.dst_mode == 0o100755 {
        Some("mode +x")
    } else if d.src_mode == 0o100755 && d.dst_mode == 0o100644 {
        Some("mode -x")
    } else {
        None
    };
    if let Some(c) = comment {
        name.extend_from_slice(b" (");
        name.extend_from_slice(c.as_bytes());
        name.push(b')');
    }
    name
}

/// `show_numstat()`.
fn render_numstat(out: &mut Vec<u8>, files: &[StatFile], opts: &Opts) {
    for f in files {
        if f.binary {
            out.extend_from_slice(b"-\t-\t");
        } else {
            out.extend_from_slice(format!("{}\t{}\t", f.added, f.deleted).as_bytes());
        }
        if opts.nul {
            // `show_numstat()` (diff.c:3266-3274): under `-z` a renamed row is three
            // NUL-terminated fields, an empty one, the source, then the destination,
            // written raw rather than `pprint_rename()`d.
            if let Some(from) = &f.from_name {
                out.push(0);
                out.extend_from_slice(from.as_ref());
                out.push(0);
            }
            out.extend_from_slice(f.path.as_ref());
            out.push(0);
        } else {
            match &f.from_name {
                Some(from) => out.extend_from_slice(&super::diff_pairs::pprint_rename(from, &f.path)),
                None => out.extend_from_slice(&quoted_name(&f.path)),
            }
            out.push(b'\n');
        }
    }
}

/// The rows [`super::diffstat::show_stats`] renders. `--numstat` keeps the local
/// rows because it prints the raw path, which `fill_print_name()` does not carry.
fn stat_rows(files: &[StatFile]) -> Vec<diffstat::StatFile> {
    files
        .iter()
        .map(|f| diffstat::StatFile {
            print_name: f.print_name.clone(),
            added: u64::from(f.added),
            deleted: u64::from(f.deleted),
            binary: f.binary,
            is_unmerged: f.is_unmerged,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// --dirstat
// ---------------------------------------------------------------------------

/// `show_dirstat()`: damage per path, either one unit per file or the byte-level
/// score `diffcore_count_changes()` produces. Each pair is named by its full path:
/// `show_dirstat()` never calls `strip_prefix()`, whatever `--relative` says.
fn dirstat_damage(deltas: &[Delta], analyses: &[Analysis], opts: &Opts) -> Vec<(BString, u64)> {
    let mut out = Vec::new();
    for (d, an) in deltas.iter().zip(analyses) {
        // Both ids known and equal means the content cannot have changed.
        if d.old_valid() && d.new_valid() && d.ids_known_equal() {
            out.push((d.disk.clone(), 0));
            continue;
        }
        if opts.dirstat.by_file {
            out.push((d.disk.clone(), 1));
            continue;
        }
        let damage = if d.old_valid() && d.new_valid() {
            let (copied, added) = count_changes(&an.old_data, &an.new_data, an.binary);
            (an.old_data.len() as u64).saturating_sub(copied) + added
        } else if d.old_valid() {
            an.old_data.len() as u64
        } else if d.new_valid() {
            an.new_data.len() as u64
        } else {
            continue;
        };
        out.push((d.disk.clone(), if damage == 0 { 1 } else { damage }));
    }
    out
}

/// `conclude_dirstat()` + `gather_dirstat()`.
///
/// Shared with `diff-index`, whose `--dirstat` renders through this same walk.
pub(crate) fn render_dirstat(out: &mut Vec<u8>, mut files: Vec<(BString, u64)>, ds: &DirStat) {
    let changed: u64 = files.iter().map(|(_, d)| *d).sum();
    if changed == 0 {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut idx = 0usize;
    gather_dirstat(out, &files, &mut idx, changed, b"", 0, ds);
}

fn gather_dirstat(
    out: &mut Vec<u8>,
    files: &[(BString, u64)],
    idx: &mut usize,
    changed: u64,
    base: &[u8],
    baselen: usize,
    ds: &DirStat,
) -> u64 {
    let mut sum_changes: u64 = 0;
    let mut sources: u32 = 0;

    while *idx < files.len() {
        let name = files[*idx].0.as_slice();
        if name.len() < baselen {
            break;
        }
        if name[..baselen] != base[..baselen] {
            break;
        }
        let slash = name[baselen..].iter().position(|b| *b == b'/');
        let changes = match slash {
            Some(off) => {
                let newbaselen = baselen + off + 1;
                let newbase = name[..newbaselen].to_vec();
                sources += 1;
                gather_dirstat(out, files, idx, changed, &newbase, newbaselen, ds)
            }
            None => {
                let c = files[*idx].1;
                *idx += 1;
                sources += 2;
                c
            }
        };
        sum_changes += changes;
    }

    // Neither the top level nor a directory whose changes all came from one
    // subdirectory is reported.
    if baselen != 0 && sources != 1 && sum_changes != 0 {
        let permille = sum_changes * 1000 / changed;
        if permille >= u64::from(ds.permille) {
            out.extend_from_slice(
                format!("{:4}.{}% ", permille / 10, permille % 10).as_bytes(),
            );
            out.extend_from_slice(&base[..baselen]);
            out.push(b'\n');
            if !ds.cumulative {
                return 0;
            }
        }
    }
    sum_changes
}

/// `diffcore_count_changes()` from diffcore-delta.c: chunk both buffers on LF or
/// 64 bytes, hash each chunk, and compare the per-hash byte totals.
fn count_changes(src: &[u8], dst: &[u8], binary: bool) -> (u64, u64) {
    count_changes_sides(src, !binary, dst, !binary)
}

/// `diffcore_count_changes()` with the two `hash_chars()` calls given their own
/// `is_text` flags, which is how git derives them: `diff_filespec_is_binary()` is
/// asked about each filespec separately. `diff-index` needs that split because it
/// classifies the two sides independently.
pub(crate) fn count_changes_sides(src: &[u8], src_text: bool, dst: &[u8], dst_text: bool) -> (u64, u64) {
    let s = hash_chars(src, src_text);
    let d = hash_chars(dst, dst_text);

    let mut sc: u64 = 0;
    let mut la: u64 = 0;
    // Both maps iterate in hash order, which is the state git's `QSORT` leaves
    // its spanhash tables in before this merge walk.
    let dv: Vec<(u32, u64)> = d.into_iter().collect();
    let mut di = 0usize;

    for (shash, scnt) in s.iter() {
        while di < dv.len() && dv[di].0 < *shash {
            la += dv[di].1;
            di += 1;
        }
        let mut dcnt = 0u64;
        if di < dv.len() && dv[di].0 == *shash {
            dcnt = dv[di].1;
            di += 1;
        }
        if *scnt < dcnt {
            la += dcnt - *scnt;
            sc += *scnt;
        } else {
            sc += dcnt;
        }
    }
    while di < dv.len() {
        la += dv[di].1;
        di += 1;
    }
    (sc, la)
}

const HASHBASE: u32 = 107927;

/// `hash_chars()`: the per-chunk rolling hash, aggregated by hash value.
fn hash_chars(buf: &[u8], is_text: bool) -> BTreeMap<u32, u64> {
    let mut map: BTreeMap<u32, u64> = BTreeMap::new();
    let mut n: u32 = 0;
    let mut accum1: u32 = 0;
    let mut accum2: u32 = 0;
    let mut i = 0usize;
    while i < buf.len() {
        let c = buf[i];
        i += 1;
        // Ignore CR in a CRLF sequence if the content is text.
        if is_text && c == b'\r' && i < buf.len() && buf[i] == b'\n' {
            continue;
        }
        let old_1 = accum1;
        accum1 = (accum1 << 7) ^ (accum2 >> 25);
        accum2 = (accum2 << 7) ^ (old_1 >> 25);
        accum1 = accum1.wrapping_add(u32::from(c));
        n += 1;
        if n < 64 && c != b'\n' {
            continue;
        }
        // C computes this in `unsigned int`, so the multiply and add wrap at 2^32.
        let hashval = accum1.wrapping_add(accum2.wrapping_mul(0x61)) % HASHBASE;
        *map.entry(hashval).or_insert(0) += u64::from(n);
        n = 0;
        accum1 = 0;
        accum2 = 0;
    }
    if n > 0 {
        // C computes this in `unsigned int`, so the multiply and add wrap at 2^32.
        let hashval = accum1.wrapping_add(accum2.wrapping_mul(0x61)) % HASHBASE;
        *map.entry(hashval).or_insert(0) += u64::from(n);
    }
    map
}

// ---------------------------------------------------------------------------
// --summary
// ---------------------------------------------------------------------------

/// `is_summary_empty()`.
fn summary_is_empty(deltas: &[Delta]) -> bool {
    for d in deltas {
        match d.status {
            b'A' | b'D' | b'C' | b'R' => return false,
            _ => {
                // A pair `diffcore_break()` scored prints a ` rewrite ` line.
                if d.score != 0 {
                    return false;
                }
                if d.src_mode != 0 && d.dst_mode != 0 && d.src_mode != d.dst_mode {
                    return false;
                }
            }
        }
    }
    true
}

/// `diff_summary()` (diff.c:6782-6810), which never calls `strip_prefix()`: under
/// `--relative` its names are still the full paths.
fn render_summary(out: &mut Vec<u8>, d: &Delta) {
    match d.status {
        b'D' => summary_mode_name(out, "delete", d.src_mode, d.src_disk()),
        b'A' => summary_mode_name(out, "create", d.dst_mode, &d.disk),
        // `show_rename_copy()` (diff.c:6766-6780): the `pprint_rename()`d pair, the
        // similarity, then a mode change without a name of its own.
        st @ (b'R' | b'C') => {
            out.extend_from_slice(if st == b'C' { b" copy " } else { b" rename " });
            out.extend_from_slice(&super::diff_pairs::pprint_rename(d.src_disk(), &d.disk));
            out.extend_from_slice(
                format!(" ({}%)\n", diffcore_rename::similarity_index(d.score)).as_bytes(),
            );
            show_mode_change(out, d, false);
        }
        _ => {
            // Every other letter, `U` included: a score announces a rewrite of
            // `p->two->path`, and then `show_mode_change(opt, p, !p->score)`.
            if d.score != 0 {
                out.extend_from_slice(b" rewrite ");
                out.extend_from_slice(&quoted_name(&d.disk));
                out.extend_from_slice(
                    format!(" ({}%)\n", diffcore_rename::similarity_index(d.score)).as_bytes(),
                );
            }
            show_mode_change(out, d, d.score == 0);
        }
    }
}

/// `show_mode_change()` (diff.c:6748-6764), naming `p->two->path` when asked to.
fn show_mode_change(out: &mut Vec<u8>, d: &Delta, show_name: bool) {
    if d.src_mode == 0 || d.dst_mode == 0 || d.src_mode == d.dst_mode {
        return;
    }
    out.extend_from_slice(
        format!(" mode change {} => {}", mode_str(d.src_mode), mode_str(d.dst_mode)).as_bytes(),
    );
    if show_name {
        out.push(b' ');
        out.extend_from_slice(&quoted_name(&d.disk));
    }
    out.push(b'\n');
}

/// `show_file_mode_name()`.
fn summary_mode_name(out: &mut Vec<u8>, verb: &str, mode: u32, path: &BString) {
    if mode != 0 {
        out.extend_from_slice(format!(" {verb} mode {} ", mode_str(mode)).as_bytes());
    } else {
        out.extend_from_slice(format!(" {verb} ").as_bytes());
    }
    out.extend_from_slice(&quoted_name(path));
    out.push(b'\n');
}

// ---------------------------------------------------------------------------
// --check
// ---------------------------------------------------------------------------

/// `builtin_checkdiff()` (diff.c:4281) driving `checkdiff_consume()` (diff.c:3555),
/// under `core.whitespace`. Returns `o->flags.check_failed`, which is
/// `diff_result_code()`'s bit 1.
///
/// The diff it walks is its own, as stock's is: a private `xecfg.ctxlen = 1`,
/// `xpp.flags = 0` run (diff.c:4296-4307), so neither `-U<n>`, the whitespace-ignoring
/// options, `-I`, the algorithm nor the indent heuristic changes which lines it checks.
/// One pair as `--check` needs to see it, so the walk below can serve every command
/// that has a pair list and a hunk stream rather than being tied to one module's types.
pub(crate) struct CheckPair<'a> {
    /// Skipped entirely when false: an unmerged record, a deletion, or a binary pair.
    pub(crate) checkable: bool,
    pub(crate) path: &'a BString,
    pub(crate) old_data: &'a [u8],
    pub(crate) new_data: &'a [u8],
    /// `whitespace_rule(istate, attr_path)` (diff.c:4276).
    pub(crate) ws_rule: u32,
    /// `ll_merge_marker_size(istate, attr_path)` (diff.c:4277).
    pub(crate) marker_size: usize,
    /// The post-image is a symlink, whose missing final newline is no error
    /// (diff.c:4279-4281).
    pub(crate) new_is_link: bool,
}

pub(crate) fn render_check(
    out: &mut Vec<u8>,
    pairs: &[CheckPair<'_>],
    colors: &diff_color::DiffColors,
) -> bool {
    let mut failed = false;
    let set = colors.get(diff_color::DiffSlot::New);
    let ws_color = colors.get(diff_color::DiffSlot::Whitespace);
    let reset = colors.reset();
    for pair in pairs {
        if !pair.checkable {
            continue;
        }
        let mut ws_rule = pair.ws_rule;
        if pair.new_is_link {
            ws_rule &= !diff_color::WS_INCOMPLETE_LINE;
        }
        let name = quoted_name(pair.path);
        let new_lines = byte_lines(pair.new_data);
        // Only the added lines are checked: `--check` reports what the change
        // *introduces*, so the preimage is deliberately not examined.
        // `builtin_checkdiff()`'s own xdiff run: `xpp.flags = 0` is plain Myers with
        // no whitespace folding and no indent heuristic (diff.c:4296-4307).
        let old_lines = byte_lines(pair.old_data);
        let mut input: InternedInput<Vec<u8>> = InternedInput::default();
        input.update_before(old_lines.iter().map(|l| l.to_vec()));
        input.update_after(new_lines.iter().map(|l| l.to_vec()));
        let diff = super::diff_pairs::compute_compacted(Algorithm::Myers, &input, &old_lines, &new_lines, false);
        for hunk in diff.hunks() {
            for i in hunk.after.clone() {
                let i = i as usize;
                // `checkdiff_consume()` counts the post-image line it is on.
                let lineno = i + 1;
                // `xdl_emit_diffrec()` ends an incomplete record with a newline of
                // its own before the `\ No newline at end of file` line, so the
                // added line `ws_check()` sees always carries one.
                let mut raw = new_lines[i].to_vec();
                let incomplete = raw.last() != Some(&b'\n');
                if incomplete {
                    raw.push(b'\n');
                }
                if is_conflict_marker_sized(&raw, pair.marker_size) {
                    failed = true;
                    out.extend_from_slice(&name);
                    out.extend_from_slice(format!(":{lineno}: leftover conflict marker\n").as_bytes());
                }
                let bad = ws_check(&raw, ws_rule);
                if bad != 0 {
                    failed = true;
                    out.extend_from_slice(&name);
                    out.extend_from_slice(
                        format!(":{lineno}: {}.\n", whitespace_error_string(bad)).as_bytes(),
                    );
                    // `emit_line(o, set, reset, line, 1)` prints the marker, then
                    // `ws_check_emit()` repaints the body around its offending runs.
                    out.extend_from_slice(set.as_bytes());
                    out.push(b'+');
                    out.extend_from_slice(reset.as_bytes());
                    diff_color::ws_check_emit(out, &raw, ws_rule, set, reset, ws_color);
                }
                // The `\ No newline at end of file` record that follows an added
                // line is the incomplete-line error (diff.c:3576-3586).
                if incomplete && ws_rule & diff_color::WS_INCOMPLETE_LINE != 0 {
                    failed = true;
                    out.extend_from_slice(&name);
                    out.extend_from_slice(
                        format!(":{lineno}: {}.\n", whitespace_error_string(diff_color::WS_INCOMPLETE_LINE))
                            .as_bytes(),
                    );
                }
            }
        }
        if ws_rule & diff_color::WS_BLANK_AT_EOF != 0 {
            if let Some(at) = check_blank_at_eof(pair.old_data, &new_lines) {
                failed = true;
                out.extend_from_slice(&name);
                out.extend_from_slice(
                    format!(":{at}: {}.\n", whitespace_error_string(diff_color::WS_BLANK_AT_EOF))
                        .as_bytes(),
                );
            }
        }
    }
    failed
}

/// `ll_merge_marker_size()`'s default when no `conflict-marker-size` attribute
/// applies (`DEFAULT_CONFLICT_MARKER_SIZE`, merge-ll.h).
pub(crate) const DEFAULT_CONFLICT_MARKER_SIZE: usize = 7;

/// `is_conflict_marker_line()` (merge-ll.c:472-501), which 2.56 moved out of
/// diff.c so `add --resolved` could share it: `marker_size` repeats of one of
/// `=`, `>`, `<`, `|` followed by a whitespace byte — and for `<` and `>`, the
/// two that carry a label, that byte must be a space:
///
/// ```c
/// if (((firstchar == '<') || (firstchar == '>')) &&
///     line[marker_size] != ' ')
///         return 0;
///
/// if (!isspace((unsigned char)line[marker_size]))
///         return 0;
/// ```
///
/// The caller passes the line *with* its terminator, which is what can satisfy
/// the trailing-space test for `=` and `|`.
pub(crate) fn is_conflict_marker_sized(line: &[u8], marker_size: usize) -> bool {
    if line.len() < marker_size + 1 {
        return false;
    }
    let first = line[0];
    if !matches!(first, b'=' | b'>' | b'<' | b'|') {
        return false;
    }
    if line[1..marker_size].iter().any(|b| *b != first) {
        return false;
    }
    if matches!(first, b'<' | b'>') && line[marker_size] != b' ' {
        return false;
    }
    diff_color::is_c_space(line[marker_size])
}

/// `ws_check()` (ws.c:267) — `ws_check_emit_1()` run with no output stream, so it
/// only accumulates the `WS_*` bits the line violates under `ws_rule`. The caller
/// passes the line body *including* its terminator, exactly as `checkdiff_consume()`
/// hands `line + 1` to it.
pub(crate) fn ws_check(line: &[u8], ws_rule: u32) -> u32 {
    use diff_color::{
        is_c_space, ws_tab_width, WS_BLANK_AT_EOL, WS_CR_AT_EOL, WS_INCOMPLETE_LINE,
        WS_INDENT_WITH_NON_TAB, WS_SPACE_BEFORE_TAB, WS_TAB_IN_INDENT,
    };
    let mut result = 0u32;
    let mut len = line.len();
    let mut trailing_newline = false;

    // The logic is simpler with the trailing newline (and, under `cr-at-eol`, the
    // carriage return before it) temporarily out of the way.
    if len > 0 && line[len - 1] == b'\n' {
        trailing_newline = true;
        len -= 1;
    }
    if (ws_rule & WS_CR_AT_EOL) != 0 && len > 0 && line[len - 1] == b'\r' {
        len -= 1;
    }

    let mut trailing_whitespace: Option<usize> = None;
    if (ws_rule & WS_BLANK_AT_EOL) != 0 {
        for i in (0..len).rev() {
            if is_c_space(line[i]) {
                trailing_whitespace = Some(i);
                result |= WS_BLANK_AT_EOL;
            } else {
                break;
            }
        }
    }
    let trailing_whitespace = trailing_whitespace.unwrap_or(len);

    if !trailing_newline && (ws_rule & WS_INCOMPLETE_LINE) != 0 {
        result |= WS_INCOMPLETE_LINE;
    }

    // The indent: everything up to the first byte that is neither space nor tab.
    // git's chain is an `else if`, so `space-before-tab` masks `tab-in-indent` on a
    // tab that both rules would flag.
    let mut written = 0usize;
    let mut i = 0usize;
    while i < trailing_whitespace {
        if line[i] == b' ' {
            i += 1;
            continue;
        }
        if line[i] != b'\t' {
            break;
        }
        if (ws_rule & WS_SPACE_BEFORE_TAB) != 0 && written < i {
            result |= WS_SPACE_BEFORE_TAB;
        } else if (ws_rule & WS_TAB_IN_INDENT) != 0 {
            result |= WS_TAB_IN_INDENT;
        }
        written = i + 1;
        i += 1;
    }

    if (ws_rule & WS_INDENT_WITH_NON_TAB) != 0 && i - written >= ws_tab_width(ws_rule) {
        result |= WS_INDENT_WITH_NON_TAB;
    }
    result
}

/// `whitespace_error_string()` (ws.c:114): the comma-joined wording, in git's own
/// order, with `trailing-space` collapsing its two constituent bits into one phrase.
pub(crate) fn whitespace_error_string(ws: u32) -> String {
    use diff_color::{
        WS_BLANK_AT_EOF, WS_BLANK_AT_EOL, WS_INCOMPLETE_LINE, WS_INDENT_WITH_NON_TAB,
        WS_SPACE_BEFORE_TAB, WS_TAB_IN_INDENT, WS_TRAILING_SPACE,
    };
    let mut err = String::new();
    if ws & WS_TRAILING_SPACE == WS_TRAILING_SPACE {
        err.push_str("trailing whitespace");
    } else {
        if ws & WS_BLANK_AT_EOL != 0 {
            err.push_str("trailing whitespace");
        }
        if ws & WS_BLANK_AT_EOF != 0 {
            if !err.is_empty() {
                err.push_str(", ");
            }
            err.push_str("new blank line at EOF");
        }
    }
    for (bit, text) in [
        (WS_SPACE_BEFORE_TAB, "space before tab in indent"),
        (WS_INDENT_WITH_NON_TAB, "indent with spaces"),
        (WS_TAB_IN_INDENT, "tab in indent"),
        (WS_INCOMPLETE_LINE, "no newline at the end of file"),
    ] {
        if ws & bit != 0 {
            if !err.is_empty() {
                err.push_str(", ");
            }
            err.push_str(text);
        }
    }
    err
}

/// `check_blank_at_eof()`: the 1-based line of the first newly-added blank line
/// in the trailing run of blank lines, or `None`.
fn check_blank_at_eof(old: &[u8], new_lines: &[&[u8]]) -> Option<usize> {
    let old_lines = byte_lines(old);
    if new_lines.len() <= old_lines.len() {
        return None;
    }
    let trailing = |lines: &[&[u8]]| {
        lines
            .iter()
            .rev()
            .take_while(|l| {
                strip_terminator(l)
                    .iter()
                    .all(|b| matches!(*b, b' ' | b'\t'))
            })
            .count()
    };
    let l1 = trailing(&old_lines);
    let l2 = trailing(new_lines);
    if l2 <= l1 {
        return None;
    }
    Some(new_lines.len() - l2 + 1)
}

// ---------------------------------------------------------------------------
// patch output
// ---------------------------------------------------------------------------

/// Render one delta as a `git diff` file section into `out`.
///
/// `hlen` is the `index` line's hex width: `fill_metainfo()` abbreviates with
/// `o->flags.full_index ? the_hash_algo->hexsz : DEFAULT_ABBREV`, and `DEFAULT_ABBREV`
/// is what `core.abbrev` sets — not a hardcoded 7.
fn render_patch(
    out: &mut Vec<u8>,
    d: &Delta,
    an: &Analysis,
    opts: &Opts,
    hlen: usize,
    zlib_level: i32,
) {
    // `run_diff()` (diff.c:5021-5025) names an unmerged pair by its stripped
    // `one->path`, which is a source `diffcore_rename()` gave it when it has one.
    if d.unmerged {
        out.extend_from_slice(b"* Unmerged path ");
        out.extend_from_slice(d.src_path().as_ref());
        out.push(b'\n');
        return;
    }

    // `-R` swaps the two prefixes, leaving the paths themselves alone.
    let (pa, pb): (&str, &str) = if opts.reverse {
        (&opts.dst_prefix, &opts.src_prefix)
    } else {
        (&opts.src_prefix, &opts.dst_prefix)
    };

    // `fill_metainfo()` widens the `index` line to full object names under `--binary`,
    // but only for a pair that really is binary; text pairs keep the abbreviation.
    let hlen = if opts.binary && an.binary {
        an.src_id.kind().len_in_hex()
    } else {
        hlen
    };

    let old_hash = if d.old_valid() {
        an.src_id.to_hex_with_len(hlen).to_string()
    } else {
        "0".repeat(hlen)
    };
    let new_hash = if d.new_valid() {
        an.dst_id.to_hex_with_len(hlen).to_string()
    } else {
        "0".repeat(hlen)
    };
    let content_differs = old_hash != new_hash;

    // `builtin_diff()` only emits the header once it has something to attach to
    // it. A stat-dirty file whose bytes and mode are unchanged produces nothing,
    // which is why `git diff-files -p` is silent on a freshly copied worktree.
    //
    // A creation, a deletion, a mode change and a binary pair set
    // `must_show_header`; a plain modification hands the header to
    // `ecbdata.header`, which `fn_out_consume()` only flushes when the first hunk
    // line arrives. So differing object ids alone are *not* enough — a text pair
    // whose every change group `--ignore-blank-lines` or `-I<re>` marked ignorable
    // emits nothing at all, header included. `an.changed` is what carries that:
    // the internal diff clears it when no non-ignored group survived.
    let must_show = !d.old_valid()
        || !d.new_valid()
        || d.src_mode != d.dst_mode
        || an.binary
        || an.hunks.is_some()
        // `fill_metainfo()` (diff.c:4875-4912) hands a rename, a copy and a scored
        // modification a header of their own, so an exact `R100` with no hunks
        // still shows.
        || d.renamed()
        || d.score != 0
        || (an.changed && content_differs);
    if !must_show {
        return;
    }
    let src_path = d.src_path();

    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&quote_two(pa, src_path, pb, &d.path));
    out.push(b'\n');

    // File-creation / deletion / mode-change lines.
    match (d.old_valid(), d.new_valid()) {
        (false, true) => {
            out.extend_from_slice(b"new file mode ");
            out.extend_from_slice(mode_str(d.dst_mode).as_bytes());
            out.push(b'\n');
        }
        (true, false) => {
            out.extend_from_slice(b"deleted file mode ");
            out.extend_from_slice(mode_str(d.src_mode).as_bytes());
            out.push(b'\n');
        }
        (true, true) if d.src_mode != d.dst_mode => {
            out.extend_from_slice(b"old mode ");
            out.extend_from_slice(mode_str(d.src_mode).as_bytes());
            out.extend_from_slice(b"\nnew mode ");
            out.extend_from_slice(mode_str(d.dst_mode).as_bytes());
            out.push(b'\n');
        }
        _ => {}
    }

    // `fill_metainfo()`'s `xfrm_msg`, which `builtin_diff()` appends after the mode
    // lines (diff.c:3913-3915): the similarity block first, then the index line.
    match d.status {
        st @ (b'R' | b'C') => {
            let verb = if st == b'C' { "copy" } else { "rename" };
            out.extend_from_slice(
                format!(
                    "similarity index {}%\n{verb} from ",
                    diffcore_rename::similarity_index(d.score)
                )
                .as_bytes(),
            );
            out.extend_from_slice(&quoted_name(src_path));
            out.extend_from_slice(format!("\n{verb} to ").as_bytes());
            out.extend_from_slice(&quoted_name(&d.path));
            out.push(b'\n');
        }
        b'M' if d.score != 0 => {
            out.extend_from_slice(
                format!("dissimilarity index {}%\n", diffcore_rename::similarity_index(d.score))
                    .as_bytes(),
            );
        }
        _ => {}
    }

    // The `index <old>..<new>[ <mode>]` line only appears when content differs.
    if content_differs {
        out.extend_from_slice(b"index ");
        out.extend_from_slice(old_hash.as_bytes());
        out.extend_from_slice(b"..");
        out.extend_from_slice(new_hash.as_bytes());
        // Trailing mode only for an unchanged-mode modification.
        if d.old_valid() && d.new_valid() && d.src_mode == d.dst_mode {
            out.push(b' ');
            out.extend_from_slice(mode_str(d.dst_mode).as_bytes());
        }
        out.push(b'\n');
    }

    // `-D`: a deletion is shown by its header alone, with no recoverable preimage.
    if opts.irreversible_delete && !d.new_valid() {
        return;
    }

    let old_label = if d.old_valid() {
        quote_one(pa, src_path)
    } else {
        b"/dev/null".to_vec()
    };
    let new_label = if d.new_valid() {
        quote_one(pb, &d.path)
    } else {
        b"/dev/null".to_vec()
    };

    // A pair whose driver converted both sides is not binary as far as
    // `builtin_diff()` is concerned (diff.c:3557-3560), even though
    // `diff_filespec_is_binary()` still says so — which is why the stat family keeps
    // calling it `Bin` while the patch shows hunks. [`analyze`] records that by
    // handing back a hunk body beside `binary: true`.
    if an.binary && an.hunks.is_none() {
        // diff.c:3949-3976: identical images, by id when `--binary` is off and both
        // sides are regular files, by bytes otherwise, show the header alone. Only a
        // pair `diffcore_rename()` matched exactly reaches this with a header.
        let same = if !opts.binary && d.src_mode & S_IFMT == 0o100000 && d.dst_mode & S_IFMT == 0o100000 {
            an.src_id == an.dst_id
        } else {
            // A side over `core.bigFileThreshold` has a size and no data here.
            an.binary_sizes.0 == an.binary_sizes.1 && an.old_data == an.new_data
        };
        if same {
            return;
        }
        if opts.binary {
            // `emit_binary_diff()`: the payload replaces the whole `Binary files …`
            // line, and there is no `---`/`+++` pair in front of it.
            super::binary_patch::emit(out, &an.old_data, &an.new_data, zlib_level);
        } else {
            out.extend_from_slice(b"Binary files ");
            out.extend_from_slice(&old_label);
            out.extend_from_slice(b" and ");
            out.extend_from_slice(&new_label);
            out.extend_from_slice(b" differ\n");
        }
    } else if let Some(hunks) = &an.hunks {
        if d.status == b'M' && d.score != 0 {
            // `emit_rewrite_diff()` (diff.c:1891-1905) swaps the prefixes for `-R` only
            // under `diff.mnemonicPrefix`, which `git_diff_basic_config()` never reads.
            emit_file_line(out, b"--- ", &quote_one(&opts.src_prefix, src_path));
            emit_file_line(out, b"+++ ", &quote_one(&opts.dst_prefix, &d.path));
        } else {
            emit_file_line(out, b"--- ", &old_label);
            emit_file_line(out, b"+++ ", &new_label);
        }
        for line in byte_lines(hunks) {
            let mut line = line.to_vec();
            match line.first().copied() {
                Some(b' ') => line[0] = opts.ind_ctx,
                Some(b'-') => line[0] = opts.ind_old,
                Some(b'+') => line[0] = opts.ind_new,
                _ => {}
            }
            out.extend_from_slice(&line);
        }
    }
}

/// `DIFF_SYMBOL_FILEPAIR_{MINUS,PLUS}`: a name containing a space gets a trailing
/// tab so the header stays unambiguously parseable.
fn emit_file_line(out: &mut Vec<u8>, lead: &[u8], label: &[u8]) {
    out.extend_from_slice(lead);
    out.extend_from_slice(label);
    if label.contains(&b' ') {
        out.push(b'\t');
    }
    out.push(b'\n');
}

// ---------------------------------------------------------------------------
// combined diff (combine-diff.c)
//
// A faithful port of `combine_diff()`, `make_hunks()`/`give_context()`,
// `dump_sline()` and `show_combined_header()`/`show_raw_diff()`. It is driven only
// for an unmerged path that kept both stage #2 and stage #3, which is the sole way
// `git diff-files` reaches `show_combined_diff()`.
// ---------------------------------------------------------------------------

/// `struct lline`: a line lost from one or more parents relative to the result.
#[derive(Clone, Default)]
struct Lline {
    line: Vec<u8>,
    /// Bit `p` on = parent `p` had this line.
    parent_map: u64,
}

/// `struct sline`: one line surviving in the merge result, plus the lines lost
/// from the parents that hang in front of it.
#[derive(Default)]
struct Sline {
    /// Accumulated, coalesced lost lines (across parents processed so far).
    lost: Vec<Lline>,
    /// Lost lines from the parent currently being diffed, before coalescing.
    plost: Vec<Lline>,
    /// Offset and length of this line's bytes inside the result buffer; `len`
    /// excludes the trailing newline, exactly like `sline[lno].len` in git.
    bol: usize,
    len: usize,
    /// Bit `p` on = parent `p` differs here (a `+` for that column). Bit
    /// `num_parent` is the "interesting" mark; bit `num_parent+1` is `no_pre_delete`.
    flag: u64,
    /// First line number in each parent, per `combine_diff()`'s accounting.
    p_lno: Vec<u64>,
}

/// `append_lost()`: strip a trailing newline and record the line as lost from the
/// parent named by `mask`.
fn append_lost(sline: &mut Sline, line: &[u8], mask: u64) {
    let line = if line.last() == Some(&b'\n') {
        &line[..line.len() - 1]
    } else {
        line
    };
    sline.plost.push(Lline {
        line: line.to_vec(),
        parent_map: mask,
    });
}

/// `buffer_is_binary()`: a NUL byte within the first 8000 bytes.
fn buffer_is_binary(buf: &[u8]) -> bool {
    let n = buf.len().min(8000);
    buf[..n].contains(&0)
}

/// `combine_diff()` for one parent: diff its blob against the result with zero
/// context, recording `+` marks on result lines and `-` (lost) lines, then assign
/// the per-parent line numbers.
fn combine_diff_parent(
    parent: &[u8],
    result: &[u8],
    sline: &mut [Sline],
    cnt: usize,
    n: usize,
    ws: Whitespace,
    indent_heuristic: bool,
) {
    let before = byte_lines(parent);
    let after = byte_lines(result);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize(l, ws)));
    input.update_after(after.iter().map(|l| normalize(l, ws)));
    // git's combined diff runs xdiff with `xpp.flags = opt->xdl_opts`; Myers is
    // git's default algorithm. `xdl_change_compact()` measures the original records.
    let diff = super::diff_pairs::compute_compacted(
        Algorithm::Myers,
        &input,
        &before,
        &after,
        indent_heuristic,
    );
    let nmask = 1u64 << n;

    // With zero context every hunk is one raw change group. git hangs all of a
    // hunk's `-` lines on `sline[nb]` where `nb` is the result line the additions
    // begin at (`after.start`), and marks each `+` line's result position.
    for hunk in diff.hunks() {
        let bucket = hunk.after.start as usize;
        for bi in hunk.before.clone() {
            append_lost(&mut sline[bucket], before[bi as usize], nmask);
        }
        for aj in hunk.after.clone() {
            sline[aj as usize].flag |= nmask;
        }
    }

    // Assign this parent's line numbers, coalescing its lost lines into the
    // accumulated set as it goes.
    let mut p_lno = 1u64;
    for (lno, s) in sline.iter_mut().enumerate().take(cnt + 1) {
        s.p_lno[n] = p_lno;
        if !s.plost.is_empty() {
            let plost = std::mem::take(&mut s.plost);
            let base = std::mem::take(&mut s.lost);
            s.lost = coalesce_lines(base, plost, n, ws);
        }
        for ll in &s.lost {
            if ll.parent_map & nmask != 0 {
                p_lno += 1;
            }
        }
        if lno < cnt && s.flag & nmask == 0 {
            p_lno += 1;
        }
    }
    sline[cnt + 1].p_lno[n] = p_lno;
}

/// `reuse_combine_diff()`: parent `i` equals parent `j`, so copy `j`'s marks.
fn reuse_combine_diff(sline: &mut [Sline], cnt: usize, i: usize, j: usize) {
    let imask = 1u64 << i;
    let jmask = 1u64 << j;
    for s in sline.iter_mut().take(cnt + 1) {
        s.p_lno[i] = s.p_lno[j];
        for ll in &mut s.lost {
            if ll.parent_map & jmask != 0 {
                ll.parent_map |= imask;
            }
        }
        if s.flag & jmask != 0 {
            s.flag |= imask;
        }
    }
    sline[cnt + 1].p_lno[i] = sline[cnt + 1].p_lno[j];
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Coalesce {
    Match,
    Base,
    New,
}

/// `coalesce_lines()`: merge a parent's lost lines into the accumulated set by
/// LCS, so a line lost from several parents is shown once with all their columns.
fn coalesce_lines(base: Vec<Lline>, newlines: Vec<Lline>, parent: usize, ws: Whitespace) -> Vec<Lline> {
    if newlines.is_empty() {
        return base;
    }
    if base.is_empty() {
        return newlines;
    }
    let m = base.len();
    let k = newlines.len();
    let mut lcs = vec![vec![0i32; k + 1]; m + 1];
    let mut dir = vec![vec![Coalesce::Base; k + 1]; m + 1];
    for cell in dir[0][1..=k].iter_mut() {
        *cell = Coalesce::New;
    }
    for i in 1..=m {
        for j in 1..=k {
            if lines_equal(&base[i - 1].line, &newlines[j - 1].line, ws) {
                lcs[i][j] = lcs[i - 1][j - 1] + 1;
                dir[i][j] = Coalesce::Match;
            } else if lcs[i][j - 1] >= lcs[i - 1][j] {
                lcs[i][j] = lcs[i][j - 1];
                dir[i][j] = Coalesce::New;
            } else {
                lcs[i][j] = lcs[i - 1][j];
                dir[i][j] = Coalesce::Base;
            }
        }
    }
    let mut out: Vec<Lline> = Vec::with_capacity(m + k);
    let (mut i, mut j) = (m, k);
    while i != 0 || j != 0 {
        match dir[i][j] {
            Coalesce::Match => {
                let mut l = base[i - 1].clone();
                l.parent_map |= 1u64 << parent;
                out.push(l);
                i -= 1;
                j -= 1;
            }
            Coalesce::New => {
                out.push(newlines[j - 1].clone());
                j -= 1;
            }
            Coalesce::Base => {
                out.push(base[i - 1].clone());
                i -= 1;
            }
        }
    }
    out.reverse();
    out
}

/// `match_string_spaces()` reduced to what the whitespace flags require here.
fn lines_equal(a: &[u8], b: &[u8], ws: Whitespace) -> bool {
    normalize(a, ws) == normalize(b, ws)
}

/// `interesting()`.
fn sline_interesting(sl: &Sline, all_mask: u64) -> bool {
    sl.flag & all_mask != 0 || !sl.lost.is_empty()
}

/// `adjust_hunk_tail()`.
fn adjust_hunk_tail(sline: &[Sline], all_mask: u64, hunk_begin: usize, i: usize) -> usize {
    if hunk_begin < i && sline[i - 1].flag & all_mask == 0 {
        i - 1
    } else {
        i
    }
}

/// `find_next()`.
fn find_next(sline: &[Sline], mark: u64, mut i: usize, cnt: usize, look_for_uninteresting: bool) -> usize {
    while i <= cnt {
        let marked = sline[i].flag & mark != 0;
        if look_for_uninteresting == !marked {
            return i;
        }
        i += 1;
    }
    i
}

/// `give_context()`.
fn give_context(sline: &mut [Sline], cnt: usize, num_parent: usize, context: usize) -> bool {
    let all_mask = (1u64 << num_parent) - 1;
    let mark = 1u64 << num_parent;
    let no_pre_delete = 2u64 << num_parent;

    let mut i = find_next(sline, mark, 0, cnt, false);
    if cnt < i {
        return false;
    }

    while i <= cnt {
        let mut j = i.saturating_sub(context);
        while j < i {
            if sline[j].flag & mark == 0 {
                sline[j].flag |= no_pre_delete;
            }
            sline[j].flag |= mark;
            j += 1;
        }

        loop {
            // Where does the next uninteresting line start?
            let mut j = find_next(sline, mark, i, cnt, true);
            if cnt < j {
                return true;
            }
            let k = find_next(sline, mark, j, cnt, false);
            j = adjust_hunk_tail(sline, all_mask, i, j);

            if k < j + context {
                while j < k {
                    sline[j].flag |= mark;
                    j += 1;
                }
                i = k;
                continue;
            }

            i = k;
            let kk = if j + context < cnt + 1 { j + context } else { cnt + 1 };
            while j < kk {
                sline[j].flag |= mark;
                j += 1;
            }
            break;
        }
    }
    true
}

/// `make_hunks()`: mark interesting lines, thin single-parent hunks under `dense`,
/// and expand context.
fn make_hunks(sline: &mut [Sline], cnt: usize, num_parent: usize, dense: bool, context: usize) -> bool {
    let all_mask = (1u64 << num_parent) - 1;
    let mark = 1u64 << num_parent;

    for s in sline.iter_mut().take(cnt + 1) {
        if sline_interesting(s, all_mask) {
            s.flag |= mark;
        } else {
            s.flag &= !mark;
        }
    }
    if !dense {
        return give_context(sline, cnt, num_parent, context);
    }

    let mut i = 0usize;
    while i <= cnt {
        while i <= cnt && sline[i].flag & mark == 0 {
            i += 1;
        }
        if cnt < i {
            break;
        }
        let hunk_begin = i;
        let mut j = i + 1;
        while j <= cnt {
            if sline[j].flag & mark == 0 {
                let mut la = adjust_hunk_tail(sline, all_mask, hunk_begin, j);
                la = if la + context < cnt + 1 { la + context } else { cnt + 1 };
                let mut contin = false;
                while la > 0 && j < la {
                    la -= 1;
                    if sline[la].flag & mark != 0 {
                        contin = true;
                        break;
                    }
                }
                if !contin {
                    break;
                }
                j = la;
            }
            j += 1;
        }
        let hunk_end = j;

        // Is the hunk really interesting? Only when the set of parents the result
        // differs from is not the same on every line.
        let mut same_diff = 0u64;
        let mut has_interesting = false;
        let mut jj = i;
        while jj < hunk_end && !has_interesting {
            let this_diff = sline[jj].flag & all_mask;
            if this_diff != 0 {
                if same_diff == 0 {
                    same_diff = this_diff;
                } else if same_diff != this_diff {
                    has_interesting = true;
                    break;
                }
            }
            for ll in &sline[jj].lost {
                if has_interesting {
                    break;
                }
                let this_diff = ll.parent_map;
                if same_diff == 0 {
                    same_diff = this_diff;
                } else if same_diff != this_diff {
                    has_interesting = true;
                }
            }
            jj += 1;
        }

        if !has_interesting && same_diff != all_mask {
            for s in &mut sline[hunk_begin..hunk_end] {
                s.flag &= !mark;
            }
        }
        i = hunk_end;
    }

    give_context(sline, cnt, num_parent, context)
}

/// `show_parent_lno()`: the ` -<l0>,<len>` field for one parent in the hunk header.
fn show_parent_lno(out: &mut Vec<u8>, sline: &[Sline], l0: usize, l1: usize, n: usize, null_context: u64) {
    let a = sline[l0].p_lno[n];
    let b = sline[l1].p_lno[n];
    out.extend_from_slice(format!(" -{},{}", a, b - a - null_context).as_bytes());
}

/// The bytes of result line `sl`, without its terminator.
fn sline_text<'a>(sl: &Sline, result: &'a [u8]) -> &'a [u8] {
    &result[sl.bol..sl.bol + sl.len]
}

/// `dump_sline()`: render every combined hunk. `ind_*` carry the
/// `--output-indicator-*` overrides that the two-way writer also honors.
#[allow(clippy::too_many_arguments)]
fn dump_sline(
    out: &mut Vec<u8>,
    sline: &[Sline],
    cnt: usize,
    num_parent: usize,
    result: &[u8],
    result_deleted: bool,
    context: usize,
    line_prefix: &[u8],
) {
    let mark = 1u64 << num_parent;
    let no_pre_delete = 2u64 << num_parent;
    if result_deleted {
        return;
    }

    let mut lno = 0usize;
    loop {
        let mut hunk_comment: Option<usize> = None;
        while lno <= cnt && sline[lno].flag & mark == 0 {
            if super::diff::is_hunk_comment_line(sline_text(&sline[lno], result)) {
                hunk_comment = Some(lno);
            }
            lno += 1;
        }
        if cnt < lno {
            break;
        }
        let mut hunk_end = lno + 1;
        while hunk_end <= cnt {
            if sline[hunk_end].flag & mark == 0 {
                break;
            }
            hunk_end += 1;
        }
        let mut rlines = (hunk_end - lno) as u64;
        if cnt < hunk_end {
            rlines -= 1; // pointing at the last delete hunk
        }

        let mut null_context = 0u64;
        if context == 0 {
            for s in &sline[lno..hunk_end] {
                if s.flag & (mark - 1) == 0 {
                    null_context += 1;
                }
            }
            rlines -= null_context;
        }

        out.extend_from_slice(line_prefix);
        for _ in 0..=num_parent {
            out.push(b'@');
        }
        for i in 0..num_parent {
            show_parent_lno(out, sline, lno, hunk_end, i, null_context);
        }
        out.extend_from_slice(format!(" +{},{} ", lno + 1, rlines).as_bytes());
        for _ in 0..=num_parent {
            out.push(b'@');
        }

        // `printf("%s%s %s%s", c_reset, c_context, c_reset, c_func)` ahead of the
        // comment (combine-diff.c:825-827); [`super::diff::colorize_combined`] paints it.
        let comment = hunk_comment.map_or(&[][..], |hc| super::diff::combined_hunk_comment(sline_text(&sline[hc], result)));
        if !comment.is_empty() {
            out.push(b' ');
            out.extend_from_slice(comment);
        }
        out.push(b'\n');

        while lno < hunk_end {
            let sl = &sline[lno];
            lno += 1;
            let lost: &[Lline] = if sl.flag & no_pre_delete != 0 {
                &[]
            } else {
                &sl.lost
            };
            for ll in lost {
                out.extend_from_slice(line_prefix);
                for j in 0..num_parent {
                    out.push(if ll.parent_map & (1u64 << j) != 0 { b'-' } else { b' ' });
                }
                out.extend_from_slice(&ll.line);
                out.push(b'\n');
            }
            if cnt < lno {
                break;
            }
            out.extend_from_slice(line_prefix);
            if sl.flag & (mark - 1) == 0 {
                // Present in every parent: a context line only there to hang the
                // lost lines. Under --unified=0 it must not be printed at all.
                if context == 0 {
                    continue;
                }
            }
            let mut p_mask = 1u64;
            for _ in 0..num_parent {
                out.push(if p_mask & sl.flag != 0 { b'+' } else { b' ' });
                p_mask <<= 1;
            }
            out.extend_from_slice(&result[sl.bol..sl.bol + sl.len]);
            out.push(b'\n');
        }
    }
}

/// `repo_find_unique_abbrev()` for a combined header id (combine-diff.c:944-953):
/// the shortest unique prefix, but at least `min` characters, and exactly `min`
/// zeros for the null id. A gitlink's commit, which this object database does not
/// hold, stays at `min` (object-name.c:889-935).
fn header_hex(repo: &gix::Repository, id: &ObjectId, min: Option<usize>) -> String {
    let Some(min) = min else {
        return id.to_hex().to_string(); // --full-index
    };
    if id.is_null() {
        return "0".repeat(min);
    }
    crate::abbrev::unique_abbrev(repo, id, min)
}

/// The combined header's abbreviation floor: `--full-index` → full, otherwise
/// `core.abbrev` (git's `DEFAULT_ABBREV`), defaulting to 7 when unset.
fn header_abbrev(repo: &gix::Repository, opts: &Opts) -> Option<usize> {
    if opts.full_index {
        return None;
    }
    let n = repo
        .config_snapshot()
        .integer("core.abbrev")
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(7);
    Some(n.clamp(4, repo.object_hash().len_in_hex()))
}

/// `show_combined_header()` for a working-tree combined diff (`show_file_header`
/// is always set for diff-files).
fn show_combined_header(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    c: &CombinedPath,
    // `elem->mode` once `show_patch_diff()` has read the result (combine-diff.c:
    // 1041-1117): the file's own `lstat()` mode, `0` for a deleted result.
    result_mode: u32,
    opts: &Opts,
    line_prefix: &[u8],
    show_file_header: bool,
) {
    let dense = opts.dense_combined;
    let a_prefix = opts.src_prefix.as_str();
    let b_prefix = opts.dst_prefix.as_str();
    let abbrev = header_abbrev(repo, opts);

    out.extend_from_slice(line_prefix);
    out.extend_from_slice(if dense { b"diff --cc " } else { b"diff --combined " });
    out.extend_from_slice(&quoted_name(&c.path));
    out.push(b'\n');

    out.extend_from_slice(line_prefix);
    out.extend_from_slice(b"index ");
    for (i, (id, _)) in c.parents.iter().enumerate() {
        if i != 0 {
            out.push(b',');
        }
        out.extend_from_slice(header_hex(repo, id, abbrev).as_bytes());
    }
    out.extend_from_slice(b"..");
    out.extend_from_slice(header_hex(repo, &repo.object_hash().null(), abbrev).as_bytes());
    out.push(b'\n');

    let mode_differs = c.parents.iter().any(|(_, m)| *m != result_mode);
    let deleted = result_mode == 0;
    // diff-files always records DIFF_STATUS_MODIFIED for both parents, so the
    // "added if nobody had it" branch never fires here.
    if mode_differs {
        // `printf("%s%sdeleted file ", line_prefix, c_meta)` and then a bare
        // `printf("mode ")` (combine-diff.c:968-971): only a deletion's mode line
        // carries the line prefix.
        if deleted {
            out.extend_from_slice(line_prefix);
            out.extend_from_slice(b"deleted file ");
        }
        out.extend_from_slice(b"mode ");
        for (i, (_, m)) in c.parents.iter().enumerate() {
            if i != 0 {
                out.push(b',');
            }
            out.extend_from_slice(format!("{m:06o}").as_bytes());
        }
        if result_mode != 0 {
            out.extend_from_slice(format!("..{result_mode:06o}").as_bytes());
        }
        out.push(b'\n');
    }

    if !show_file_header {
        return;
    }

    // `dump_quoted_path()`: the `--- `/`+++ ` head sits outside the quoted unit,
    // and `quote_two_c_style(prefix, path)` quotes prefix+path together. diff-files
    // never records an added parent, so the `---` side always names a/<path>.
    out.extend_from_slice(line_prefix);
    out.extend_from_slice(b"--- ");
    out.extend_from_slice(&quote_one(a_prefix, &c.path));
    out.push(b'\n');

    out.extend_from_slice(line_prefix);
    if deleted {
        out.extend_from_slice(b"+++ /dev/null");
    } else {
        out.extend_from_slice(b"+++ ");
        out.extend_from_slice(&quote_one(b_prefix, &c.path));
    }
    out.push(b'\n');
}

/// The full `diff --cc` section for one combined path, over the result
/// [`super::diff::worktree_combined_results`] read for it.
fn render_combined_patch(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    c: &CombinedPath,
    read: &super::diff::WorktreeCombinedResult,
    opts: &Opts,
) -> Result<()> {
    const NUM_PARENT: usize = 2;

    let result = &read.bytes;
    let result_deleted = read.deleted;
    let result_mode = read.mode.map_or(0, |k| u32::from(k as u16));

    let parents = &read.parents;

    // The path's driver answers first (combine-diff.c:1129-1132).
    let is_binary =
        read.binary.unwrap_or_else(|| buffer_is_binary(result) || parents.iter().any(|p| buffer_is_binary(p)));
    if is_binary {
        show_combined_header(out, repo, c, result_mode, opts, &opts.line_prefix, false);
        out.extend_from_slice(b"Binary files differ\n");
        return Ok(());
    }

    // Split the result into lines; `len` excludes the newline, and a final line
    // without one is still a line, mirroring show_patch_diff()'s sline setup.
    let mut cnt = result.iter().filter(|&&b| b == b'\n').count();
    if !result.is_empty() && *result.last().unwrap() != b'\n' {
        cnt += 1;
    }
    let mut sline: Vec<Sline> = (0..cnt + 2)
        .map(|_| Sline {
            p_lno: vec![0; NUM_PARENT],
            ..Sline::default()
        })
        .collect();
    if cnt > 0 {
        let mut lno = 0usize;
        for (i, &b) in result.iter().enumerate() {
            if b == b'\n' {
                sline[lno].len = i - sline[lno].bol;
                lno += 1;
                if lno < cnt {
                    sline[lno].bol = i + 1;
                }
            }
        }
        if *result.last().unwrap() != b'\n' {
            sline[cnt - 1].len = result.len() - sline[cnt - 1].bol;
        }
    }

    // `n` indexes both `c.parents` and `parents`, bounds the inner `0..n`, and is
    // passed by value to the combine helpers — not a plain single-slice index.
    #[allow(clippy::needless_range_loop)]
    for n in 0..NUM_PARENT {
        let mut reused = false;
        for j in 0..n {
            if c.parents[n].0 == c.parents[j].0 {
                reuse_combine_diff(&mut sline, cnt, n, j);
                reused = true;
                break;
            }
        }
        if !reused {
            combine_diff_parent(
                &parents[n],
                result,
                &mut sline,
                cnt,
                n,
                opts.ws,
                opts.indent_heuristic,
            );
        }
    }

    // working_tree_file is always true for diff-files, so the header and body are
    // shown regardless of make_hunks()'s verdict.
    let _ = make_hunks(&mut sline, cnt, NUM_PARENT, opts.dense_combined, opts.ctx as usize);
    show_combined_header(out, repo, c, result_mode, opts, &opts.line_prefix, true);
    dump_sline(
        out,
        &sline,
        cnt,
        NUM_PARENT,
        result,
        result_deleted,
        opts.ctx as usize,
        &opts.line_prefix,
    );
    Ok(())
}

/// `show_raw_diff()`: the `::`-prefixed combined raw record, or the combined
/// name / name-status line.
fn render_combined_raw(out: &mut Vec<u8>, repo: &gix::Repository, c: &CombinedPath, opts: &Opts) {
    let (sep, term): (u8, u8) = if opts.nul { (0, 0) } else { (b'\t', b'\n') };
    let null = repo.object_hash().null();

    out.extend_from_slice(&opts.line_prefix);
    if opts.fmt & F_RAW != 0 {
        for _ in &c.parents {
            out.push(b':');
        }
        for (_, m) in &c.parents {
            out.extend_from_slice(format!("{m:06o} ").as_bytes());
        }
        out.extend_from_slice(format!("{:06o}", c.wt_mode).as_bytes());
        for (id, _) in &c.parents {
            out.push(b' ');
            out.extend_from_slice(combined_raw_hex(repo, id, opts).as_bytes());
        }
        out.push(b' ');
        out.extend_from_slice(combined_raw_hex(repo, &null, opts).as_bytes());
        out.push(b' ');
    }
    if opts.fmt & (F_RAW | F_NAME_STATUS) != 0 {
        // Both parents are DIFF_STATUS_MODIFIED for diff-files.
        for _ in &c.parents {
            out.push(b'M');
        }
        out.push(sep);
    }
    if opts.nul {
        out.extend_from_slice(c.path.as_ref());
    } else {
        out.extend_from_slice(&quoted_name(&c.path));
    }
    out.push(term);
}

/// `diff_aligned_abbrev()` for a combined raw id: `diff-files` sets `rev.abbrev`
/// to 0, so the default is the full id; `--abbrev=<n>` shortens it.
fn combined_raw_hex(repo: &gix::Repository, id: &ObjectId, opts: &Opts) -> String {
    let hexsz = repo.object_hash().len_in_hex();
    let full = id.to_hex().to_string();
    // `show_raw_diff()` (combine-diff.c:1257-1259) goes through
    // `diff_aligned_abbrev()`, so an abbreviated combined raw id takes the same
    // `GIT_PRINT_SHA1_ELLIPSIS` dot padding the two-tree raw record does.
    let pad = |hex: String, len: usize| crate::abbrev::aligned_ellipsis(hex, len, &full);
    match opts.abbrev {
        None => full.clone(),
        Some(Some(n)) => {
            let n = n.clamp(4, hexsz);
            pad(id.to_hex_with_len(n).to_string(), n)
        }
        Some(None) => {
            // Bare `--abbrev` follows core.abbrev / the unique prefix.
            if id.is_null() {
                let n = repo
                    .config_snapshot()
                    .integer("core.abbrev")
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(7)
                    .clamp(4, hexsz);
                pad("0".repeat(n), n)
            } else {
                let uniq = id.attach(repo).shorten_or_id().hex_len();
                let floor = repo
                    .config_snapshot()
                    .integer("core.abbrev")
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(7);
                let n = uniq.max(floor).clamp(4, hexsz);
                pad(id.to_hex_with_len(n).to_string(), floor)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// path quoting (quote.c)
// ---------------------------------------------------------------------------
//
// The table, the `quote_path_fully` global and `quote_c_style()` itself live in
// `crate::quote`, which every verb in the tree shares. These re-exports keep the
// `diff_files::…` spelling the raw/name emitters in `diff_pairs`, `diff_tree`,
// `log` and `show` already use.

pub(crate) use crate::quote::{
    init as init_quote_path, needs_c_quote, quoted_name, quoted_name_bytes,
};

/// `quote_two_c_style()` for a single prefixed name (the `---`/`+++` lines).
pub(crate) fn quote_one(prefix: &str, path: &BString) -> Vec<u8> {
    crate::quote::quote_two_c_style(prefix.as_bytes(), path.as_slice())
}

/// The `diff --git <a> <b>` name pair.
pub(crate) fn quote_two(pa: &str, a: &BString, pb: &str, b: &BString) -> Vec<u8> {
    let mut out = quote_one(pa, a);
    out.push(b' ');
    out.extend_from_slice(&quote_one(pb, b));
    out
}
