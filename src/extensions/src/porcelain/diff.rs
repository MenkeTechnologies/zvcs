//! `git diff` — show changes between trees, the index and the worktree.
//!
//! Backed entirely by the vendored gitoxide (`src/ported`). Supported invocations:
//!
//! * `git diff`                       — index vs. worktree (unstaged changes)
//! * `git diff --cached [<rev>]`      — `<rev>`-tree (default `HEAD`) vs. the index (staged)
//! * `git diff --staged [<rev>]`      — alias of `--cached`
//! * `git diff <rev>`                 — `<rev>`-tree vs. the worktree
//! * `git diff <revA> <revB>`         — tree vs. tree (also `<revA>..<revB>`)
//!
//! Output formats follow `diff.c`'s model: `--raw`, `--numstat`, `--stat`,
//! `--shortstat`, `--dirstat`, `--name-only`, `--name-status` and the unified
//! patch can be combined, are emitted in git's fixed order (raw, numstat, stat,
//! shortstat, dirstat, summary, blank line, patch), and
//! `--name-only`/`--name-status`/`-s` suppress every other format exactly like
//! `diff_setup_done()` does.
//!
//! `--no-index <a> <b>` compares two paths on disk with no repository involved and
//! is answered by [`super::diff_no_index`], which the entry point dispatches to
//! before discovery is attempted.
//!
//! Discovery coming up empty is *also* answered there. `cmd_diff()` sets up
//! gently and, finding no repository, sets `DIFF_NO_INDEX_IMPLICIT` rather than
//! dying — `git diff` outside a working tree is git's "colourful `diff(1)`", not
//! an error — so the two operands are compared if there are two, and if there
//! are not the command says so in a shape no other verb has: a `warning:`
//! pointing at `--no-index`, the `--no-index` usage block, and exit 129 rather
//! than the `fatal:` / 128 every command that needs a repository dies with.
//!
//! Beyond the format selectors, these options are honored: `-R` (reverse — the two
//! filespecs are swapped as `diff_change()` swaps them, before diffcore and every
//! format sees the pair, so a worktree diff reverses too: the file becomes the
//! pre-image, the blob platform's worktree root moves to that side, and the
//! `index` line names it by the hash of what is on disk while `--raw` keeps
//! printing all-zero for a side that has no id of its own), `-z`, `--full-index`,
//! `--abbrev[=<n>]`,
//! `--no-prefix`/`--default-prefix`/`--src-prefix=`/`--dst-prefix=`/`--line-prefix=`,
//! `--summary`, `--compact-summary`/`--no-compact-summary`, `--diff-filter=<...>`,
//! `--color[=always|auto|never]`/`--no-color` and `--ws-error-highlight=<kind>` (the
//! patch and the stat graph are painted from the `color.diff.*` slots, with git's
//! `ws.c` whitespace-error markup driven by `core.whitespace`),
//! `--patch-with-raw`, `--patch-with-stat`, `--exit-code`, `--quiet`,
//! `--minimal`/`--patience`/`--histogram`/`--diff-algorithm=<v>` (both the `=<v>`
//! and separated forms, `<v>` matched case-insensitively against `myers`,
//! `default`, `minimal`, `patience` and `histogram`), `--find-object=<object-id>`
//! (repeatable; `diffcore_pickaxe()`'s objfind kind, compared against the recorded
//! ids so an id the repository lacks simply matches nothing),
//! `--indent-heuristic`/`--no-indent-heuristic` (with the `diff.indentHeuristic`
//! default), `-O<file>` (with the `diff.orderFile` default),
//! `-W`/`--function-context` (which grows each hunk to its enclosing function
//! through the `xdl_emit_diff` port in [`super::diff_pairs`]),
//! `--dirstat[=<params>]`/`--dirstat-by-file[=<params>]`/`--cumulative` (whose
//! damage is `diffcore_count_changes()`'s, and whose walk is shared with
//! `diff-files`),
//! `-w`/`--ignore-all-space`, `-b`/`--ignore-space-change` and
//! `--ignore-space-at-eol` (a pair they leave with no changed line disappears
//! completely: `builtin_diff()` never flushes its deferred header, so there is no
//! `diff --git` block, `builtin_diffstat()` drops the entry so `--stat`,
//! `--numstat` and `--shortstat` stay silent, `diff_flush()` renders each pair
//! quietly before the raw/name formats print it so `--raw`, `--name-only` and
//! `--name-status` skip it too, and `--exit-code`/`--quiet` report no change
//! because `diff_from_contents` makes the status follow what was actually
//! emitted),
//! `-I<regex>`/`--ignore-matching-lines=<regex>` and `--ignore-blank-lines` (both
//! spellings of the value for `-I`, and both marking a change ignorable through the
//! same `xdl_emit_diff` port),
//! `--inter-hunk-context=<n>` (`xecfg.interhunkctxlen`, again through that port),
//! `-a`/`--text`/`--no-text` (a textual patch for content the pipeline classifies as
//! binary, while `builtin_diffstat()` — which never reads the flag — keeps reporting
//! `Bin <a> -> <b> bytes`),
//! `-D`/`--irreversible-delete` (a deletion stops at its header),
//! `--skip-to=<path>`/`--rotate-to=<path>` (`diffcore_rotate()`, with
//! `cmd_diff()`'s `rotate_to_strict` making a target that names no queued pair
//! `fatal: No such path '<p>' in the diff` at 128, though only for a non-empty queue),
//! `--output=<file>` (opened and truncated during the option scan, as `xfopen` does,
//! so an unopenable path is fatal before anything else on the line is judged), and
//! merge-base ranges `<a>...<b>` (diffed as `merge-base(a,b)` against `b`).
//!
//! ### Submodules
//!
//! Gitlink (`160000`) changes render in all three of git's formats, selected by
//! `--submodule[=<format>]` (a bare `--submodule` is `log`, as `diff_opt_submodule()`
//! has it) and defaulted from `diff.submodule`:
//!
//! * `short` — the synthetic `Subproject commit <oid>` blob each side stands for.
//! * `log` — `Submodule <path> <a><..|...><b>[ (rewind)]:` and the
//!   `--left-right --first-parent` commit list, shared with [`super::diff_pairs`].
//! * `diff` — the same header, then the submodule's own `git diff` piped through
//!   with the gitlink path glued onto both prefixes, exactly as
//!   `show_submodule_inline_diff()` spawns it.
//!
//! Every pair source is covered: tree/tree, `--cached`, `<rev>` vs. the worktree
//! and the plain index-vs-worktree diff. A worktree gitlink's post-image is the
//! commit the submodule has checked out, and the `DIRTY_SUBMODULE_MODIFIED` bit it
//! carries prints git's `-dirty` marker (and `Submodule <path> contains modified
//! content` under `log`/`diff`). Untracked files inside a submodule are not damage:
//! `diff_setup_done()` sets `ignore_untracked_in_submodules` for every diff, so the
//! status walk is asked for the same thing.
//!
//! ### Rename, copy and rewrite detection
//!
//! The three `diffcore_std()` passes that reshape the change queue are ported in
//! [`super::diffcore_rename`] and run here: `-B`/`--break-rewrites[=<n>[/<m>]]`, then
//! `-M`/`--find-renames[=<n>]` or `-C`/`--find-copies[=<n>]` (twice, or
//! `--find-copies-harder`, for copies from unmodified sources), then the merge-broken
//! pass. `--no-renames`, `--rename-empty`/`--no-rename-empty` and the `-l<n>` rename
//! limit are honored, as are the `diff.renames` and `diff.renameLimit` config keys;
//! `git diff` is a porcelain, so detection defaults to on exactly as
//! `init_diff_ui_defaults()` makes it. Every format reports the result the way stock
//! git does — the `R<n>`/`C<n>` status letters and second path in `--raw` and
//! `--name-status`, `similarity index <n>%` with `rename from`/`rename to` (or
//! `copy from`/`copy to`) and `dissimilarity index <n>%` in the patch, the
//! `pfx{old => new}sfx` compression in `--stat`/`--numstat`/`--summary`, and the
//! `warning: exhaustive rename detection was skipped ...` pair `diff_result_code()`
//! prints on stderr after the diff.
//!
//! ### Honest limitations (bailed on with a precise message, never faked)
//!
//! * A pair whose two sides differ in `S_IFMT` — a regular file that became a
//!   symlink, a blob that became a gitlink — renders as a deletion section followed
//!   by a creation section, which is what `run_diff()` (diff.c:5052) does. The stat,
//!   raw, name and summary formats are handed the unsplit pair, so they still show
//!   one row, one `T` record and one `mode change` line.
//! * A tracked path whose name a *directory* has since taken follows
//!   `check_removed()` (diff-lib.c:22): a plain directory makes it an ordinary
//!   deletion, and a directory that is a repository makes it a `100644 => 160000`
//!   type change, `resolve_gitlink_ref()` being `gix::open()` + `head_id()`. The
//!   mixed blob/gitlink pair a type change produces is split for the patch and left
//!   whole for the diffstat, which counts the blob's lines against the one-line image
//!   `diff_populate_filespec()` (diff.c:4110) synthesises for the gitlink.
//! * `--ignore-submodules[=<when>]` is accepted and inert: gitlink changes are
//!   reported whatever it says, apart from the untracked files every diff ignores.
//! * `-c diff.submodule=<bad value>` warns once. Stock git repeats the warning when
//!   the value arrives through `-c` (measured: two lines from
//!   `git -c diff.submodule=bogus diff`, one from the same key in a config file);
//!   zvcs prints one either way, and matches stock byte for byte for the file case.
//! * `--line-prefix=<s>` is reproduced by a whole-buffer pass and so only tracks the
//!   newline-terminated formats; combining it with `-z` (NUL-separated records) is
//!   not byte-faithful.
//! * All four of `parse_algorithm_value()`'s names drive the vendored xdiff port in
//!   `src/ported/gix-imara-diff` (`patience.rs` is `xdiff/xpatience.c`,
//!   `histogram.rs` is `xdiff/xhistogram.c`). Measured against stock 2.55.0 over the
//!   59 most recent consecutive commit pairs of this repository: `myers` 0/59
//!   divergent, `minimal` 0/59, `patience` 0/59, `histogram` 0/59. Getting the last
//!   two there took four fixes, all in the shared engine — so `diff-index`,
//!   `diff-files` and `format-patch` carry them identically: `xdl_trim_ends()` is
//!   now skipped for patience and histogram the way `xdl_prepare_env()` skips
//!   `xdl_optimize_ctxs()` for them (`xprepare.c:460-462`); histogram now runs the
//!   full port of `xdl_change_compact()` (`Diff::compact_with`), which includes the
//!   histogram-only re-diff of a merged group at `xdiffi.c:940-958` that the
//!   slide-only `postprocess::postprocess_with` has no step for; histogram's own
//!   Myers fall-back re-enters `xdl_do_diff()` (`xhistogram.c:229-239`) instead of
//!   calling `myers::diff` bare, so the region gets trimmed and its records cleaned
//!   the way the sub-diff's own `xdl_prepare_env()` would; and `try_lcs()`'s
//!   occurrence skip is bounded by the before-side end of the region, `ae`
//!   (`xhistogram.c:207-217`), not by the after-side one.
//!   `--no-index` reads the same four names: `diff_no_index()` builds its option
//!   table with `add_diff_options()` (diff-no-index.c:372), so every spelling
//!   `git diff` takes — `--diff-algorithm=<v>`, the separated `--diff-algorithm
//!   <v>`, `--minimal`, `--patience`, `--histogram` — and the `diff.algorithm`
//!   default reach it too. Its own default is Myers, git's zero-valued
//!   `diff_algorithm` (diff.c:78).
//! * `-S<string>` and `-G<regex>` filter the queue at `diffcore_pickaxe()`'s place
//!   in `diffcore_std()`, sharing [`super::diff_pickaxe`] with `diff-index` and
//!   `diff-files`. Both spellings of the value are taken (`-Sfoo` and `-S foo`),
//!   `--pickaxe-regex` promotes `-S` to a regex, and `--pickaxe-all` keeps the
//!   whole queue once one pair matched. What is *not* shared is the regex engine:
//!   a pattern that will not compile gets `fatal: invalid regex: <message>` at 128
//!   as git does, but the message after the colon is the `regex` crate's rather
//!   than the platform `regcomp`'s.
//! * `-I<regex>` / `--ignore-matching-lines=<regex>` and `--ignore-blank-lines` mark a
//!   change ignorable exactly as `xdl_mark_ignorable_regex` and
//!   `xdl_mark_ignorable_lines` do, through the `xdl_emit_diff` port in
//!   [`super::diff_pairs::emit_unified`] — so an isolated one leaves the counts as well
//!   as the patch. Only `-I` raises `diff_from_contents` (diff.c:4899), which is what
//!   also drops the pair from `--raw`/`--name-status` and leaves
//!   `diff_fill_oid_info()`'s real hash on a worktree side's raw record;
//!   `--ignore-blank-lines` is deliberately not on that list and keeps both.
//!   The regex engine is the `regex` crate rather than the platform `regcomp`, so
//!   which *patterns compile* can differ even though the message
//!   (`error: invalid regex given to -I: '<pat>'`, 129) does not.
//! * Userdiff drivers are honoured: the driver a path's `diff` gitattribute names is
//!   resolved by [`resolve_drivers`] out of git's built-in table
//!   ([`crate::userdiff`]) overlaid with `diff.<name>.*`, and three of its fields
//!   reach the output.
//!   - `funcname`/`xfuncname` (and every built-in driver's own pattern) supply the
//!     `@@ … @@ <section>` heading, in place of xdiff's `def_ff` heuristic. The same
//!     pattern also drives `-L :<funcname>` for `blame` and `log`.
//!   - `textconv` converts each side before xdiff ([`apply_textconv`]); the counts
//!     `--stat`/`--numstat` print still come from the unconverted images, because
//!     `builtin_diffstat()` never calls `fill_textconv()`. `--no-textconv` turns it
//!     off, and `diff.<driver>.cachetextconv` memoises each oid-valid side's converted
//!     bytes in the `refs/notes/textconv/<driver>` cache
//!     ([`super::notes::Cache`]), exactly as `notes_cache_get()`/`notes_cache_put()`
//!     do — a stale converter command invalidates the whole cache, and a worktree
//!     side, having no valid id, is converted afresh every time.
//!   - `command`, plus `GIT_EXTERNAL_DIFF` and `diff.external`, replace the whole
//!     section with the program's stdout, through the `run_external_diff()` port in
//!     [`super::diff_pairs`] that `diff-files`, `diff-index` and `diff-pairs` share.
//!     `git diff` allows it by default and `--no-ext-diff` refuses it; `log`/`show`
//!     leave `flags.allow_external` down until `--ext-diff` raises it.
//! * Magic pathspecs (`:(...)`) and glob pathspecs bail; literal path / directory-prefix
//!   filtering is supported.
//! * `--anchored=<text>` is implemented: the anchor prefixes reach
//!   `xdl_do_patience_diff()`'s `is_anchor()` (xdiff/xpatience.c:71-79) through
//!   `gix_imara_diff::Diff::compute_with_anchors`, which the ported
//!   `src/ported/gix-imara-diff/src/patience.rs` grew for it. Like git's, the option
//!   pins the algorithm to patience and is repeatable, and a later `--patience`
//!   discards every anchor named before it. The plumbing verbs (`diff-files`,
//!   `diff-index`, `diff-tree`) still refuse it.
//! * `git diff` on a path holding conflict stages #2 and #3, under the patch format or
//!   `-c`/`--cc`, queues no pair for it and prints it through `show_combined_diff()`
//!   first: the `::` raw record when a raw/name format was asked for, otherwise the
//!   combined patch. Every other shape reports the `U` pair and the stage pair, and
//!   the patch renders the `U` pair as git's `* Unmerged path` line.

use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::ExitCode;

use gix::bstr::{BString, ByteSlice};
use gix::diff::blob::platform::prepare_diff::Operation;
use gix::diff::blob::pipeline::{Mode, WorktreeRoots};
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use gix::diff::blob::{diff_with_slider_heuristics, InternedInput, ResourceKind, UnifiedDiff};
use gix::hash::ObjectId;
use gix::objs::tree::EntryKind;

use super::diff_color;
use super::diffstat::{self, StatWidths};
use super::diff_files;
use super::diffcore_rename;

// ---------------------------------------------------------------------------
// output formats — mirrors DIFF_FORMAT_* in diff.h
// ---------------------------------------------------------------------------

const F_RAW: u32 = 1 << 0;
const F_NUMSTAT: u32 = 1 << 1;
const F_DIFFSTAT: u32 = 1 << 2;
const F_SHORTSTAT: u32 = 1 << 3;
const F_NAME: u32 = 1 << 4;
const F_NAME_STATUS: u32 = 1 << 5;
const F_PATCH: u32 = 1 << 6;
const F_NO_OUTPUT: u32 = 1 << 7;
const F_SUMMARY: u32 = 1 << 8;
const F_DIRSTAT: u32 = 1 << 9;

/// The exact `git diff` usage stream, printed on a usage error (exit 129).
const USAGE: &str = "usage: git diff [<options>] [<commit>] [--] [<path>...]\n   or: git diff [<options>] --cached [--merge-base] [<commit>] [--] [<path>...]\n   or: git diff [<options>] [--merge-base] <commit> [<commit>...] <commit> [--] [<path>...]\n   or: git diff [<options>] <commit>...<commit> [--] [<path>...]\n   or: git diff [<options>] <blob> <blob>\n   or: git diff [<options>] --no-index [--] <path> <path> [<pathspec>...]\n\ncommon diff options:\n  -z            output diff-raw with lines terminated with NUL.\n  -p            output patch format.\n  -u            synonym for -p.\n  --patch-with-raw\n                output both a patch and the diff-raw format.\n  --stat        show diffstat instead of patch.\n  --numstat     show numeric diffstat instead of patch.\n  --patch-with-stat\n                output a patch and prepend its diffstat.\n  --name-only   show only names of changed files.\n  --name-status show names and status of changed files.\n  --full-index  show full object name on index lines.\n  --abbrev=<n>  abbreviate object names in diff-tree header and diff-raw.\n  -R            swap input file pairs.\n  -B            detect complete rewrites.\n  -M            detect renames.\n  -C            detect copies.\n  --find-copies-harder\n                try unchanged files as candidate for copy detection.\n  -l<n>         limit rename attempts up to <n> paths.\n  -O<file>      reorder diffs according to the <file>.\n  -S<string>    find filepair whose only one side contains the string.\n  --pickaxe-all\n                show all files diff when -S is used and hit is found.\n  -a  --text    treat all files as text.\n\n";

/// Print the usage stream and return git's usage-error exit code (129).
fn usage_error() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// Rendering options resolved from the command line and shared by every output
/// format (raw / name / patch). Mirrors the fields of `struct diff_options` that
/// affect byte-level formatting.
struct Render {
    /// Object-name abbreviation length for the patch `index` line.
    abbrev: usize,
    /// The same for `--raw`, which `--no-abbrev` widens on its own.
    raw_abbrev: usize,
    /// `--full-index`: emit the full object name on the patch `index` line.
    full_index: bool,
    /// `--binary`: emit a `GIT binary patch` payload for a binary pair, and widen
    /// that pair's `index` line to full object names.
    binary: bool,
    /// `-D`/`--irreversible-delete` (`o->flags.irreversible_delete`): `builtin_diff()`
    /// (diff.c:3596) emits a deletion.s header and jumps to the end, so the pair loses
    /// its `---`/`+++` pair and its hunks. No other format reads the flag.
    irreversible_delete: bool,
    /// `-a`/`--text` (`o->flags.text`): `builtin_diff()`.s binary arm is guarded by
    /// `!o->flags.text`, so with this on a binary pair gets its patch rather than
    /// `Binary files ... differ` — even beside `--binary`, whose payload lives inside
    /// the arm this skips.
    text: bool,
    /// `-z`: terminate `--raw`/`--name-only`/`--name-status` records with NUL and
    /// suppress path C-quoting.
    z: bool,
    /// The `a/` (source) path prefix; `b/` under `-R`, empty under `--no-prefix`.
    src_prefix: Vec<u8>,
    /// The `b/` (destination) path prefix.
    dst_prefix: Vec<u8>,
    /// `o->output_indicators[]` (diff.h:381) — the added, removed and context sign
    /// bytes `--output-indicator-new`/`-old`/`-context` replace. `diff.c` applies
    /// them in `emit_line_ws_markup()` (diff.c:1369), i.e. at emit time only: the
    /// stored hunk text keeps git's canonical `+`/`-`/` ` so `--check`, the pickaxe
    /// and the diffstat all keep reading a real unified diff.
    indicators: (u8, u8, u8),
    hash_kind: gix::hash::Kind,
}

/// The `xdiff` knobs that decide which changes make it into the hunk stream at all,
/// as opposed to how wide the context around them is.
///
/// All four reach the same place: `builtin_diff()` fills `xpp.flags`,
/// `xpp.ignore_regex` and `xecfg.interhunkctxlen` from `diff_options` and hands them
/// to `xdl_diff()`. `builtin_diffstat()` fills the same three, which is why they
/// change `--stat`/`--numstat` as well as the patch. `DIFF_OPT_TEXT` is the one that
/// does not: the diffstat asks `diff_filespec_is_binary()` directly and never sees
/// it.
#[derive(Default)]
struct IgnoreOpts {
    /// `--ignore-blank-lines`: `XDF_IGNORE_BLANK_LINES`, which
    /// `xdl_mark_ignorable_lines()` turns into an `ignore` bit on an all-blank change.
    blank_lines: bool,
    /// `-I<re>` / `--ignore-matching-lines=<re>`: `xpp.ignore_regex`, which
    /// `xdl_mark_ignorable_regex()` turns into the same bit.
    lines: Vec<super::diff_pickaxe::Needle>,
    /// `--inter-hunk-context=<n>`: `xecfg.interhunkctxlen`, the gap two changes may
    /// span and still share one hunk.
    inter_hunk_ctx: usize,
    /// `-a`/`--text`: `DIFF_OPT_TEXT`, which diffs content git would otherwise
    /// report as `Binary files ... differ`.
    text: bool,
    /// `-D`/`--irreversible-delete` (`o->irreversible_delete`). It travels with the
    /// knobs above because `emit_rewrite_diff()` (diff.c:1938-1951) reads it while
    /// it *builds* the hunk, not while the hunk is emitted: a `-B` rewrite's header
    /// says `@@ -?,?` instead of the pre-image line count and its `-` lines are
    /// never produced. The other half of the flag — a real deletion stopping at its
    /// header — is a render-time test and lives in [`Render`].
    irreversible_delete: bool,
    /// Whether the flush loads both sides before it asks `diff_filespec_is_binary()`, which then
    /// judges the content and not the size: `--check` (diff.c:4283-4293) and a `--binary` patch
    /// (diff.c:4892-4906).
    loaded: bool,
}

/// `diff_opt_output`'s `xfopen(arg, "w")`: create or truncate the file the whole diff
/// stream is written to. The failure is git's `xfopen` `die()`, which carries the
/// C-library reason and exits 128.
pub(crate) fn open_output_file(path: &str) -> std::result::Result<std::fs::File, ExitCode> {
    std::fs::File::create(path).map_err(|e| {
        eprintln!("fatal: could not open '{path}' for writing: {}", super::diff_pairs::io_reason(&e));
        ExitCode::from(128)
    })
}

/// `--inter-hunk-context=<n>`'s value through the shared `parse-options` integer
/// grammar. git declares it `OPT_UNSIGNED`, so base 0, an optional `+`, one optional
/// `k`/`m`/`g` suffix and a C `int`'s worth of range — which is what makes the
/// out-of-range message read `[0,4294967295]`. Measured against 2.55.0:
/// `--inter-hunk-context=` is ``option `inter-hunk-context' expects a numerical
/// value``, `=bad` and `=-1` are the `non-negative integer ... k/m/g suffix` wording,
/// and `= 4` (leading space) is accepted, all at 129.
pub(crate) fn parse_inter_hunk_context(v: &str) -> std::result::Result<usize, String> {
    crate::optint::unsigned_prec(&crate::optint::long_opt("inter-hunk-context"), v, 4)
        .map(|n| n as usize)
        .map_err(|e| e.message().to_owned())
}

impl IgnoreOpts {
    /// Whether any change can come out marked ignorable, which is what forces the
    /// `xdl_emit_diff` port — the counts then have to come from the emitted records
    /// rather than from the change script.
    fn marks_changes(&self) -> bool {
        self.blank_lines || !self.lines.is_empty()
    }
}

/// git's `enum diff_submodule_format` (diff.h), selected by `--submodule[=<format>]`
/// and `diff.submodule`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmoduleFormat {
    /// `DIFF_SUBMODULE_SHORT`: the default — a gitlink pair diffs as the synthetic
    /// one-line `Subproject commit <oid>` blob each side stands for.
    Short,
    /// `DIFF_SUBMODULE_LOG`: `show_submodule_diff_summary()`'s header plus the
    /// `--left-right --first-parent` commit list.
    Log,
    /// `DIFF_SUBMODULE_INLINE_DIFF`: the same header, then the submodule's own
    /// `git diff` piped through with the gitlink path glued onto both prefixes.
    InlineDiff,
}

/// Diff options that `git log`, `git show` and `git whatchanged` accept and that
/// cannot change a byte of what this port prints, because each one sets a
/// `diff_options` field to the value these commands already run at.
///
/// This is not a "we have not got round to it" list — every entry is a *negative*
/// or default-valued spelling whose callback, read in git 2.55.0, writes the state
/// this port is permanently in:
///
/// * `--ita-visible-in-index` / `--ita-invisible-in-index` — `flags.ita_invisible_in_index`
///   is read only by the index-vs-worktree and index-vs-tree walks (diff-lib.c);
///   `log`/`show`/`whatchanged` diff two trees and never see an intent-to-add entry.
///
/// Confirmed by measurement as well as by reading: for each entry, stock 2.55.0's
/// output is byte-identical with and without it across `-p`, `-p --stat`, `--raw`,
/// `--numstat`, `--shortstat`, `--summary`, `--name-status` and `-p -M -C` on
/// `log`, `show` and `whatchanged`, over a fixture carrying a rename, an empty-file
/// rename, a symlink, an exec-bit flip and a tab in a pathname.
///
/// The negations that *used* to live here — `--no-compact-summary`,
/// `--no-color-moved`, `--color-moved=no`, `--no-color-moved-ws`, `--word-diff=none`,
/// `--no-relative`, `--no-textconv` and `--no-ext-diff` — have moved out because
/// their positive spellings are now ported: each is handled by the option parser that
/// owns the flag it clears, so `--compact-summary --no-compact-summary` really does
/// undo the first flag instead of being swallowed twice.
pub(crate) fn history_noop_diff_option(a: &str) -> bool {
    matches!(a, "--ita-visible-in-index" | "--ita-invisible-in-index")
}

/// `parse_submodule_params()` (diff.c:194): the three format names, or `None` for
/// the value git refuses.
pub(crate) fn parse_submodule_params(value: &str) -> Option<SubmoduleFormat> {
    match value {
        "log" => Some(SubmoduleFormat::Log),
        "short" => Some(SubmoduleFormat::Short),
        "diff" => Some(SubmoduleFormat::InlineDiff),
        _ => None,
    }
}

/// How lines are compared, mirroring xdiff's `XDF_*` whitespace flags.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Whitespace {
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

impl Whitespace {
    /// Add one more `XDF_*` whitespace bit to the set already given. The four are
    /// independent `OPT_BIT`s on `xdl_opts` (diff.c:6196-6207), but
    /// `xdl_recmatch()` and `xdl_hash_record()` test them as an `if`/`else if`
    /// chain — `IGNORE_WHITESPACE`, then `IGNORE_WHITESPACE_CHANGE`, then
    /// `IGNORE_WHITESPACE_AT_EOL`, then `IGNORE_CR_AT_EOL` (xdiff/xutils.c:
    /// 173-222) — so the strongest bit present decides, whatever the order the
    /// options were spelled in.
    pub(crate) fn with(self, flag: Whitespace) -> Whitespace {
        let rank = |w: Whitespace| match w {
            Whitespace::Keep => 0,
            Whitespace::IgnoreCrAtEol => 1,
            Whitespace::IgnoreAtEol => 2,
            Whitespace::IgnoreChange => 3,
            Whitespace::IgnoreAll => 4,
        };
        if rank(flag) > rank(self) {
            flag
        } else {
            self
        }
    }
}

/// The "new" side of a change.
enum NewSide {
    /// The path no longer exists (a deletion).
    Absent,
    /// A concrete object in the database (tree/index diffs).
    Blob(ObjectId, EntryKind),
    /// Content that must be read from the worktree at this path (worktree diffs).
    Worktree(EntryKind),
}

/// A single file-level change, normalized across all diff sources.
struct Delta {
    path: BString,
    /// `None` means the path did not exist before (an addition).
    old: Option<(ObjectId, EntryKind)>,
    /// `!p->one->oid_valid`: the pre-image is the file in the worktree, not an
    /// object, so its id is the null one and its content is read by path. Only a
    /// reversed worktree diff (`-R`) produces one — everywhere else the pre-image
    /// comes out of a tree or the index.
    old_worktree: bool,
    new: NewSide,
    /// An unmerged (conflicted) index entry: rendered as status `U`, counted as
    /// zero changes by the stat formats, and never diffed through the blob pipeline.
    unmerged: bool,
    /// The rename/copy *source* path (git's `p->one->path`) when detection matched
    /// this destination to a differently-named source. `None` means both sides of the
    /// pair name the same path.
    src_path: Option<BString>,
    /// git's `p->score`: the similarity of a rename/copy, or the dissimilarity of a
    /// `-B` rewrite, in [`diffcore_rename::MAX_SCORE`] units. Zero when unscored.
    score: u32,
    /// The status letter assigned by `diff_resolve_rename_copy()`, or `0` when the
    /// diffcore rename pass did not run and [`status_char`] must derive it.
    status: u8,
    /// The object id `--raw` prints for the post-image. A worktree side normally has
    /// none (git prints all-zero), but `hash_filespec()` gives one to every rename
    /// candidate, and `diff_flush_raw()` then prints that real id.
    new_id: Option<ObjectId>,
    /// The id `--raw` prints for a worktree-backed pre-image: git's `p->one->oid`,
    /// which `run_diff_files()` leaves null for a worktree side unless the submodule
    /// sits exactly where the index says. Only a reversed worktree diff sets it.
    old_raw_id: Option<ObjectId>,
    /// git's `p->one->dirty_submodule`, which only a reversed worktree diff sets:
    /// `diff_change()` swaps the two dirty flags along with the filespecs, so the
    /// `-dirty` marker moves to the pre-image with the worktree side it describes.
    old_dirty_submodule: u8,
    /// git's `p->two->dirty_submodule`: the `DIRTY_SUBMODULE_*` bits describing what
    /// the submodule worktree holds beyond its recorded commit. Always zero for a
    /// pair whose post-image is an object.
    dirty_submodule: u8,
    /// The commit a *worktree* gitlink post-image stands for: the one the submodule
    /// currently has checked out, which `run_diff_files()` writes into `p->two->oid`
    /// while leaving the filespec invalid. `None` for every other pair.
    new_commit: Option<ObjectId>,
    /// The userdiff drivers this pair's two filespec paths select, resolved once by
    /// [`resolve_drivers`] after the queue is built.
    drivers: PairDrivers,
    /// `fill_textconv()`'s two images, present only when one of the pair's drivers
    /// configures `diff.<name>.textconv`. Filled by [`apply_textconv`] ahead of the
    /// analysis; a side whose own driver has no converter carries its raw content
    /// here, which is what `fill_textconv(NULL, df)` hands back.
    textconv: Option<(Vec<u8>, Vec<u8>)>,
    /// `p->two->path` and the rename source's `p->one->path` as they were before
    /// `git diff`'s `--relative` shortened [`Delta::path`] and [`Delta::src_path`] —
    /// the names the formats that never call `strip_prefix()` print. `None` when
    /// nothing was stripped.
    unstripped: Option<(BString, Option<BString>)>,
    /// `p->two->data` already filled for a worktree post-image: [`skip_stat_unmatch`]
    /// read the file through `convert_to_git()`, so its round-trip warning has been
    /// printed, and `diff_populate_filespec()` returns early for a filespec that
    /// holds data (diff.c:4498-4499) — no later read of the pair warns again.
    populated: bool,
    /// Whether each side's `is_binary` is settled by its content when the queue is flushed, so that
    /// `core.bigFileThreshold` is not asked about it: [`skip_stat_unmatch`] held its data, or
    /// `diffcore_rename()` judged it ([`diffcore_rename::FileSpec::judged`]).
    judged: (bool, bool),
}

impl Delta {
    /// The pair's two filespecs as [`super::filespec::ThresholdRefusal`] weighs them, and how
    /// `flush` treats it; `None` for an unmerged pair, which is never filled (diff.c:5022-5026).
    /// The pair as [`super::filespec::flush_lookups`] walks it, or `None` for an unmerged one.
    fn flush_pair(&self) -> Option<super::filespec::FlushPair> {
        let (one, two, _) = self.threshold_pair(false, super::filespec::Flush::Stat)?;
        let one = super::filespec::Side { path: self.full_old_path().as_bstr(), ..one };
        let two = super::filespec::Side { path: self.full_path().as_bstr(), ..two };
        Some(super::filespec::FlushPair::new(&one, &two, self.path.as_bstr()))
    }

    fn threshold_pair(
        &self,
        textconv: bool,
        flush: super::filespec::Flush,
    ) -> Option<(super::filespec::Side<'_>, super::filespec::Side<'_>, super::filespec::Flush)> {
        use super::filespec::{Flush, Side};
        if self.unmerged {
            return None;
        }
        let one = Side {
            path: self.old_path().as_bstr(),
            mode: self.old.map_or(0, |(_, kind)| kind_mode(kind)),
            worktree: self.old_worktree,
            textconv,
            judged: self.judged.0,
        };
        let two = Side {
            path: self.path.as_bstr(),
            mode: self.new_kind().map_or(0, kind_mode),
            worktree: matches!(self.new, NewSide::Worktree(_)),
            textconv,
            judged: self.judged.1,
        };
        let flush = match flush {
            Flush::Patch { text, loads, irreversible_delete, .. } => Flush::Patch {
                rewrite: self.complete_rewrite(),
                text,
                loads: loads && !matches!((self.old, &self.new), (Some((old, _)), NewSide::Blob(new, _)) if old == *new),
                irreversible_delete,
            },
            other => other,
        };
        Some((one, two, flush))
    }
}

/// `userdiff_find_by_path()` for a pair's two filespecs. git looks the two sides up
/// separately and uses them for different things: `run_diff_cmd()` takes the external
/// command from `attr_path`, which is `p->one->path` (diff.c:5036); `builtin_diff()`
/// asks `one` for the funcname pattern and falls back to `two` (diff.c:4036-4038); and
/// `get_textconv()` converts each side through its *own* path's driver
/// (diff.c:3891-3892). The two differ only for a rename or a copy.
#[derive(Clone, Default)]
struct PairDrivers {
    /// `p->one->path`, git's `attr_path`.
    one: Option<std::sync::Arc<crate::userdiff::Driver>>,
    /// `p->two->path`.
    two: Option<std::sync::Arc<crate::userdiff::Driver>>,
}

impl PairDrivers {
    /// `pe = diff_funcname_pattern(o, one); if (!pe) pe = diff_funcname_pattern(o, two);`
    fn funcname(&self) -> Option<&crate::userdiff::FuncName> {
        self.one
            .as_ref()
            .and_then(|d| d.funcname.as_ref())
            .or_else(|| self.two.as_ref().and_then(|d| d.funcname.as_ref()))
    }
}

/// One pair's driver word regex, compiled the way `init_diff_words_data()` compiles
/// it — the pre-image side's driver, then the post-image's (diff.c:2347-2348),
/// `regcomp(…, REG_EXTENDED | REG_NEWLINE)` — and memoised per pattern, since a
/// run over a thousand files of one language would otherwise compile the same text a
/// thousand times.
///
/// `None` whenever the driver regex cannot be reached at all: no `--word-diff`, or a
/// `--word-diff-regex`/`--color-words=<re>` on the command line, which is the state
/// in which git never calls `userdiff_word_regex()` and therefore never notices that
/// the driver's pattern would not have compiled.
///
/// `die(_("invalid regular expression: %s"))` (diff.c:2358) is the refusal.
pub(super) fn driver_word_regex(
    cache: &mut std::collections::HashMap<String, std::sync::Arc<diff_color::WordRegex>>,
    one: Option<&crate::userdiff::Driver>,
    two: Option<&crate::userdiff::Driver>,
    want: bool,
) -> std::result::Result<Option<std::sync::Arc<diff_color::WordRegex>>, String> {
    if !want {
        return Ok(None);
    }
    let Some(pat) = [one, two].into_iter().flatten().find_map(|d| d.settings.word_regex.as_deref()) else {
        return Ok(None);
    };
    if let Some(hit) = cache.get(pat) {
        return Ok(Some(hit.clone()));
    }
    let re = std::sync::Arc::new(
        diff_color::compile_word_regex(pat)
            .map_err(|_| format!("invalid regular expression: {pat}"))?,
    );
    cache.insert(pat.to_string(), re.clone());
    Ok(Some(re))
}

impl Delta {
    fn new_kind(&self) -> Option<EntryKind> {
        match self.new {
            NewSide::Absent => None,
            NewSide::Blob(_, k) | NewSide::Worktree(k) => Some(k),
        }
    }

    /// [`Delta::path`] before `--relative` shortened it.
    fn full_path(&self) -> &BString {
        self.unstripped.as_ref().map_or(&self.path, |(path, _)| path)
    }

    /// [`Delta::old_path`] before `--relative` shortened it.
    fn full_old_path(&self) -> &BString {
        match &self.unstripped {
            Some((path, src)) => src.as_ref().unwrap_or(path),
            None => self.old_path(),
        }
    }

    /// The pre-image path: the rename/copy source when there is one, else [`Delta::path`].
    fn old_path(&self) -> &BString {
        self.src_path.as_ref().unwrap_or(&self.path)
    }

    /// `DIFF_FILE_VALID(p->two)`: whether the pair has a post-image at all, which is
    /// what `show_dirstat()` tests before charging a deletion's whole size as damage.
    fn new_valid(&self) -> bool {
        !matches!(self.new, NewSide::Absent)
    }

    /// `p->one->oid_valid && p->two->oid_valid && oideq(&p->one->oid, &p->two->oid)`,
    /// the first thing `show_dirstat()` (diff.c:3390-3399) asks of a pair:
    ///
    /// ```c
    /// if (p->one->oid_valid && p->two->oid_valid &&
    ///     oideq(&p->one->oid, &p->two->oid)) {
    ///         damage = 0;
    ///         goto found_damage;
    /// }
    /// ```
    ///
    /// It sits *above* the `dirstat_by_file` branch, so a pure rename or a mode-only
    /// change contributes zero damage to `--dirstat` and `--dirstat-by-file` alike;
    /// `conclude_dirstat()`'s `if (!changed)` and `gather_dirstat()`'s `if
    /// (sum_changes)` then keep such a directory out of the report entirely, even at
    /// a zero cut-off. A worktree-backed side has no valid id, which is why both
    /// `old_worktree` and `NewSide::Worktree` answer `false` here.
    fn dirstat_oid_unchanged(&self) -> bool {
        if self.old_worktree {
            return false;
        }
        let (Some((old, _)), NewSide::Blob(new, _)) = (self.old.as_ref(), &self.new) else {
            return false;
        };
        old == new
    }

    /// Whether the pair's two filespecs name different files, which is a weaker
    /// question than [`Delta::renamed`] and the one the name-printing formats ask.
    ///
    /// `diff_flush_stat()` derives the diffstat's `is_renamed` from the paths alone
    /// — `other = strcmp(name, p->two->path) ? p->two->path : NULL`, and
    /// `diffstat_add()` (diff.c:2474-2477) sets the flag for a non-NULL `other` —
    /// and `diff_flush_raw()` (diff.c:5859) prints `p->one->path` for any pair whose
    /// pre-image has a mode. Every pair a tree, index or worktree walk produces has
    /// one path, so this and `renamed()` agree there; they part company on the pair
    /// `builtin_diff_blobs()` queues from two operands that named different files
    /// without any rename having been detected.
    fn two_names(&self) -> bool {
        self.old_path() != &self.path
    }

    /// `true` for a rename or copy, i.e. a pair whose two sides have different paths.
    fn renamed(&self) -> bool {
        matches!(self.status, b'R' | b'C')
    }

    /// git's `complete_rewrite`: a `-B` break that survived as a modification, which
    /// renders as a whole-file replacement rather than a hunk-by-hunk diff.
    fn complete_rewrite(&self) -> bool {
        self.status == b'M' && self.score != 0
    }

    fn plain(path: BString, old: Option<(ObjectId, EntryKind)>, new: NewSide) -> Self {
        Delta {
            path,
            old,
            new,
            old_worktree: false,
            unmerged: false,
            src_path: None,
            score: 0,
            status: 0,
            new_id: None,
            old_raw_id: None,
            old_dirty_submodule: 0,
            dirty_submodule: 0,
            new_commit: None,
            drivers: PairDrivers::default(),
            textconv: None,
            unstripped: None,
            populated: false,
            judged: (false, false),
        }
    }

    /// `run_diff()` (diff.c:5052): both sides are valid and their `S_IFMT` bits
    /// differ, so the patch formats render the pair as a deletion followed by a
    /// creation. A permission-only change (`100644` → `100755`) is *not* one: both
    /// modes are `S_IFREG`, and git keeps that as a single `old mode`/`new mode`
    /// section.
    fn type_changed(&self) -> bool {
        !self.unmerged
            && match (self.old, self.new_kind()) {
                (Some((_, ok)), Some(nk)) => ifmt_class(ok) != ifmt_class(nk),
                _ => false,
            }
    }

    /// `builtin_diff()`'s submodule branch (diff.c:3870): both sides are either
    /// absent or a gitlink, and the pair is not the phoney one a `--stat`-only run
    /// queues. Such a pair renders from the submodule's own repository under
    /// `--submodule=log` / `--submodule=diff` instead of as a blob diff.
    fn is_submodule_pair(&self) -> bool {
        let old_ok = match self.old {
            None => true,
            Some((_, k)) => k == EntryKind::Commit,
        };
        let new_ok = match self.new {
            NewSide::Absent => true,
            NewSide::Blob(_, k) | NewSide::Worktree(k) => k == EntryKind::Commit,
        };
        old_ok && new_ok && (self.old.is_some() || self.new_valid())
    }
}

/// `is_submodule_ignored()` (diff.c:7572-7583): whether a gitlink pair is dropped
/// before `diffcore_std()` ever sees it.
///
/// ```c
/// static int is_submodule_ignored(const char *path, struct diff_options *options)
/// {
///         int ignored = 0;
///         struct diff_flags orig_flags = options->flags;
///         if (!options->flags.override_submodule_config)
///                 set_diffopt_flags_from_submodule_config(options, path);
///         if (options->flags.ignore_submodules)
///                 ignored = 1;
///         options->flags = orig_flags;
///         return ignored;
/// }
/// ```
///
/// The per-path half is `set_diffopt_flags_from_submodule_config()`
/// (submodule.c:180-200): it finds the submodule whose `.gitmodules` `path` is this
/// one, reads `submodule.<name>.ignore` from the superproject config and falls back
/// to the `.gitmodules` value, and feeds whichever it found back through
/// `handle_ignore_submodules_arg()`. A submodule with no `ignore` anywhere leaves
/// the flags exactly as the command line and `diff.ignoreSubmodules` set them.
#[derive(Clone, Default)]
pub(crate) struct SubmoduleIgnore {
    /// `options->flags.ignore_submodules`, as `diff.ignoreSubmodules` and
    /// `--ignore-submodules[=<when>]` left it. Only `all` raises it.
    default_all: bool,
    /// `options->flags.override_submodule_config`, which only the command-line flag
    /// sets — and which makes the whole `.gitmodules` lookup below never happen.
    overridden: bool,
    /// `options->flags.ignore_dirty_submodules`, which only `dirty` raises
    /// (`handle_ignore_submodules_arg()`, submodule.c:441-442). It keeps
    /// `match_stat_with_submodule()` (diff-lib.c:101-104) from asking
    /// `is_submodule_modified()` at all, so a gitlink whose `HEAD` did not move is
    /// no change and one that moved carries no `-dirty`; and it cancels the
    /// worktree dirtiness probe of [`submodule_probe_warnings`].
    ignore_dirty: bool,
    /// `options->flags.ignore_submodule_set`: some `handle_ignore_submodules_arg()`
    /// call, from `diff.ignoreSubmodules` or the command line, has run. Until one
    /// does, `repo_diff_setup()` (diff.c:5148-5149) raises
    /// `ignore_untracked_in_submodules`.
    ignore_set: bool,
    /// `options->flags.ignore_untracked_in_submodules` as an explicit `untracked`
    /// left it (submodule.c:439-440).
    ignore_untracked: bool,
    /// Each `.gitmodules` path whose submodule names an `ignore` value, and whether
    /// that value is `all`. A path absent here is a submodule that names none.
    per_path: std::sync::OnceLock<std::collections::HashMap<BString, bool>>,
}

impl SubmoduleIgnore {
    /// What `repo_diff_setup()` copies out of `default_diff_options`: the flags
    /// `diff.ignoreSubmodules` left there (diff.c:448-451), which do *not* include
    /// `override_submodule_config`.
    pub(crate) fn from_config(repo: &gix::Repository) -> Self {
        let mut ignore = Self::default();
        if let Some(when) = repo.config_snapshot().string("diff.ignoreSubmodules") {
            ignore.set(&when.to_str_lossy());
        }
        ignore
    }

    /// `handle_ignore_submodules_arg()` (submodule.c:429-451): every call lowers the three flags
    /// before raising the one the word names. `false` for a word it does not know.
    fn set(&mut self, when: &str) -> bool {
        self.ignore_set = true;
        self.default_all = when == "all";
        self.ignore_dirty = when == "dirty";
        self.ignore_untracked = when == "untracked";
        matches!(when, "all" | "dirty" | "untracked" | "none")
    }

    /// `--ignore-submodules[=<when>]` (`diff_opt_ignore_submodules()`, diff.c:5773-5787), whose
    /// bare form is `all`; the error is the `die()` of an unknown word.
    pub(crate) fn set_option(&mut self, when: Option<&str>) -> std::result::Result<(), String> {
        self.overridden = true;
        let when = when.unwrap_or("all");
        match self.set(when) {
            true => Ok(()),
            false => Err(format!("bad --ignore-submodules argument: {when}")),
        }
    }

    /// Whether `diff_queue_addremove()` or `diff_queue_change()` (diff.c:7590, 7643-7645) refuses
    /// the gitlink pair at `path`, reading `.gitmodules` for the first one asked about.
    pub(crate) fn drops_gitlink(&self, repo: &gix::Repository, path: &gix::bstr::BStr) -> Result<bool> {
        if !self.overridden && self.per_path.get().is_none() {
            if let Some(message) = bad_gitmodules_line(repo) {
                return Err(crate::fatal::die(message));
            }
            self.load_per_path(repo);
        }
        Ok(self.ignored(&path.to_owned()))
    }

    /// Read `.gitmodules` once, the way `repo_read_gitmodules()` does lazily on the
    /// first gitlink. Skipped entirely under `override_submodule_config`, which is
    /// what keeps `git diff --ignore-submodules=none` from touching the file at all.
    fn load(&mut self, repo: &gix::Repository, deltas: &[Delta]) -> Option<ExitCode> {
        if self.overridden {
            return None;
        }
        // `repo_read_gitmodules()` is reached from `submodule_from_path()`, which
        // `is_submodule_ignored()` calls for a gitlink pair and for nothing else —
        // so a repository whose diff holds no gitlink never opens the file, and a
        // `.gitmodules` git cannot read is not an error there.
        if !deltas.iter().any(Self::queued_as_gitlink) {
            return None;
        }
        if let Some(message) = bad_gitmodules_line(repo) {
            eprintln!("fatal: {message}");
            return Some(ExitCode::from(128));
        }
        self.load_per_path(repo);
        None
    }

    /// The per-path half of `set_diffopt_flags_from_submodule_config()`
    /// (submodule.c:180-200) on its own: `submodule.<name>.ignore` from the
    /// superproject config, falling back to the `.gitmodules` value.
    ///
    /// Split out of [`Self::load`] because the worktree dirtiness probe consults the
    /// same setting for gitlinks that produced no pair at all, which is a set
    /// [`Self::load`]'s own gates (it runs only for a queued gitlink, and raises
    /// `.gitmodules`' parse failure) deliberately does not cover.
    fn load_per_path(&self, repo: &gix::Repository) {
        let mut per_path = std::collections::HashMap::new();
        let subs = repo.submodules().ok().flatten().into_iter().flatten();
        let snap = repo.config_snapshot();
        for sub in subs {
            let Ok(path) = sub.path() else { continue };
            let key = format!("submodule.{}.ignore", sub.name());
            let ignore = match snap.string(key.as_str()) {
                Some(v) => v.as_bstr() == "all",
                None => match sub.ignore() {
                    Ok(Some(v)) => v == gix::submodule::config::Ignore::All,
                    _ => continue,
                },
            };
            per_path.insert(path.into(), ignore);
        }
        let _ = self.per_path.set(per_path);
    }

    fn ignored(&self, path: &BString) -> bool {
        if self.overridden {
            return self.default_all;
        }
        self.per_path.get().and_then(|m| m.get(path)).copied().unwrap_or(self.default_all)
    }

    /// How the index↔worktree walk judges a gitlink: the flag word
    /// `match_stat_with_submodule()` (diff-lib.c:93-104) sees, with
    /// `set_diffopt_flags_from_submodule_config()` (submodule.c:180-200) applying
    /// `submodule.<name>.ignore` per path unless the command line overrode it.
    fn status_mode(&self) -> gix::status::Submodule {
        use gix::submodule::config::Ignore;
        let ignore = if self.default_all {
            Ignore::All
        } else if self.ignore_dirty {
            Ignore::Dirty
        } else if self.ignore_untracked || !self.ignore_set {
            Ignore::Untracked
        } else {
            Ignore::None
        };
        if self.overridden {
            gix::status::Submodule::Given { ignore, check_dirty: false }
        } else {
            gix::status::Submodule::PerSubmoduleOr {
                fallback: ignore,
                check_dirty: false,
            }
        }
    }

    /// Whether `is_submodule_ignored()` is consulted for this pair at all: the two
    /// shapes whose `S_ISGITLINK` test in `diff_queue_addremove()` (diff.c:7610) and
    /// `diff_queue_change()` (diff.c:7663-7664) passes.
    fn queued_as_gitlink(d: &Delta) -> bool {
        let old_gitlink = matches!(d.old, Some((_, EntryKind::Commit)));
        let new_gitlink = match d.new {
            NewSide::Absent => false,
            NewSide::Blob(_, k) | NewSide::Worktree(k) => k == EntryKind::Commit,
        };
        match (d.old.is_some(), matches!(d.new, NewSide::Absent)) {
            // `diff_queue_addremove()`: one mode, and it is the surviving side.
            (false, false) => new_gitlink,
            (true, true) => old_gitlink,
            // `diff_queue_change()` wants *both*.
            _ => old_gitlink && new_gitlink,
        }
    }

    /// Whether this pair is one git refuses to queue.
    fn drops(&self, d: &Delta) -> bool {
        Self::queued_as_gitlink(d) && self.ignored(&d.path)
    }
}

/// `config_from_gitmodules()` (submodule-config.c:784-808) hands the worktree `.gitmodules` to the
/// ordinary config reader, named by `repo_worktree_path()` — an absolute path. A line the parser
/// refuses is therefore `git_parse_source()`'s own `die("bad config line %d in file %s")`, raised
/// in the middle of the diff.
fn bad_gitmodules_line(repo: &gix::Repository) -> Option<String> {
    let file = repo.workdir()?.join(".gitmodules");
    let line = crate::config::first_bad_config_line(&std::fs::read(&file).ok()?)?;
    // `repo_worktree_path()` builds `repo->worktree` + `/.gitmodules`, and `repo->worktree` is the
    // resolved absolute path setup left behind — not the relative `.` discovery walked from.
    let shown = std::fs::canonicalize(&file).unwrap_or(file);
    Some(format!("bad config line {line} in file {}", shown.display()))
}

/// `external_diff()` (diff.c:5026): the program every pair goes to unless its own
/// driver names one. `GIT_EXTERNAL_DIFF` first — kept even when it is the empty
/// string, which `xstrdup_or_null()` does not turn into NULL — and `diff.external`
/// with `diff.trustExitCode` second.
///
/// `git_diff_ui_config()` owns the two configuration keys, so only the porcelains
/// (`diff`, `log`, `show`) read them; the plumbing verbs see the environment alone.
pub(crate) fn external_diff_program(
    repo: &gix::Repository,
) -> Result<Option<super::diff_pairs::ExternalDiff>> {
    if let Some(env) = super::diff_pairs::external_diff_env().map_err(crate::fatal::die)? {
        return Ok(Some(env));
    }
    let snapshot = repo.config_snapshot();
    let Some(cmd) = snapshot.string("diff.external") else {
        return Ok(None);
    };
    Ok(Some(super::diff_pairs::ExternalDiff {
        cmd: cmd.to_string(),
        trust_exit_code: snapshot.boolean("diff.trustExitCode").unwrap_or(false),
    }))
}

/// `run_diff_cmd()`'s driver override (diff.c:4952-4956): a pair whose `attr_path`
/// selects a driver configuring `diff.<name>.command` goes to that program in
/// preference to [`external_diff_program`]'s.
fn external_for_pair(
    delta: &Delta,
    env: Option<&super::diff_pairs::ExternalDiff>,
) -> Option<super::diff_pairs::ExternalDiff> {
    if let Some(drv) = &delta.drivers.one {
        if let Some(cmd) = &drv.settings.external {
            return Some(super::diff_pairs::ExternalDiff {
                cmd: cmd.clone(),
                trust_exit_code: drv.settings.trust_exit_code,
            });
        }
    }
    env.cloned()
}

/// This pair as the shared [`super::diff_pairs::run_external_diff`] engine sees it.
///
/// `old_id`/`new_id` are `diff_fill_oid_info()`'s (diff.c:4990), which the caller
/// already has: for a tree pair they are the queue's own ids, and for a worktree side
/// the hash the analysis computed. git fills that hash without raising `oid_valid`,
/// which is why the id can be real while `prepare_temp_file()` still hands the driver
/// the worktree path and names it by the null id.
fn ext_pair(
    delta: &Delta,
    old_id: ObjectId,
    new_id: ObjectId,
    null: ObjectId,
) -> super::diff_pairs::ExtPair {
    let kind = status_char(delta);
    super::diff_pairs::ExtPair {
        old_path: delta.old_path().clone(),
        new_path: delta.path.clone(),
        old_id: if delta.old.is_some() { old_id } else { null },
        new_id: if delta.new_valid() { new_id } else { null },
        old_mode: delta.old.map_or(0, |(_, k)| kind_mode(k)),
        new_mode: delta.new_kind().map_or(0, kind_mode),
        old_oid_valid: !delta.old_worktree,
        new_oid_valid: !matches!(delta.new, NewSide::Worktree(_)),
        kind,
        // `fill_metainfo()` prints `similarity index %d%%` through
        // `similarity_index(p->score)`, so the engine is handed the percentage.
        score: match kind {
            b'C' | b'R' | b'M' => diffcore_rename::similarity_index(delta.score),
            _ => 0,
        },
        dirty: [false, delta.dirty_submodule != 0],
        shown: None,
    }
}

/// The state one command's external-diff invocations share: the gitattributes stack
/// `run_diff_cmd()` resolves `attr_path` through, `external_diff()`'s program, and
/// `o->diff_path_counter`.
///
/// `index_read` is false because this port never populates `r->index` before
/// diffing, which is what `reuse_worktree_file()` requires: measured against git
/// 2.55.0, `GIT_EXTERNAL_DIFF=echo git diff HEAD~1 HEAD` hands the driver two
/// temporary files even when the worktree already holds the post-image byte for
/// byte. A side that has no object at all still reaches the driver as its worktree
/// path, through `prepare_temp_file()`'s `!oid_valid` branch.
pub(crate) fn ext_context<'a, 'repo>(
    drivers: super::diff_pairs::Drivers<'a, 'repo>,
    env: Option<super::diff_pairs::ExternalDiff>,
) -> super::diff_pairs::ExtCtx<'a, 'repo> {
    super::diff_pairs::ExtCtx {
        drivers,
        env,
        counter: std::cell::Cell::new(0),
        index_read: std::cell::Cell::new(false),
        index: std::cell::OnceCell::new(),
    }
}

/// `fill_textconv()` (diff.c:7793) for every queued pair, ahead of the analysis.
///
/// git converts a side inside `builtin_diff()` as the pair is rendered
/// (diff.c:4027-4028). This runs the converters in one pass instead, because
/// [`analyze_all`] fans the pairs across worker threads and a textconv program is an
/// external process that has to be started once per side, in queue order, the way git
/// starts it.
///
/// A pair whose drivers configure no converter is left alone, so the ordinary diff
/// pays nothing for this pass beyond the walk.
///
/// One consequence of converting up front: `die(_("unable to read files to diff"))`
/// arrives before anything has been printed, where git — which converts as it
/// renders — has already flushed whatever preceded the failing pair. Measured
/// against git 2.55.0, `git -c diff.<drv>.textconv=false diff -p --stat` prints the
/// stat block and then the fatal, while this prints the fatal alone. Both exit 128,
/// and a run whose *first* rendered pair is the failing one agrees byte for byte.
///
/// `diff.<driver>.cachetextconv` is honoured: a converted side whose filespec is
/// oid-valid is looked up in, and written back to, the `refs/notes/textconv/<driver>`
/// cache [`super::notes::Cache`] ports.
fn apply_textconv(
    repo: &gix::Repository,
    drivers: &mut DriverCache<'_>,
    deltas: &mut [Delta],
    workdir: Option<&std::path::Path>,
) -> Result<()> {
    // `driver->textconv_cache`: git hangs one off each `struct userdiff_driver`, which
    // is process-global, so a run builds at most one per driver name
    // (`userdiff_get_textconv()`, userdiff.c:432-439).
    let mut caches: std::collections::HashMap<String, super::notes::Cache> =
        std::collections::HashMap::new();
    for d in deltas.iter_mut() {
        // `builtin_diff()` returns from its submodule branches (diff.c:3870-3887)
        // before `get_textconv()` is ever called, and an unmerged pair never reaches
        // `builtin_diff()` at all.
        if d.unmerged || d.is_submodule_pair() {
            continue;
        }
        let one_drv = d.drivers.one.clone();
        let two_drv = d.drivers.two.clone();
        let one = one_drv.as_ref().and_then(|x| x.settings.textconv.clone());
        let two = two_drv.as_ref().and_then(|x| x.settings.textconv.clone());
        if one.is_none() && two.is_none() {
            continue;
        }
        let old_path = d.old_path().clone();
        // `get_textconv()` (diff.c:7745) answers NULL for an invalid filespec, so an
        // addition's pre-image and a deletion's post-image are never converted —
        // `fill_textconv()` then returns the empty string for them.
        let old_img = match (&one, d.old) {
            (Some(pgm), Some((id, _))) => {
                let raw = match d.old_worktree {
                    true => read_worktree_bytes(workdir, &old_path).unwrap_or_default(),
                    false => read_blob(&repo.objects, id)?,
                };
                // `df->oid_valid`: the worktree side of a `git diff` pair reaches
                // `fill_textconv()` with a null id and is never cached.
                let key = (!d.old_worktree).then_some(id);
                cached_textconv(
                    repo,
                    drivers,
                    &mut caches,
                    one_drv.as_deref(),
                    pgm,
                    old_path.as_bstr(),
                    key,
                    &raw,
                )?
            }
            (_, Some((id, _))) => match d.old_worktree {
                true => read_worktree_bytes(workdir, &old_path).unwrap_or_default(),
                false => read_blob(&repo.objects, id)?,
            },
            (_, None) => Vec::new(),
        };
        let new_raw = match &d.new {
            NewSide::Absent => None,
            NewSide::Blob(id, _) => Some((Some(*id), read_blob(&repo.objects, *id)?)),
            NewSide::Worktree(_) => {
                Some((None, read_worktree_bytes(workdir, &d.path).unwrap_or_default()))
            }
        };
        let new_img = match (&two, new_raw) {
            (Some(pgm), Some((key, raw))) => cached_textconv(
                repo,
                drivers,
                &mut caches,
                two_drv.as_deref(),
                pgm,
                d.path.as_bstr(),
                key,
                &raw,
            )?,
            (_, Some((_, raw))) => raw,
            (_, None) => Vec::new(),
        };
        d.textconv = Some((old_img, new_img));
    }
    Ok(())
}

/// `fill_textconv()`'s cache arms around [`run_textconv`] (diff.c:7086-7108):
///
/// ```c
/// if (driver->textconv_cache && df->oid_valid) {
///         *outbuf = notes_cache_get(driver->textconv_cache, &df->oid, &size);
///         if (*outbuf)
///                 return size;
/// }
/// *outbuf = run_textconv(r, driver->textconv, df, &size);
/// if (!*outbuf)
///         die("unable to read files to diff");
/// if (driver->textconv_cache && df->oid_valid) {
///         notes_cache_put(driver->textconv_cache, &df->oid, *outbuf, size);
///         notes_cache_write(driver->textconv_cache);
/// }
/// ```
///
/// `driver->textconv_cache` exists only when the driver set
/// `diff.<name>.cachetextconv` (`textconv_want_cache`, userdiff.c:432), and `key` is
/// `Some` only for an oid-valid filespec — a worktree side is converted afresh every
/// time. The write is best-effort: git ignores the error "as we might be in a
/// readonly repository".
#[allow(clippy::too_many_arguments)]
fn cached_textconv(
    repo: &gix::Repository,
    drivers: &mut DriverCache<'_>,
    caches: &mut std::collections::HashMap<String, super::notes::Cache>,
    driver: Option<&crate::userdiff::Driver>,
    program: &str,
    path: &gix::bstr::BStr,
    key: Option<gix::hash::ObjectId>,
    raw: &[u8],
) -> Result<Vec<u8>> {
    let cache_key = match (driver, key) {
        (Some(drv), Some(_)) if drv.settings.cache_textconv => Some(drv.name.clone()),
        _ => None,
    };
    let Some(name) = cache_key else {
        return run_textconv(drivers, program, path, raw);
    };
    let key = key.expect("cache_key is None without an oid");
    if !caches.contains_key(&name) {
        // `userdiff_get_textconv()` (userdiff.c:436): `textconv/<driver>`, validity
        // string the converter command.
        let cache = super::notes::Cache::init(repo, &format!("textconv/{name}"), program)?;
        caches.insert(name.clone(), cache);
    }
    if let Some(hit) = caches[&name].get(repo, &key) {
        return Ok(hit);
    }
    let out = run_textconv(drivers, program, path, raw)?;
    caches.get_mut(&name).expect("just inserted").put(repo, key, &out);
    Ok(out)
}

/// `run_textconv()` (diff.c:7758): materialise the blob the way `prepare_temp_file()`
/// does — its worktree form, under its own basename in a private directory — run the
/// program over it through the shell, and take its stdout.
///
/// `if (!*outbuf) die(_("unable to read files to diff"))`: a program that could not be
/// started, or that exited non-zero, is fatal.
///
/// One departure: `prepare_temp_file()` hands the program the *worktree file itself*
/// for a side that has no object of its own (`!one->oid_valid`), where this always
/// writes a temporary copy. The bytes agree for every path whose worktree form is its
/// stored form; a path with a smudge filter would have that filter applied twice, and
/// a converter that reads its argument's directory sees the temporary one. No such
/// converter is reachable from the cases this is measured on, and the fix is a second
/// entry point on [`super::cat_file::Textconv`] rather than a change here.
fn run_textconv(
    drivers: &mut DriverCache<'_>,
    program: &str,
    path: &gix::bstr::BStr,
    raw: &[u8],
) -> Result<Vec<u8>> {
    match drivers.run_program(program, path, raw)? {
        Some(text) => Ok(text),
        None => Err(crate::fatal::die("unable to read files to diff")),
    }
}

/// `userdiff_find_by_path()` over the whole queue, plus `xdiff_set_find_func()` once
/// per distinct driver.
///
/// git resolves this inside `run_diff_cmd()` and `builtin_diff()`, per pair, as each
/// one is rendered. Doing it in a single pass here keeps the gitattributes stack and
/// the compiled regexes out of the worker threads [`analyze_all`] fans the pairs
/// across, and compiles each driver's pattern once instead of once per file.
///
/// A pattern that will not compile is `die(_("Invalid regexp to look for hunk header:
/// %s"))`. git raises it when the first pair carrying that driver reaches xdiff, so a
/// pair rendered *before* that one has already printed; this port renders nothing
/// until every pair has been analyzed, so its refusal always arrives with no output.
/// The two agree whenever the offending pair is the first one — measured against git
/// 2.55.0, `git -c diff.markdown.xfuncname='^[' diff HEAD~3 HEAD` over a three-file
/// change prints the fatal and nothing else.
fn resolve_drivers(drivers: &mut DriverCache<'_>, deltas: &mut [Delta]) -> Result<()> {
    for d in deltas.iter_mut() {
        let one_path = d.old_path().clone();
        let one = drivers.for_path(one_path.as_bstr()).map_err(crate::fatal::die)?;
        d.drivers.two = if d.path == one_path {
            one.clone()
        } else {
            drivers.for_path(d.path.as_bstr()).map_err(crate::fatal::die)?
        };
        d.drivers.one = one;
    }
    Ok(())
}

/// The [`crate::userdiff::Lookup`] a command holds for its whole run: one
/// gitattributes stack, one compiled driver per name, and the worktree filter the
/// textconv programs are fed through. Shared by [`resolve_drivers`],
/// [`apply_textconv`] and every commit one `log -p` worker renders.
pub(crate) type DriverCache<'repo> = crate::userdiff::Lookup<'repo>;

/// The two attribute checks a history patch asks per pair: `userdiff_find_by_path()`'s
/// `diff` (userdiff.c:538-547) and `whitespace_rule()`'s `whitespace` (ws.c:84-90).
///
/// Each is a `static struct attr_check` in git, and attr.c builds a check's stack once
/// and keeps it for the whole process (attr.c:910-918, :1186), so a `.gitattributes`
/// is parsed — and anything wrong with it reported — once per check however many
/// commits are shown. A command that renders several commits holds one of these for
/// all of them. Both stacks are built by their first lookup, as `bootstrap_attr_stack()`
/// is reached from the first `git_check_attr()`.
pub(crate) struct AttrChecks<'repo> {
    repo: &'repo gix::Repository,
    drivers: Option<DriverCache<'repo>>,
    ws: Option<WsRules<'repo>>,
    /// Whether `core.bigFileThreshold` is set to something that does not parse.
    bad_threshold: std::cell::OnceCell<bool>,
}

impl<'repo> AttrChecks<'repo> {
    pub(crate) fn new(repo: &'repo gix::Repository) -> Self {
        Self { repo, drivers: None, ws: None, bad_threshold: std::cell::OnceCell::new() }
    }

    pub(crate) fn repo(&self) -> &'repo gix::Repository {
        self.repo
    }

    /// The `die()` of the first `diff_filespec_is_binary()` that asks for a
    /// `core.bigFileThreshold` that does not parse while `delta` is rendered as a patch.
    fn refused_threshold(&self, delta: &Delta, opts: &PatchOpts, r: &Render) -> Result<()> {
        if !self.bad_threshold.get_or_init(|| crate::config::big_file_threshold_refusal(self.repo).is_some()) {
            return Ok(());
        }
        let flush = super::filespec::Flush::Patch {
            rewrite: false,
            text: opts.text,
            loads: r.binary,
            irreversible_delete: opts.irreversible_delete,
        };
        let Some((one, two, flush)) = delta.threshold_pair(opts.allow_textconv, flush) else { return Ok(()) };
        match super::filespec::threshold_refusal_at(self.repo, &one, &two, flush)? {
            Some(message) => Err(crate::fatal::die(message)),
            None => Ok(()),
        }
    }

    /// The `diff` check, with the driver table it resolves names in.
    pub(crate) fn drivers(&mut self) -> Result<&mut DriverCache<'repo>> {
        Ok(match &mut self.drivers {
            Some(drivers) => drivers,
            none => none.insert(DriverCache::new(self.repo)?),
        })
    }

    pub(crate) fn ws_rules(&mut self) -> &mut WsRules<'repo> {
        let repo = self.repo;
        self.ws.get_or_insert_with(|| WsRules::new(repo))
    }
}

/// `whitespace_rule(o->repo->index, name_b)` for a pair `builtin_diff()` takes into its
/// text arm (diff.c:4009-4013), or into `emit_rewrite_diff()` for a `-B` rewrite of two
/// text sides (diff.c:1910-1914), or `None` for a pair that stops before either: an
/// unmerged path, a deletion under `--irreversible-delete` (diff.c:3953-3958) and a
/// binary pair (diff.c:3959-3989) never ask. `name_b` is the post-image name after
/// `strip_prefix()` shortened it for `--relative` (diff.c:5013-5017, 4956), which is
/// what [`Delta::path`] holds.
fn text_arm_ws_rule(
    rules: &mut WsRules<'_>,
    delta: &Delta,
    an: &Analysis,
    r: &Render,
) -> Result<Option<u32>, String> {
    if delta.unmerged || (r.irreversible_delete && matches!(delta.new, NewSide::Absent)) || (an.binary && !r.text) {
        return Ok(None);
    }
    pair_ws_rule(rules, delta.path.as_bstr(), delta.new_kind() == Some(EntryKind::Link)).map(Some)
}

/// `ws_rule = whitespace_rule(o->repo->index, name_b)` and the symlink adjustment that
/// follows it, as `builtin_diff()` (diff.c:4009-4013), `emit_rewrite_diff()`
/// (diff.c:1910-1914) and `builtin_checkdiff()` (diff.c:4276-4281) each write it: every
/// renderer that reaches one of those asks through here, over the one [`WsRules`] its
/// command keeps for the process. The `Err` is `whitespace_rule()`'s `die()`.
pub(crate) fn pair_ws_rule(rules: &mut WsRules<'_>, name_b: &gix::bstr::BStr, new_is_link: bool) -> Result<u32, String> {
    let mut rule = rules.rule(name_b)?;
    // "symlink being an incomplete line is not a news".
    if new_is_link {
        rule &= !diff_color::WS_INCOMPLETE_LINE;
    }
    Ok(rule)
}

/// `must_show_header`: set by `fill_metainfo()` for a copy, a rename and a `-B`
/// rewrite (diff.c:4491), and by `builtin_diff()` for a creation, a deletion and a
/// mode change (diff.c:3613-3627). Without it the header waits for the first hunk line.
fn must_show_header(delta: &Delta) -> bool {
    let mode_changed = matches!((delta.old, delta.new_kind()), (Some((_, ok)), Some(nk)) if ok != nk);
    delta.old.is_none()
        || matches!(delta.new, NewSide::Absent)
        || delta.renamed()
        || delta.complete_rewrite()
        || mode_changed
}

/// How much of a text pair [`render_patch`] wrote `builtin_diff()` has already put out
/// when it asks `whitespace_rule()`: the header, which `must_show_header` emits ahead
/// of the lookup (diff.c:3999-4004), and nothing of the `---`/`+++` lines or the hunks.
/// A lookup that dies leaves exactly that much of the pair behind.
fn header_before_ws_rule(delta: &Delta, rendered: &[u8]) -> usize {
    patch_header_kept(must_show_header(delta), rendered)
}

/// [`header_before_ws_rule`] for a renderer with pair types of its own: of a text pair's
/// rendered patch, the header `builtin_diff()` emits ahead of `whitespace_rule()` when
/// `must_show_header` is set (diff.c:3999-4004), or nothing.
pub(crate) fn patch_header_kept(must_show_header: bool, rendered: &[u8]) -> usize {
    if !must_show_header {
        return 0;
    }
    rendered.windows(5).position(|w| w == b"\n--- ").map_or(rendered.len(), |at| at + 1)
}

/// The `S_IFMT` class of a tree entry mode — what `run_diff()` compares when it
/// decides a pair is a type change (diff.c:5054). `100644` and `100755` are both
/// `S_IFREG` and therefore share a class; a blob, a symlink, a tree and a gitlink
/// each get their own.
fn ifmt_class(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Blob | EntryKind::BlobExecutable => 0,
        EntryKind::Link => 1,
        EntryKind::Tree => 2,
        EntryKind::Commit => 3,
    }
}

/// The two halves `run_diff()` renders for a type change (diff.c:5052): the
/// pre-image against an invalid post-image, then an invalid pre-image against the
/// post-image. git allocates each null filespec with the *other* side's path, but
/// `diffcore_rename` never scores a rename across a type change, so both halves
/// carry the pair's single name.
///
/// Only the patch formats see this. `run_diffstat()` (diff.c:5078) and
/// `diff_flush_raw()` are handed the unsplit pair, which is why `--stat` shows one
/// row and `--raw`/`--name-status` one `T` record.
fn split_type_change(d: &Delta) -> Option<(Delta, Delta)> {
    let old = d.old.filter(|_| d.type_changed())?;
    let deletion = Delta {
        path: d.path.clone(),
        old: Some(old),
        old_worktree: d.old_worktree,
        new: NewSide::Absent,
        unmerged: false,
        src_path: None,
        score: 0,
        status: b'D',
        new_id: None,
        old_raw_id: None,
        old_dirty_submodule: 0,
        dirty_submodule: 0,
        new_commit: None,
        drivers: d.drivers.clone(),
        // The deletion half's post-image is git's invalid filespec, which
        // `fill_textconv()` renders as nothing at all.
        textconv: d.textconv.as_ref().map(|(o, _)| (o.clone(), Vec::new())),
        unstripped: d.unstripped.clone(),
        populated: d.populated,
        judged: d.judged,
    };
    let creation = Delta {
        path: d.path.clone(),
        old: None,
        old_worktree: false,
        new: match d.new {
            NewSide::Absent => return None,
            NewSide::Blob(id, k) => NewSide::Blob(id, k),
            NewSide::Worktree(k) => NewSide::Worktree(k),
        },
        unmerged: false,
        src_path: None,
        score: 0,
        status: b'A',
        new_id: d.new_id,
        old_raw_id: None,
        old_dirty_submodule: 0,
        dirty_submodule: d.dirty_submodule,
        new_commit: d.new_commit,
        drivers: d.drivers.clone(),
        textconv: d.textconv.as_ref().map(|(_, n)| (Vec::new(), n.clone())),
        unstripped: d.unstripped.clone(),
        populated: d.populated,
        judged: d.judged,
    };
    Some((deletion, creation))
}

/// Per-delta blob analysis: the new-side object id plus line counts and the
/// rendered hunks (only computed when a patch is actually requested).
struct Analysis {
    /// The pre-image id the `index` line prints. Normally [`Delta::old`]'s own id,
    /// but a worktree-backed pre-image ([`Delta::old_worktree`]) has none until its
    /// content is hashed, which is what `diff_populate_filespec()` does for git.
    old_id: ObjectId,
    new_id: ObjectId,
    added: u32,
    deleted: u32,
    binary: bool,
    /// `None` when the two sides are byte-identical (e.g. a pure mode change).
    hunks: Option<Vec<u8>>,
    /// `check_blank_at_eof()`: where the run of blank lines the change lengthened
    /// begins in the pre- and post-image. `(0, 0)` switches the check off.
    blank_at_eof: (usize, usize),
    /// `show_dirstat()`'s per-file damage in its default (content) mode: how many
    /// bytes of this file the change touched, from `diffcore_count_changes()`.
    /// Computed only when `--dirstat` asked for it, since it costs a second pass
    /// over both images — and for a binary pair, a read of both blobs.
    damage: u64,
    /// The pre- and post-images of a binary pair, kept only when `--binary` will
    /// turn them into a `GIT binary patch`. The blob pipeline withholds the data
    /// for a binary pair, so this is a deliberate second read and is skipped
    /// whenever the payload is not going to be emitted.
    images: Option<(Vec<u8>, Vec<u8>)>,
}

/// `diff_opt_parse()`'s short options (`parseopts[]`, diff.c:6041-6300), the
/// table every verb that ends in `setup_revisions()` shares.
///
/// `-U`, `-X`, `-B`, `-M` and `-C` carry `PARSE_OPT_OPTARG`, so their value is
/// only ever the rest of the word — `git diff -Mp` is `error: invalid argument
/// to find-renames`, not `-M` followed by `-p`. `-l` (`OPT_INTEGER`), `-I`,
/// `-S`, `-G` and `-O` (`OPT_FILENAME`) require one, so each swallows the rest
/// of the word or takes the next: `git diff -U3p` is `error: --unified expects
/// a numerical value`.
/// It holds no `h`: `diff_opt_parse()` is reached with the command's own
/// `parse_options()` already past, so a mid-clump `-h` is nothing to it —
/// `git show -ph` is `fatal: unrecognized argument: -h`, not the usage block.
pub(crate) const DIFF_SHORT_OPTS: crate::parseopt::Shorts<'static> = crate::parseopt::Shorts {
    flags: "psuWDwbaRz",
    values: "lIOSG",
    optargs: "UXBMC",
    number: false,
};

/// [`DIFF_SHORT_OPTS`] with `h`, for `cmd_diff()`, which has no option table of
/// its own: `parse_options()`' `internal_help` is still live when the diff
/// table is read, so `git diff -ph` prints the usage block.
const SHORT_OPTS: crate::parseopt::Shorts<'static> =
    crate::parseopt::Shorts { flags: "psuWDwbaRzh", ..DIFF_SHORT_OPTS };

// ---------------------------------------------------------------------------
// entry point
// ---------------------------------------------------------------------------

/// `cmd_diff()`, whose last act before it returns the result code is
///
/// ```c
/// result = diff_result_code(&rev);
/// if (1 < rev.diffopt.skip_stat_unmatch)
///         refresh_index_quietly();
/// ```
///
/// (builtin/diff.c:648-650): a diff that dropped at least one pair as dirty only in
/// its stat data writes the refreshed stat data back, so the next command need not
/// read those files again. A `die()` on the way exits before it.
pub fn diff(args: &[String]) -> Result<ExitCode> {
    let mut refresh = None;
    let code = cmd_diff(args, &mut refresh)?;
    if let Some(repo) = refresh {
        refresh_index_quietly(&repo)?;
    }
    Ok(code)
}

/// `refresh_index_quietly()` (builtin/diff.c:237-250):
///
/// ```c
/// fd = repo_hold_locked_index(the_repository, &lock_file, 0);
/// if (fd < 0)
///         return;
/// discard_index(the_repository->index);
/// repo_read_index(the_repository);
/// refresh_index(the_repository->index, REFRESH_QUIET|REFRESH_UNMERGED, NULL, NULL, NULL);
/// repo_update_index_if_able(the_repository, &lock_file);
/// ```
///
/// The lock is taken without `LOCK_DIE_ON_ERROR`, so an index another process holds
/// costs the refresh and nothing else. The re-read, the whole-index refresh and the
/// conditional write are `git status`'s own [`super::status::update_index_if_able`]
/// with no pathspec and no untracked walk: it writes when the refresh moved stat
/// data, when `tweak_split_index()` / `tweak_untracked_cache()` changed the shape on
/// the read, or when an entry is racily clean, and only if the index on disk is
/// still the one it read.
fn refresh_index_quietly(repo: &gix::Repository) -> Result<()> {
    // `discard_index()` and the re-read leave an `index_state` whose sparse patterns nothing
    // has loaded (read-cache.c:2455-2474, dir.c:1557-1574).
    crate::unpack_sparse::fresh_index();
    super::status::refresh_and_update_index_if_able(repo, false).map(|_| ())
}

/// `diffcore_skip_stat_unmatch()` (diff.c:7376-7399) over
/// `diff_filespec_check_stat_unmatch()` (diff.c:7337-7374): drop every pair that
/// reached the queue only because its worktree side's stat data moved, and return
/// how many were dropped.
///
/// ```c
/// if (!DIFF_FILE_VALID(p->one) ||                 /* (1) */
///     !DIFF_FILE_VALID(p->two) ||
///     (p->one->oid_valid && p->two->oid_valid) ||
///     (p->one->mode != p->two->mode) ||
///     diff_populate_filespec(r, p->one, &dpf_options) ||
///     diff_populate_filespec(r, p->two, &dpf_options) ||
///     (p->one->size != p->two->size) ||
///     !diff_filespec_is_identical(r, p->one, p->two)) /* (2) */
///         p->skip_stat_unmatch_result = 1;
/// ```
///
/// A pair that gets as far as `diff_populate_filespec()` of its worktree side reads
/// the file through `convert_to_git()` — `would_convert_to_git()` defeats the size-only
/// shortcut (diff.c:4536-4543) — under `global_conv_flags_eol` demoted from `DIE` to
/// `WARN` (diff.c:4483-4489), so `core.safecrlf` warns here, once per file, and never
/// dies; the pair keeps that data ([`Delta::populated`]). Comparing the converted
/// content's blob id is `diff_filespec_is_identical()`'s byte comparison. A file the
/// read cannot open keeps its pair (`err_empty`). A gitlink's image is `Subproject
/// commit <oid>[-dirty]` (`diff_populate_gitlink()`), equal only when the checked-out
/// commit is the recorded one and nothing is dirty.
///
/// The queue is walked in path order, which is the order `run_diff_files()` and
/// `unpack_trees()` queue in. `quick_quit` is `diff_can_quit_early()` stopping the walk
/// at the first pair that sets `has_changes` (diff-lib.c:135-136, :550-553): every
/// pair behind it was never queued, so it is neither read nor counted.
fn skip_stat_unmatch(repo: &gix::Repository, deltas: &mut Vec<Delta>, quick_quit: bool) -> Result<usize> {
    deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));
    let Some(workdir) = repo.workdir().map(|p| p.to_owned()) else {
        return Ok(0);
    };
    let hash_kind = repo.object_hash();
    let mut filter: Option<super::convert_to_git::WorktreeFilter> = None;
    let mut skipped = 0;
    let mut kept: Vec<Delta> = Vec::with_capacity(deltas.len());
    for mut d in std::mem::take(deltas) {
        let identical = match (&d.old, &d.new) {
            _ if d.unmerged || d.old_worktree => false,
            (Some((old_id, old_kind)), NewSide::Worktree(new_kind)) if old_kind == new_kind => match new_kind {
                EntryKind::Commit => d.new_commit == Some(*old_id) && d.dirty_submodule == 0,
                EntryKind::Tree => false,
                _ => {
                    let path = workdir.join(gix::path::from_bstr(d.path.as_bstr()));
                    let bytes = match std::fs::symlink_metadata(&path) {
                        Ok(md) if md.is_symlink() => {
                            std::fs::read_link(&path).ok().map(|t| gix::path::into_bstr(t).into_owned().into())
                        }
                        Ok(md) if md.len() == 0 => Some(Vec::new()),
                        Ok(_) => match std::fs::read(&path) {
                            Ok(raw) => {
                                let f = match &mut filter {
                                    Some(f) => f,
                                    none => none.insert(super::convert_to_git::WorktreeFilter::for_diff(repo)?),
                                };
                                d.populated = true;
                                // `convert_to_git(r->index, ...)` (diff.c:4483-4495): its attribute
                                // lookup reads `.gitattributes`, and the sparse patterns, from the index.
                                crate::unpack_sparse::convert_attrs(
                                    repo,
                                    d.path.as_bstr(),
                                    crate::unpack_sparse::Istate::Current,
                                    crate::unpack_sparse::Direction::Checkin,
                                );
                                f.convert(repo, &gix::path::from_bstr(d.path.as_bstr()), &raw)
                                    .map_err(|e| anyhow::anyhow!(e.to_string()))
                                    .map(Some)?
                            }
                            Err(_) => None,
                        },
                        Err(_) => None,
                    };
                    // `diff_filespec_is_identical()` loads both sides once their sizes agree.
                    if bytes.as_ref().is_some_and(|b| repo.find_header(*old_id).is_ok_and(|h| h.size() == b.len() as u64)) {
                        d.judged = (true, true);
                    }
                    match bytes {
                        Some(bytes) => gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, &bytes)? == *old_id,
                        None => false,
                    }
                }
            },
            _ => false,
        };
        if identical {
            skipped += 1;
            continue;
        }
        // `diff_unmerge()` (diff.c:7722-7736) queues the `U` pair without touching
        // `has_changes`; `diff_change()` and `diff_addremove()` set it.
        let sets_has_changes = !d.unmerged;
        kept.push(d);
        if quick_quit && sets_has_changes {
            break;
        }
    }
    *deltas = kept;
    Ok(skipped)
}

fn cmd_diff(args: &[String], refresh: &mut Option<gix::Repository>) -> Result<ExitCode> {
    // `builtin_diff()` splits before anything else: `--no-index` compares two paths
    // on disk and needs no repository, so it cannot wait for discovery below.
    //
    // ```c
    // for (i = 1; i < argc; i++) {
    //         if (!strcmp(argv[i], "--")) { i++; break; }
    //         if (!strcmp(argv[i], "--no-index")) no_index = DIFF_NO_INDEX_EXPLICIT;
    //         if (argv[i][0] != '-') break;
    // }
    // ```
    //
    // (builtin/diff.c:438-446.) The scan stops at the first non-option, so a
    // `--no-index` written behind a revision is not the explicit form: `git diff
    // HEAD --cached --no-index` is an ordinary diff that goes on to set up the
    // repository (and die on a broken `.git/config`) rather than the no-index
    // parser's `unknown option `cached'`.
    let explicit_no_index = args
        .iter()
        .take_while(|a| *a != "--")
        .scan(false, |stop, a| {
            if *stop {
                return None;
            }
            *stop = !a.starts_with('-');
            Some(a)
        })
        .any(|a| a == "--no-index");
    if explicit_no_index {
        return super::diff_no_index::run(args);
    }
    let mut cached = false;
    // `--merge-base`, read by `builtin_diff_index()` and `builtin_diff_tree()`.
    let mut merge_base = false;
    // `revs->max_count`, as `--base`/`--ours`/`--theirs` set it. `None` is git's
    // `-1`: stage 2 is compared and the combined diff is free.
    let mut unmerged_stage: Option<u8> = None;
    let mut ctx: u32 = 3;
    let mut ws = Whitespace::Keep;
    let mut fmt: u32 = 0;
    let mut trailing_paths: Vec<String> = Vec::new();
    let mut after_dashdash = false;
    // `setup_revisions()`'s `seen_end_of_options` (revision.c:3049).
    let mut seen_end_of_options = false;
    // `setup_revisions()`'s `seen_dashdash`, established by a scan of the whole
    // argument vector before anything is resolved — so it is already in force
    // for the arguments standing in front of the separator.
    let seen_dashdash = args.iter().any(|a| a == "--");

    // Formatting / behavior options resolved below.
    let mut reverse = false;
    let mut z = false;
    let mut full_index = false;
    let mut binary = false;
    let mut want_exit_code = false;
    let mut quiet = false;
    // `--relative[=<path>]`: `flags.relative_name`, and the last `<path>` given, which
    // replaces the cwd prefix `repo_init_revisions()` seeded (`diff_opt_relative()`,
    // diff.c:5884-5893). `--no-relative` clears only the flag.
    let mut relative_name = false;
    let mut relative_arg: Option<String> = None;
    // `--check`: `DIFF_FORMAT_CHECKDIFF`.
    let mut check = false;
    // `options->a_prefix` / `options->b_prefix`, which `diff_setup()` leaves NULL
    // when `diff.mnemonicPrefix` is on so that the comparison the command actually
    // runs can name them (diff.c:5149-5153). `None` is that NULL; anything that
    // assigns a prefix — config, a `--*-prefix` flag, or the mnemonic fill below —
    // makes it `Some`, and `diff_set_mnemonic_prefix()` only ever fills a `None`.
    let mut src_prefix: Option<Vec<u8>> = None;
    let mut dst_prefix: Option<Vec<u8>> = None;
    // `static int diff_mnemonic_prefix` (diff.c:69), read by `git_diff_ui_config()`
    // (diff.c:406-409) — the *ui* callback, which is why the plumbing verbs
    // (`diff-files`, `diff-index`, `diff-tree`) ignore the key entirely.
    let mnemonic_prefix;
    // `int diff_auto_refresh_index = 1` (diff.c:68), which `git_diff_ui_config()` sets from
    // `diff.autoRefreshIndex` (diff.c:402-405) and `cmd_diff()` turns into
    // `skip_stat_unmatch` (builtin/diff.c:525).
    let mut auto_refresh_index = true;
    // `--line-prefix=<s>`: prepended to every emitted line (`diff_line_prefix()`).
    let mut line_prefix: Vec<u8> = Vec::new();
    // `--compact-summary`: annotate `--stat` names with create/delete/mode info.
    let mut compact_summary = false;
    let mut func_context = false;
    // `cmd_diff()` (builtin/diff.c:635) sets `flags.allow_textconv` before the option
    // parse, so `git diff` converts by default and only `--no-textconv` stops it.
    let mut allow_textconv = true;
    // `flags.allow_external`, raised beside it: `git diff` runs an external driver by
    // default where `log`/`show` need `--ext-diff` to ask for one.
    let mut allow_external = true;
    // The `xdiff` knobs fed to [`super::diff_pairs::emit_unified`]: `xpp.flags`'
    // `XDF_IGNORE_BLANK_LINES`, `xpp.ignore_regex` (`-I<re>`),
    // `xecfg.interhunkctxlen` and `DIFF_OPT_TEXT`.
    let mut ignore = IgnoreOpts::default();
    // `-D`/`--irreversible-delete` (`diff_opt_irreversible_delete`): a deletion emits
    // its header and stops.
    let mut irreversible_delete = false;
    // `--skip-to=<p>` / `--rotate-to=<p>` (`diffcore_rotate`): where the queue is
    // re-anchored, and which of the two it is. The last one on the line wins.
    let mut skip_or_rotate: Option<(bool, BString)> = None;
    // `--output=<file>` (`diff_opt_output`): git's `xfopen(arg, "w")`, so the file is
    // created and truncated during the option scan and every rendered byte goes there
    // instead of to stdout.
    let mut output_file: Option<std::fs::File> = None;
    // `revs.diffopt.flags.ita_invisible_in_index`, which `cmd_diff()` sets before
    // its option scan: an `add -N` entry is a *creation* to the index-vs-worktree
    // walk rather than a modification of the empty blob it stands in for.
    let mut ita_invisible = true;
    // `flags.ignore_submodules` / `flags.override_submodule_config`, which
    // `is_submodule_ignored()` (diff.c:7572-7583) reads for every gitlink pair.
    let mut ignore_submodules = SubmoduleIgnore::default();
    // `--dirstat`'s parameter block (`struct dirstat_opts`), shared with the
    // `diff-files`/`diff-index` port that renders it.
    let mut dirstat = super::diff_files::DirStat::default();
    let mut diff_filter: Option<Vec<u8>> = None;
    let mut algorithm: Option<gix::diff::blob::Algorithm> = None;
    // `diff_options.anchors` — the repeatable `--anchored=<text>` list.
    let mut anchors: Vec<String> = Vec::new();
    // `options->objfind`, the one oidset every `--find-object=<id>` inserts into.
    // Empty means the objfind pickaxe was never requested.
    let mut find_object_ids: Vec<ObjectId> = Vec::new();
    // `DIFF_OPT_PICKAXE_ALL`: with any pickaxe kind set, one matching pair keeps the
    // whole queue. On its own it has no effect on the output and is kept only so
    // `diff_setup_done()`'s objfind conflict can be raised.
    let mut pickaxe_all = false;
    // `revs->dense_combined_merges`: `set_dense_combined()` (`--cc`,
    // `--diff-merges=cc`) raises it and `set_combined()` (`-c`,
    // `--diff-merges=c`) clears it (diff-merges.c:43-54).
    let mut dense_combined = false;
    // `revs->combine_merges` and `revs->combined_all_paths` as `diff_merges_parse_opts()`
    // leaves them (diff-merges.c:117-148): every mode setter starts from `suppress()`,
    // which clears both, so `--combined-all-paths --cc` drops the flag again while
    // `--cc --combined-all-paths` keeps it.
    let mut combine_merges = false;
    let mut combined_all_paths = false;
    // `o->pickaxe` and the `DIFF_PICKAXE_KIND_*` bit, as typed: the kind letter and
    // the raw pattern. Compiled after the scan, since `--pickaxe-regex` may follow
    // the `-S` it promotes and `diff_setup_done()`'s conflicts outrank a bad regex.
    let mut pickaxe_arg: Option<(u8, Vec<u8>)> = None;
    // `DIFF_PICKAXE_REGEX`.
    let mut pickaxe_regex = false;
    // `DIFF_PICKAXE_IGNORE_CASE`, from `-i` / `--regexp-ignore-case`.
    let mut pickaxe_icase = false;
    // `XDF_INDENT_HEURISTIC`, on unless `diff.indentHeuristic` or
    // `--no-indent-heuristic` turns it off (`git_diff_basic_config()` sets
    // `diff_indent_heuristic`, whose default is 1).
    let mut indent_heuristic = true;
    // `-O<file>` / `diff.orderFile` (`diffcore_order`): the queue is reordered so the
    // paths matching an earlier pattern in the file come first.
    let mut order_file: Option<String> = None;
    // Default resolved from `core.abbrev` after repo discovery (see below);
    // `7` is only a placeholder until then. `--abbrev[=<n>]` overrides explicitly.
    let mut abbrev: usize = 7;
    let mut abbrev_explicit = false;
    // `--no-abbrev`: the width `--raw` prints, when it differs from the `index` line.
    let mut raw_abbrev: Option<usize> = None;
    // `diff.algorithm` default, applied after argument parsing so a `--minimal` /
    // `--histogram` / `--diff-algorithm=` flag always wins (git precedence).
    let mut config_algorithm: Option<gix::diff::blob::Algorithm> = None;
    // The `--stat` geometry (`show_stats()`), in git's sentinel encoding.
    // `builtin/diff.c:510` calls `init_diffstat_widths()`, so all three widths
    // start at `-1`: the total is the terminal width and the name/graph columns
    // take `diff.statNameWidth`/`diff.statGraphWidth`, seeded below and then
    // overwritten by an explicit `--stat*` flag (git precedence; a
    // `--stat-name-width=0` flag legitimately overrides a positive config).
    let mut sw = StatWidths::default();
    // `diff.suppressBlankEmpty`: emit an empty context line as `"\n"` rather than
    // the default `" \n"` (`fn_out_consume()`); no CLI flag exists for it.
    let mut suppress_blank_empty = false;
    // `--color[=<when>]` / `--no-color`. `None` leaves the decision to
    // `color.diff` / `diff.color` / `color.ui` and the terminal test.
    let mut color_when: Option<diff_color::ColorWhen> = None;
    // `--ws-error-highlight=<kind>`, seeded from `diff.wsErrorHighlight` once the
    // repository's config is readable, below. git's own starting value is
    // `ws_error_highlight_default = WSEH_NEW` (diff.c), which is what an absent —
    // or, at this point, unreachable — config leaves standing.
    let mut ws_error_highlight: u32 = diff_color::WSEH_NEW;
    // `--color-moved*` / `--word-diff*` / `--color-words`, layered over
    // `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` below.
    let mut move_word = diff_color::MoveWordOpts::default();
    // `options->output_indicators[]` (diff.c:5143-5145), replaced by
    // `--output-indicator-new`/`-old`/`-context`.
    let mut indicators = (b'+', b'-', b' ');
    // The `diffcore_std()` rename/copy/break knobs. `git diff` is a porcelain, so
    // `init_diff_ui_defaults()` has already turned rename detection on by default;
    // `diff.renames` and the `-M`/`-C`/`--no-renames` flags override it below.
    let mut ro = diffcore_rename::Options {
        detect_rename: diffcore_rename::DETECT_RENAME,
        ..Default::default()
    };
    // `diff.renameLimit` (`git_diff_basic_config()`), applied in `diff_setup_done()`
    // only when `-l<n>` did not already set an explicit limit.
    let mut rename_limit_default = diffcore_rename::DEFAULT_RENAME_LIMIT;
    // `--submodule[=<format>]` / `diff.submodule`, seeded from config below.
    let mut submodule_format = SubmoduleFormat::Short;

    // Revisions and pathspecs are classified in a single left-to-right pass, so an
    // invalid option value, an ambiguous positional, and any "too many operands"
    // error surface in git's own argument order — `setup_revisions()` is one pass,
    // and the earliest failing token is the one whose exit code git reports.
    // `setup_git_directory_gently(&nongit)`: with no repository `cmd_diff()`
    // carries on with `nongit` set, and every one of its remaining branches then
    // leads to `diff_no_index()` with `implicit_no_index` — the `die()` at the
    // end of the function is only reachable once that has been ruled out. Any
    // setup failure counts, not just an empty search: a `$GIT_DIR` that names no
    // repository leaves `nongit` set too.
    let mut repo = match crate::setup::discover() {
        Ok(repo) => repo,
        Err(_) => return super::diff_no_index::run_implicit(args),
    };
    // Object-heavy path: give gix the caches it does not enable by default —
    // a decoded-object cache and a git-sized delta-base cache (gix ships a
    // 64-entry linked list; git's core.deltaBaseCacheLimit default is 96MB).
    repo.object_cache_size_if_unset(16 * 1024 * 1024);
    repo.objects.set_pack_cache(|| {
        Box::new(gix::odb::pack::cache::lru::MemoryCappedHashmap::new(96 * 1024 * 1024))
    });

    // `cmd_diff()`'s *implicit* `--no-index` (builtin/diff.c:466-476), the arm that
    // fires inside a repository:
    //
    // ```c
    // for (i = 1; i < argc; i++) {
    //         if (!strcmp(argv[i], "--")) { i++; break; }
    //         if (!strcmp(argv[i], "--no-index")) no_index = DIFF_NO_INDEX_EXPLICIT;
    //         if (argv[i][0] != '-') break;
    // }
    // …
    // if (nongit || ((argc == i + 2) &&
    //                (!path_inside_repo(the_repository, prefix, argv[i]) ||
    //                 !path_inside_repo(the_repository, prefix, argv[i + 1]))))
    //         no_index = DIFF_NO_INDEX_IMPLICIT;
    // ```
    //
    // Exactly two operands, at least one of them naming somewhere outside the
    // worktree: git reads that as "be a colourful `diff(1)`" rather than as a
    // revision pair. The count is of *all* remaining argv entries, `--` included,
    // which is what makes `git diff .. --` the no-index usage block (`..` escapes
    // the worktree, two entries follow the options) while `git diff .. -- a.txt` is
    // three and stays an ordinary diff.
    {
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--" {
                i += 1;
                break;
            }
            if !args[i].starts_with('-') {
                break;
            }
            i += 1;
        }
        if args.len() == i + 2 {
            let prefix = cwd_prefix(&repo);
            let outside = |p: &String| !path_inside_repo(&repo, &prefix, p);
            if outside(&args[i]) || outside(&args[i + 1]) {
                return super::diff_no_index::run_implicit(args);
            }
        }
    }

    // Config-provided defaults, overridden by the CLI flags parsed below (git's
    // precedence: diff.context < -U, diff.srcPrefix/dstPrefix/noPrefix < the
    // corresponding --*-prefix / --no-prefix flags).
    {
        let snap = repo.config_snapshot();
        if let Some(n) = snap.integer("diff.context") {
            if n >= 0 {
                ctx = n as u32;
            }
        }
        // `diff.relative` seeds the very flag `--relative` sets (`options->flags
        // .relative_name = diff_relative`, diff.c:4639), so the config alone both
        // narrows the change list to the current directory and shortens the paths
        // reported. `--no-relative` clears it again.
        if snap.boolean("diff.relative") == Some(true) {
            relative_name = true;
        }
        // `diff_setup()`'s prefix decision, which is the whole of the
        // `diff.mnemonicPrefix` mechanism:
        //
        // ```c
        // if (diff_no_prefix) {
        //         diff_set_noprefix(options);
        // } else if (!diff_mnemonic_prefix) {
        //         diff_set_default_prefix(options);
        // }
        // ```
        //
        // (diff.c:5149-5153, with `diff_set_noprefix()` at 3728-3731 and
        // `diff_set_default_prefix()` at 3733-3737.) Three consequences, each
        // confirmed against stock git 2.55.0:
        //
        //   * `diff.noPrefix` wins over `diff.mnemonicPrefix` — both prefixes
        //     become the empty string and the mnemonic fill, which only writes a
        //     NULL slot, can no longer reach them.
        //   * with `diff.mnemonicPrefix` on and `diff.noPrefix` off, *neither*
        //     prefix is assigned here, so `diff.srcPrefix`/`diff.dstPrefix` are
        //     silently ignored: `git -c diff.mnemonicPrefix=true -c
        //     diff.srcPrefix=S/ diff` prints `i/`, not `S/`.
        //   * without `diff.mnemonicPrefix` nothing changes — the configured
        //     prefixes, or `a/` and `b/`, are installed up front as before.
        mnemonic_prefix = snap.boolean("diff.mnemonicPrefix") == Some(true);
        if let Some(b) = snap.boolean("diff.autoRefreshIndex") {
            auto_refresh_index = b;
        }
        if snap.boolean("diff.noPrefix") == Some(true) {
            src_prefix = Some(Vec::new());
            dst_prefix = Some(Vec::new());
        } else if !mnemonic_prefix {
            src_prefix = Some(
                snap.string("diff.srcPrefix")
                    .map_or_else(|| b"a/".to_vec(), |p| p.into()),
            );
            dst_prefix = Some(
                snap.string("diff.dstPrefix")
                    .map_or_else(|| b"b/".to_vec(), |p| p.into()),
            );
        }
        // `diff.algorithm` names the default algorithm (`git_diff_ui_config()`, which
        // only the porcelain runs — the two plumbing verbs never read it).
        //
        // Only the *value* is read here. An unknown name never reaches this point:
        // git rejects it while loading config, and this port does the same in
        // `crate::diff_config`'s `diff.algorithm` arm, which `dispatch.rs` runs
        // for `diff` before the verb is called — and only ever gets that far when
        // `gix::discover()` succeeded, which is the same condition this block is
        // under. Refusing again here printed the wrong text anyway: it named the
        // *option* (`diff algorithm "bogus" is not available`) where the config
        // reader says `unknown value for config 'diff.algorithm': bogus` followed
        // by a `fatal:` naming the file and line. The no-repository route
        // (`--no-index`, which the gate cannot cover) keeps its own copy of the
        // refusal in [`super::diff_no_index`].
        if let Some(name) = snap.string("diff.algorithm") {
            config_algorithm = super::diff_optval::parse_algorithm_value(&name.to_str_lossy());
        }
        // `diff.indentHeuristic` (`git_diff_basic_config()`): the default landing spot
        // for a slidable hunk. A command-line `--[no-]indent-heuristic` overrides it.
        if let Some(b) = snap.boolean("diff.indentHeuristic") {
            indent_heuristic = b;
        }
        // `diff.interHunkContext` (`git_diff_ui_config()`): `diff_setup()` seeds
        // `options->interhunkcontext` from `diff_interhunk_context_default` before
        // parse-options runs, so `--inter-hunk-context=<n>` simply overwrites it
        // below. A negative value is the config reader's own refusal.
        if let Some(n) = snap.integer("diff.interHunkContext") {
            if n < 0 {
                crate::git_fatal!("bad config variable 'diff.interhunkcontext'");
            }
            ignore.inter_hunk_ctx = n as usize;
        }
        // `diff.orderFile` (`git_diff_ui_config()`): `diff_setup()` seeds
        // `options->orderfile` from it before parse-options runs, so a `-O<file>`
        // on the command line simply overwrites it below.
        if let Some(p) = snap.string("diff.orderFile") {
            order_file = Some(p.to_str_lossy().into_owned());
        }
        // `diff.ignoreSubmodules` (diff.c:448-451) hands the value straight to
        // `handle_ignore_submodules_arg(&default_diff_options, value)`, which
        // `repo_diff_setup()` then copies into every `diff_options`. It does *not*
        // raise `override_submodule_config` — that bit belongs to the command-line
        // flag alone — so a `.gitmodules` `submodule.<name>.ignore` still wins
        // per path. An unparsable value is `crate::diff_config`'s fatal, before
        // this verb runs.
        ignore_submodules = SubmoduleIgnore::from_config(&repo);
        // `diff.dirstat` (diff.c:521-532, inside `git_diff_basic_config()`): the
        // parsed parameters land in `default_diff_options`/`diff_dirstat_permille_
        // default`, which `repo_diff_setup()` copies into every fresh
        // `diff_options` (diff.c:5138,5150) *before* parse-options runs. So the
        // config picks the damage model and the cut-off, and a later
        // `--dirstat=<params>` refines that rather than restarting from git's
        // built-in defaults. The parse errors are not reported again here:
        // `crate::diff_config` already wrote the one `warning()` git writes while
        // the config file is read.
        if let Some(v) = snap.string("diff.dirstat") {
            let _ = super::diff_files::parse_dirstat_params(&v.to_str_lossy(), &mut dirstat);
        }
        // `diff.statNameWidth`/`diff.statGraphWidth` cap the `--stat` name/graph
        // columns (`git_diff_ui_config()` -> `diff_stat_name_width` /
        // `diff_stat_graph_width`). Only a positive limit has any effect in
        // `show_stats()`; a non-positive config leaves the column uncapped.
        if let Some(n) = snap.integer("diff.statNameWidth") {
            if n > 0 {
                sw.name_width = n;
            }
        }
        if let Some(n) = snap.integer("diff.statGraphWidth") {
            if n > 0 {
                sw.graph_width = n;
            }
        }
        if snap.boolean("diff.suppressBlankEmpty") == Some(true) {
            suppress_blank_empty = true;
        }
        // `diff.renames` (`git_diff_ui_config()`): `false` disables detection,
        // `copies`/`copy` asks for `-C`, anything else truthy is plain `-M`.
        if let Some(v) = snap.string("diff.renames") {
            ro.detect_rename = diffcore_rename::config_rename(Some(v.as_ref()));
        }
        // `diff.renameLimit` (`git_diff_basic_config()`).
        if let Some(n) = snap.integer("diff.renameLimit") {
            rename_limit_default = n;
        }
        // `diff.submodule` (`git_diff_ui_config()`, diff.c:453): a value git cannot
        // parse is a warning, not a fatal, and leaves the format alone.
        if let Some(v) = snap.string("diff.submodule") {
            let raw = v.to_str_lossy().into_owned();
            match parse_submodule_params(&raw) {
                Some(f) => submodule_format = f,
                None => eprintln!(
                    "warning: Unknown value for 'diff.submodule' config variable: '{raw}'"
                ),
            }
        }
    }
    // `diff.wsErrorHighlight` (`git_diff_basic_config()`). A value git rejects is
    // a fatal config error, but it is not reported here: `crate::diff_config`'s
    // `diff.wserrorhighlight` arm refuses it in `dispatch.rs`, before this verb
    // runs, with the `error:` line *and* the `fatal: bad config variable …` line
    // that names the file — the second of which this site never printed. So an
    // unparsable value cannot arrive, and the default stands for the `None` that
    // an absent one gives. Same shape as `diff-index`, `diff-files` and `log`.
    if let Ok(v) = diff_color::ws_error_highlight_default(&repo) {
        ws_error_highlight = v;
    }

    let mut revs: Vec<String> = Vec::new();
    // `obj->flags & UNINTERESTING` for each entry of `revs`, which `cmd_diff()` carries
    // from `revs->pending` into its `ent` array (builtin/diff.c:576,589) and
    // `builtin_diff_tree()` then reads to decide which of two trees is the pre-image.
    let mut revs_uninteresting: Vec<bool> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    let mut in_rev_region = true;
    // `symdiff_prepare()`'s tallies over `rev->cmdline` (builtin/diff.c:317-360): the
    // `A..B` / `A...B` operands (each pends one `REV_CMD_LEFT`) and the plain
    // revisions (`REV_CMD_REV`), which is all it needs to refuse a range that is
    // not alone on the line.
    let mut range_operands = 0usize;
    let mut other_revisions = 0usize;
    // Indices into `revs` that a `^@`/`^!`/`^-<n>` mark pended as parents
    // (`REV_CMD_PARENTS_ONLY`); a combined diff's result is the first entry that
    // is not one of them.
    let mut parent_only_revs: Vec<usize> = Vec::new();
    // The first argument git would not resolve to an option, held until the whole command
    // line has been read. See [`invalid_option`].
    let mut invalid_arg: Option<String> = None;
    // `--ws-error-highlight <kind>`, `--color-moved-ws <modes>` and
    // `--word-diff-regex <re>` all spell their value as the next argument when it is
    // not glued on with `=`; parse-options consumes it before anything else, `--`
    // included. This holds the flag still waiting for that value.
    let mut pending_value: Option<String> = None;
    // `handle_revision_opt()`'s count-and-age arm. `cmd_diff()` runs
    // `setup_revisions()` over the whole command line (builtin/diff.c:536), so
    // every one of those options parses here — and then changes nothing, because
    // a two-tree diff never walks. Only the value checks are observable. Set when
    // the word just read spent the following argv slot on its value.
    let mut consumed_next = false;

    // `parse_short_opt()`'s character loop (parse-options.c:426-461) over the
    // diff table, so `-pw` is `-p -w`. A character the table does not claim
    // ends the clump and rides on in the synthetic `-<rest>` token
    // (parse-options.c:1095-1096), which keeps every revision option and every
    // unknown switch exactly where it was.
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];

    for (arg_idx, a) in args.iter().enumerate() {
        if std::mem::take(&mut consumed_next) {
            continue;
        }
        if let Some(flag) = pending_value.take() {
            // `--` is not a value. `setup_revisions()` cuts the option region at
            // the separator before it parses a single option:
            //
            // ```c
            // /* First, search for "--" */
            // ...
            //         for (i = 1; i < argc; i++) {
            //                 const char *arg = argv[i];
            //                 if (strcmp(arg, "--"))
            //                         continue;
            //                 ...
            //                 argv[i] = NULL;
            //                 argc = i;
            // ```
            //
            // (`revision.c`.) So the option ahead of it has no slot left to spend
            // and `get_arg()` refuses (parse-options.c:59-60) — `git diff -S --`
            // is a missing value, not a search for the string `--`, and
            // `git diff --output --` never opens a file called `--`. Every other
            // token, an option-looking one included, *is* taken: `git diff -S -p`
            // searches for `-p`.
            if a == "--" {
                return Ok(missing_value_refusal(&flag));
            }
            if flag == "--ws-error-highlight" {
                match diff_color::parse_ws_error_highlight(a) {
                    Ok(v) => ws_error_highlight = v,
                    Err(accepted) => {
                        eprintln!(
                            "error: unknown value after ws-error-highlight={}",
                            &a[..accepted]
                        );
                        return Ok(ExitCode::from(129));
                    }
                }
            } else if let Some(slot) = stat_width_slot_of(&mut sw, &flag) {
                match a.parse::<i64>() {
                    Ok(n) => *slot = n,
                    Err(_) => {
                        eprintln!("error: {} expects a numerical value", &flag[2..]);
                        return Ok(ExitCode::from(129));
                    }
                }
            } else if flag == "-O" {
                // `fix_filename()` answers NULL for an empty name
                // (parse-options.c:64-70), so `-O ''` also drops a
                // `diff.orderFile` seeded above.
                // A missing `:(optional)<file>` keeps it (parse-options.c:226-229).
                crate::parseopt::opt_filename(&mut order_file, a, crate::parseopt::discovered_prefix)?;
            } else if flag == "-l" {
                match parse_rename_limit(a) {
                    Ok(n) => ro.rename_limit = n,
                    Err(code) => return Ok(code),
                }
            } else if flag == "-n" {
                if let Err(code) = check_max_count(a) {
                    return Ok(code);
                }
                unmerged_stage = max_count_stage(a).or(unmerged_stage);
            } else if flag == "--anchored" {
                // `OPT_CALLBACK_F(0, "anchored", options, N_("<text>"), …, PARSE_OPT_NONEG,
                // diff_opt_anchored)` (diff.c:6228-6230): the separated form of a
                // required-argument callback, so this entry is the anchor text.
                algorithm = Some(gix::diff::blob::Algorithm::Patience);
                anchors.push(a.clone());
            } else if flag == "--diff-algorithm" {
                // The separated form of an `OPT_CALLBACK_F` with a required argument:
                // parse-options has already taken this entry as the value, so it reaches
                // the same `parse_algorithm_value()` the `=` form does.
                match super::diff_optval::parse_algorithm_value(a) {
                    Some(alg) => algorithm = Some(alg),
                    None => {
                        eprintln!("{}", super::diff_optval::DIFF_ALGORITHM_ERR);
                        return Ok(ExitCode::from(129));
                    }
                }
            } else if flag == "--find-object" {
                match crate::objname::find_object(&repo, a) {
                    Ok(id) => find_object_ids.push(id),
                    Err(e) => return Ok(e.report()),
                }
            } else if flag == "--skip-to" || flag == "--rotate-to" {
                skip_or_rotate = Some((flag == "--skip-to", a.as_str().into()));
            } else if flag == "--output" {
                match open_output_file(a) {
                    Ok(f) => output_file = Some(f),
                    Err(code) => return Ok(code),
                }
            } else if flag == "-I" || flag == "--ignore-matching-lines" {
                // The separated spelling of `diff_opt_ignore_regex`, reaching the
                // same `regcomp` the glued one does.
                match super::diff_pickaxe::compile_regex(a.as_bytes()) {
                    Ok(re) => ignore.lines.push(super::diff_pickaxe::Needle::Regex(re)),
                    Err(_) => {
                        eprintln!("error: invalid regex given to -I: '{a}'");
                        return Ok(ExitCode::from(129));
                    }
                }
            } else if flag == "--inter-hunk-context" {
                match parse_inter_hunk_context(a) {
                    Ok(n) => ignore.inter_hunk_ctx = n,
                    Err(msg) => {
                        eprintln!("error: {msg}");
                        return Ok(ExitCode::from(129));
                    }
                }
            } else if flag == "-S" || flag == "-G" {
                // The separated spelling of the same callback the glued one reaches.
                let kind = flag.as_bytes()[1];
                if a.is_empty() {
                    eprintln!("{}", super::diff_optval::pickaxe_empty(kind));
                    return Ok(ExitCode::from(129));
                }
                pickaxe_arg = Some((kind, a.as_bytes().to_vec()));
            } else if indicator_slot(&flag).is_some() {
                if let Err(msg) = set_indicator(&mut indicators, &flag, a) {
                    eprintln!("{msg}");
                    return Ok(ExitCode::from(129));
                }
            } else if flag == "--diff-merges" {
                if !is_diff_merges_value(a) {
                    eprintln!("fatal: invalid value for '--diff-merges': '{a}'");
                    return Ok(ExitCode::from(128));
                }
                (combine_merges, dense_combined, combined_all_paths) =
                    (diff_merges_combines(a), diff_merges_dense(a), false);
            } else if let Some(Err(msg)) =
                move_word.parse_flag(&format!("{flag}={a}"), &mut color_when)
            {
                eprintln!("{msg}");
                return Ok(ExitCode::from(129));
            }
            continue;
        }
        // `--diff-algorithm` and `--find-object` are `OPT_CALLBACK_F` without
        // `PARSE_OPT_OPTARG`, so parse-options takes the next argv entry as the value
        // — even one that looks like a revision — and a bare flag at the end of the
        // line is `error: option `<name>' requires a value` (129), which the
        // `pending_value` check after this loop already produces.
        //
        // `-S` and `-G` are the same declaration as short options (diff.c:6270-6275),
        // so a bare one takes the next entry too. Treating it as an *empty* pattern
        // instead left the real pattern behind to be read as a revision, which is why
        // `git diff -S dd HEAD~1` died with `fatal: ambiguous argument 'dd'`.
        //
        // Behind a `--` none of that applies: `setup_revisions()` has already
        // moved everything after the separator into `prune_data` (`revision.c`),
        // so the token is a pathspec and not an option at all. `git diff -- -S`
        // limits the diff to a path called `-S`, and claiming it here made that a
        // usage error — which is why the pathspec test comes first.
        if after_dashdash {
            trailing_paths.push(a.clone());
            continue;
        }
        // `if (!seen_end_of_options && *arg == '-')` (revision.c:3077, :3100-3103):
        // past `--end-of-options` every word but `--` goes to handle_revision_arg(),
        // so `git diff --end-of-options -x` diffs against a branch named `-x`.
        if !seen_end_of_options && a == "--end-of-options" {
            seen_end_of_options = true;
            continue;
        }
        let operand_only = seen_end_of_options && a != "--";
        if !operand_only
            && (diff_color::needs_separate_value(a)
                || indicator_slot(a).is_some()
                || a == "--diff-merges"
                || matches!(
                    a.as_str(),
                    "--diff-algorithm" | "--find-object" | "-S" | "-G" | "--anchored"
                ))
        {
            pending_value = Some(a.clone());
            continue;
        }
        // The value checks `diff_opt_parse`'s callbacks run as each option is seen,
        // ahead of every other decision this loop makes about the argument.
        if let Some(line) = super::diff_optval::reject(a).filter(|_| !operand_only) {
            eprintln!("{line}");
            return Ok(ExitCode::from(129));
        }
        // `--color-moved[=<mode>]`, `--color-moved-ws=<modes>`, `--word-diff[=<mode>]`,
        // `--word-diff-regex=<re>` and `--color-words[=<re>]`.
        let move_word_flag = match operand_only {
            true => None,
            false => move_word.parse_flag(a, &mut color_when),
        };
        if let Some(res) = move_word_flag {
            if let Err(msg) = res {
                eprintln!("{msg}");
                return Ok(ExitCode::from(129));
            }
            continue;
        }
        // An operand past `--end-of-options` reaches the positional arm whatever
        // it is spelled like; the sentinel matches no option arm.
        match if operand_only { "\u{0}end-of-options" } else { a.as_str() } {
            "--" => after_dashdash = true,
            "--cached" | "--staged" => cached = true,
            "--raw" => fmt |= F_RAW,
            // `--check`: report whitespace errors instead of a diff (`diff.c`s
            // `DIFF_FORMAT_CHECKDIFF`), which is why it replaces every other format.
            // Declared `PARSE_OPT_NONEG` (diff.c), so `--no-check` is not an option
            // at all and falls through to the usage error below.
            "--check" => check = true,
            "--numstat" => fmt |= F_NUMSTAT,
            "--shortstat" => fmt |= F_SHORTSTAT,
            "--stat" => fmt |= F_DIFFSTAT,
            "--name-only" => fmt |= F_NAME,
            "--name-status" => fmt |= F_NAME_STATUS,
            "-p" | "-u" | "--patch" => fmt |= F_PATCH,
            // `OPT_SET_INT_F('s', "no-patch", &options->output_format, ...,
            // DIFF_FORMAT_NO_OUTPUT, PARSE_OPT_NONEG)`: an *assignment*, so `-s`
            // wipes every format bit already set — `--check` included, since
            // `DIFF_FORMAT_CHECKDIFF` is one of them. Measured against 2.55.0:
            // `git diff --name-only -s` prints nothing and exits 0 (the `--name-only`
            // bit is gone, so the mutual-exclusion check below sees only one), while
            // `git diff -s --stat` prints the stat block (the `--stat` bit arrives
            // after the assignment).
            "-s" | "--no-patch" => {
                fmt = F_NO_OUTPUT;
                check = false;
            }
            "--summary" => fmt |= F_SUMMARY,
            // `--dirstat[=<params>]` / `--dirstat-by-file[=<params>]` / `--cumulative`
            // (`diff_opt_dirstat()`), all of which turn the format on.
            // `OPT_CALLBACK_F('X', "dirstat", ..., PARSE_OPT_OPTARG, ...)` (diff.c:6052-6055):
            // `-X` is `--dirstat`, and its optional value only ever comes attached.
            "--dirstat" | "-X" => fmt |= F_DIRSTAT,
            "--dirstat-by-file" => {
                fmt |= F_DIRSTAT;
                dirstat.by_file = true;
            }
            "--cumulative" => {
                fmt |= F_DIRSTAT;
                dirstat.cumulative = true;
            }
            s if s.starts_with("--dirstat=") || s.starts_with("--dirstat-by-file=") || (s.len() > 2 && s.starts_with("-X")) => {
                let by_file = s.starts_with("--dirstat-by-file=");
                let params = match s.strip_prefix("-X") {
                    Some(attached) => attached,
                    None => s.split_once('=').map(|(_, v)| v).unwrap_or_default(),
                };
                let errors = super::diff_files::parse_dirstat_params(params, &mut dirstat);
                if !errors.is_empty() {
                    // `parse_dirstat_opt()`'s `die()`, carrying the accumulated text.
                    eprint!("fatal: Failed to parse --dirstat/-X option parameter:\n{errors}\n");
                    return Ok(ExitCode::from(128));
                }
                if by_file {
                    dirstat.by_file = true;
                }
                fmt |= F_DIRSTAT;
            }
            // `--compact-summary` (`diff_opt_compact_summary()`): sets the
            // stat-with-summary flag AND turns on `--stat`. `--no-compact-summary`
            // only clears the flag; it never touches the output format.
            "--compact-summary" => {
                compact_summary = true;
                fmt |= F_DIFFSTAT;
            }
            "--no-compact-summary" => compact_summary = false,
            // `--patch-with-raw` / `--patch-with-stat` request two formats at once.
            "--patch-with-raw" => fmt |= F_PATCH | F_RAW,
            "--patch-with-stat" => fmt |= F_PATCH | F_DIFFSTAT,
            "-w" | "--ignore-all-space" => ws = ws.with(Whitespace::IgnoreAll),
            "-b" | "--ignore-space-change" => ws = ws.with(Whitespace::IgnoreChange),
            "--ignore-space-at-eol" => ws = ws.with(Whitespace::IgnoreAtEol),
            "-R" => reverse = true,
            "-z" => z = true,
            // `OPT_BOOL` (diff.c:6256): the negation exists and the last spelling
            // on the line wins.
            "--exit-code" => want_exit_code = true,
            "--no-exit-code" => want_exit_code = false,
            "--quiet" => {
                quiet = true;
                want_exit_code = true;
            }
            // `builtin_diff_files()` (builtin/diff.c:252-273) scans the arguments
            // `setup_revisions()` left behind and turns these three into
            // `revs->max_count`, which `run_diff_files()` reads as
            // `diff_unmerged_stage`: the conflict stage the *second* pair of an
            // unmerged path is taken from. Setting it also takes `max_count` off
            // `-1`, which is what suppresses the free combined diff
            // (`diff_merges_set_dense_combined_if_unset()`, builtin/diff.c:280-282)
            // — so `git diff --ours` prints `* Unmerged path` and a two-way patch
            // where plain `git diff` prints one `diff --cc` section.
            // `-<number>` and `--max-count=<number>` are `--max-count` too (`handle_revision_opt()`),
            // and the count is the same `revs->max_count` the three spellings below set.
            s if s.len() > 1 && s.starts_with('-') && s[1..].bytes().all(|b| b.is_ascii_digit()) => {
                unmerged_stage = max_count_stage(&s[1..]).or(unmerged_stage);
            }
            s if s.starts_with("--max-count=") => {
                if let Err(code) = check_max_count(&s["--max-count=".len()..]) {
                    return Ok(code);
                }
                unmerged_stage = max_count_stage(&s["--max-count=".len()..]).or(unmerged_stage);
            }
            "--base" => unmerged_stage = Some(1),
            "--ours" => unmerged_stage = Some(2),
            "--theirs" => unmerged_stage = Some(3),
            "--full-index" => full_index = true,
            // `diff_opt_binary()` (diff.c:5613) is not a plain flag: it calls
            // `enable_patch_output()` first, so `--binary` turns the patch on and
            // clears `DIFF_FORMAT_NO_OUTPUT`. Measured against 2.55.0, `git diff
            // --binary --stat` prints the stat block *and* the patch, and `git diff
            // -s --binary` prints the patch — while `--binary -s` prints nothing,
            // since `-s` assigns the format afterwards.
            "--binary" => {
                binary = true;
                fmt |= F_PATCH;
                fmt &= !F_NO_OUTPUT;
            }
            // `revs->abbrev = DEFAULT_ABBREV` (revision.c:2641-2642), which is the
            // `default_abbrev` global — `core.abbrev`, or the object-count-derived
            // auto width when that is unset (object-name.h:137). Not a literal 7:
            // that is only `FALLBACK_DEFAULT_ABBREV`, for a caller with no object
            // database to size against.
            "--abbrev" => {
                abbrev = crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex());
                abbrev_explicit = true;
                raw_abbrev = None;
            }
            // `setup_revisions()`: `revs->diff = 1; revs->diffopt.flags.recursive = 1`
            // (revision.c:2551-2553). `cmd_diff()` assigns
            // `rev.diffopt.flags.recursive = 1` unconditionally after parsing
            // (builtin/diff.c:542) and always renders a diff, so for this verb `-r`
            // changes nothing at all -- it is accepted because git accepts it.
            //
            // `-t` is *not* the same no-op: it adds `tree_in_recursive`, which makes a
            // tree-to-tree diff list each added or removed directory alongside its
            // blobs, so it stays unsupported rather than silently dropped.
            "-r" => {}
            // `--no-abbrev` is `revs->abbrev = 0`: the raw format prints whole ids,
            // while the `index` line falls back to the configured default.
            "--no-abbrev" => {
                raw_abbrev = Some(repo.object_hash().len_in_hex());
                abbrev_explicit = false;
            }
            // `diff_opt_no_prefix()` -> `diff_set_noprefix()` (diff.c:5774-5783,
            // 3728-3731): both prefixes become the empty string. They are assigned,
            // not cleared to NULL, so the mnemonic fill can no longer reach them —
            // `--no-prefix` beats `diff.mnemonicPrefix`.
            "--no-prefix" => {
                src_prefix = Some(Vec::new());
                dst_prefix = Some(Vec::new());
            }
            // `diff_opt_default_prefix()` (diff.c:5785-5796) frees `diff_src_prefix`
            // and `diff_dst_prefix` *before* calling `diff_set_default_prefix()`, so
            // it installs the literal `a/` and `b/` even when `diff.srcPrefix` /
            // `diff.dstPrefix` named something else.
            "--default-prefix" => {
                src_prefix = Some(b"a/".to_vec());
                dst_prefix = Some(b"b/".to_vec());
            }
            // Diff-algorithm selection; the last flag on the command line wins.
            "--minimal" => algorithm = Some(gix::diff::blob::Algorithm::MyersMinimal),
            "--myers" => algorithm = Some(gix::diff::blob::Algorithm::Myers),
            "--histogram" => algorithm = Some(gix::diff::blob::Algorithm::Histogram),
            // ```c
            // static int diff_opt_patience(const struct option *opt, const char *arg, int unset)
            // {
            //         /*
            //          * Both --patience and --anchored use PATIENCE_DIFF
            //          * internally, so remove any anchors previously
            //          * specified.
            //          */
            //         for (i = 0; i < options->anchors_nr; i++)
            //                 free(options->anchors[i]);
            //         options->anchors_nr = 0;
            //         options->ignore_driver_algorithm = 1;
            //         return set_diff_algorithm(options, "patience");
            // }
            // ```
            //
            // (`diff.c:5839-5858`.) `--patience` is not just an alias: it *drops* every
            // anchor named before it, so `--anchored=x --patience` is a plain patience
            // diff while `--patience --anchored=x` is anchored.
            "--patience" => {
                algorithm = Some(gix::diff::blob::Algorithm::Patience);
                anchors.clear();
            }
            // Accepted here rather than implemented.
            //
            // Rename detection is *not* in this list any more — `-M`, `-C`,
            // `--find-renames`, `--find-copies`, `--no-renames` and
            // `--rename-empty`/`--no-rename-empty` are parsed above and fed to
            // `diffcore_rename`, so they change the output exactly as stock git's do.
            //
            // The remaining entries are believed to match zvcs's default behavior, but
            // that has not been measured flag by flag — treat them as unverified.
            // `revision.c`'s `--no-notes` turns off a display that is off by
            // default here, so it cannot change any output this command produces.
            "--no-notes" => {}
            "--ignore-cr-at-eol" => ws = ws.with(Whitespace::IgnoreCrAtEol),
            // `cmd_diff()` (builtin/diff.c) raises `flags.allow_textconv` before
            // parsing, so `--textconv` only restores git's default for this command.
            "--textconv" => allow_textconv = true,
            "--no-textconv" => allow_textconv = false,
            // `cmd_diff()` raises `flags.allow_external` before parsing, so
            // `--ext-diff` only restores git's default for this command.
            "--ext-diff" => allow_external = true,
            "--no-ext-diff" => allow_external = false,
            // `cmd_diff()` (builtin/diff.c:635) raises
            // `flags.ita_invisible_in_index` before parsing, so `git diff`'s default
            // is "invisible" and only `--ita-visible-in-index` lowers it again.
            "--ita-invisible-in-index" => ita_invisible = true,
            "--ita-visible-in-index" => ita_invisible = false,
            // `XDF_IGNORE_BLANK_LINES` (`OPT_BIT` on `xdl_opts`).
            "--ignore-blank-lines" => ignore.blank_lines = true,
            // `DIFF_OPT_TEXT` (`OPT_BIT` on `flags.text`): diff content git would
            // otherwise report as `Binary files ... differ`.
            "-a" | "--text" => ignore.text = true,
            "--no-text" => ignore.text = false,
            // `OPT_CALLBACK_F('I', "ignore-matching-lines", ..., diff_opt_ignore_regex)`:
            // every occurrence appends to `xpp.ignore_regex`, and the value may be
            // glued on or stand as the next argument. The pattern is compiled here,
            // as the callback does, so a bad one is reported at this argv position.
            s if s == "--ignore-matching-lines" || s == "-I" => {
                pending_value = Some(s.to_string())
            }
            s if s.starts_with("--ignore-matching-lines=") || s.starts_with("-I") => {
                let value = match s.strip_prefix("--ignore-matching-lines=") {
                    Some(v) => v,
                    None => &s["-I".len()..],
                };
                match super::diff_pickaxe::compile_regex(value.as_bytes()) {
                    Ok(re) => ignore.lines.push(super::diff_pickaxe::Needle::Regex(re)),
                    Err(_) => {
                        eprintln!("error: invalid regex given to -I: '{value}'");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `diff_opt_irreversible_delete`: `builtin_diff()` (diff.c:3596) emits the
            // header of a pair whose post-image label is `/dev/null` and jumps to the
            // end, so a deletion loses its `---`/`+++` pair and its hunks. The other
            // formats never see the flag.
            "-D" | "--irreversible-delete" => {
                irreversible_delete = true;
                ignore.irreversible_delete = true;
            }
            // `diffcore_rotate()` (diff.c:6763): `--skip-to` drops every pair before
            // the named one, `--rotate-to` wraps them to the end. Both are
            // `OPT_STRING`, so the value may stand as the next argument, and the last
            // one on the line is the one `diffcore_std()` reads.
            "--skip-to" | "--rotate-to" => pending_value = Some(a.to_string()),
            s if s.starts_with("--skip-to=") => {
                skip_or_rotate = Some((true, s["--skip-to=".len()..].into()));
            }
            s if s.starts_with("--rotate-to=") => {
                skip_or_rotate = Some((false, s["--rotate-to=".len()..].into()));
            }
            // `diff_opt_output`: `xfopen(arg, "w")`, which happens *during* the option
            // scan — measured against 2.55.0, an unopenable path is fatal even when
            // the command line also carries an unknown option or an unresolvable
            // revision, both of which are reported after the scan.
            "--output" => pending_value = Some(a.to_string()),
            s if s.starts_with("--output=") => {
                match open_output_file(&s["--output=".len()..]) {
                    Ok(f) => output_file = Some(f),
                    Err(code) => return Ok(code),
                }
            }
            // `OPT_INTEGER_F(0, "inter-hunk-context", ..., PARSE_OPT_NONEG)`:
            // `xecfg.interhunkctxlen`. Same two spellings as any `OPT_INTEGER`.
            "--inter-hunk-context" => pending_value = Some(a.to_string()),
            s if s.starts_with("--inter-hunk-context=") => {
                match parse_inter_hunk_context(&s["--inter-hunk-context=".len()..]) {
                    Ok(n) => ignore.inter_hunk_ctx = n,
                    Err(msg) => {
                        eprintln!("error: {msg}");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `XDF_INDENT_HEURISTIC` (`OPT_BIT` on `xdl_opts`): where a hunk that can
            // slide freely finally lands.
            // `-W`/`--function-context` (`XDL_EMIT_FUNCCONTEXT`): grow every hunk
            // out to the enclosing function on both ends.
            "-W" | "--function-context" => func_context = true,
            "--no-function-context" => func_context = false,
            "--indent-heuristic" => indent_heuristic = true,
            "--no-indent-heuristic" => indent_heuristic = false,
            // `-O<file>` (`OPT_FILENAME('O', ...)`): the value may be glued on or be
            // the next argument, and the last one on the line wins.
            "-O" => pending_value = Some(a.to_string()),
            s if s.starts_with("-O") => {
                crate::parseopt::opt_filename(&mut order_file, &s["-O".len()..], crate::parseopt::discovered_prefix)?;
            }
            // `--color[=<when>]` / `--no-color` (`OPT_COLOR_FLAG`).
            "--color" => color_when = Some(diff_color::ColorWhen::Always),
            "--no-color" => color_when = Some(diff_color::ColorWhen::Never),
            s if s.starts_with("--color=") => {
                match diff_color::parse_color_when(&s["--color=".len()..]) {
                    Some(w) => color_when = Some(w),
                    None => {
                        eprintln!(
                            "error: option `color' expects \"always\", \"auto\", or \"never\""
                        );
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `--output-indicator-new`/`-old`/`-context=<char>` (`diff_opt_char()`,
            // diff.c:5593): a single byte replaces the `+`/`-`/` ` this side of a
            // hunk line is written with. An empty value stores NUL, which
            // `emit_line_0()` writes as no sign at all.
            s if indicator_slot(s.split_once('=').map_or(s, |(n, _)| n)).is_some()
                && s.contains('=') =>
            {
                let (name, val) = s.split_once('=').expect("guarded by contains");
                match set_indicator(&mut indicators, name, val) {
                    Ok(()) => {}
                    Err(msg) => {
                        eprintln!("{msg}");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `--expand-tabs[=<n>]` / `--no-expand-tabs` set `revs->expand_tabs_in_log`
            // (revision.c:2575-2583), which only `pretty.c`'s `pp_remainder()` reads
            // when it lays out a commit message. `git diff` never prints one, so the
            // flag is inert here — but its value is still validated, since
            // `strtol_i()` failing is a `die()` before any diff runs.
            "--expand-tabs" | "--no-expand-tabs" => {}
            s if s.starts_with("--expand-tabs=") => {
                let val = &s["--expand-tabs=".len()..];
                // `strtol_i(arg, 10, &val) < 0 || val < 0` (revision.c:2580): a value
                // that is not a whole decimal integer, or is negative, is fatal.
                if !matches!(val.parse::<i32>(), Ok(n) if n >= 0) {
                    eprintln!("fatal: '{val}': not a non-negative integer");
                    return Ok(ExitCode::from(128));
                }
            }
            // `--diff-merges=<v>` / `--no-diff-merges` (diff-merges.c:139-145) touch
            // only `rev_info`'s merge-diff fields. `git diff` walks no commits, so
            // the one reader that matters here is `revs->combine_merges` (and its
            // density): the combined arms of `run_diff_files()`, `show_modified()`
            // and `builtin_diff_combined()`. A bad value dies in `set_diff_merges()`
            // before `cmd_diff()` gets going.
            "--no-diff-merges" => (combine_merges, dense_combined, combined_all_paths) = (false, false, false),
            s if s.starts_with("--diff-merges=") => {
                let val = &s["--diff-merges=".len()..];
                if !is_diff_merges_value(val) {
                    eprintln!("fatal: invalid value for '--diff-merges': '{val}'");
                    return Ok(ExitCode::from(128));
                }
                (combine_merges, dense_combined, combined_all_paths) =
                    (diff_merges_combines(val), diff_merges_dense(val), false);
            }
            // `--ws-error-highlight=<kind>` (`diff_opt_ws_error_highlight()`).
            s if s.starts_with("--ws-error-highlight=") => {
                let raw = &s["--ws-error-highlight=".len()..];
                match diff_color::parse_ws_error_highlight(raw) {
                    Ok(v) => ws_error_highlight = v,
                    Err(accepted) => {
                        eprintln!(
                            "error: unknown value after ws-error-highlight={}",
                            &raw[..accepted]
                        );
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            "--ws-error-highlight" => pending_value = Some(a.to_string()),
            // `--ignore-submodules[=<when>]` (`diff_opt_ignore_submodules()`,
            // diff.c:5773-5787): the bare form means `all`, the flag raises
            // `flags.override_submodule_config` so the per-submodule `.gitmodules`
            // setting is skipped entirely, and `handle_ignore_submodules_arg()`
            // (submodule.c:429-444) `die()`s on anything but the four known words.
            s if s == "--ignore-submodules" || s.starts_with("--ignore-submodules=") => {
                if let Err(message) = ignore_submodules.set_option(s.strip_prefix("--ignore-submodules=")) {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
            // `--submodule[=<format>]` (`diff_opt_submodule()`, diff.c:5916): the
            // bare form is `log`, not `short`.
            "--submodule" => submodule_format = SubmoduleFormat::Log,
            s if s.starts_with("--submodule=") => {
                let raw = &s["--submodule=".len()..];
                match parse_submodule_params(raw) {
                    Some(f) => submodule_format = f,
                    None => {
                        eprintln!(
                            "error: failed to parse --submodule option parameter: '{raw}'"
                        );
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            s if s.starts_with("--diff-filter=") => {
                let value = &s["--diff-filter=".len()..];
                if let Err(bad) = super::diff_filter::Filter::default().accumulate(value) {
                    eprintln!("error: unknown change class '{bad}' in --diff-filter={value}");
                    return Ok(ExitCode::from(129));
                }
                diff_filter = Some(s.as_bytes()["--diff-filter=".len()..].to_vec());
            }
            s if s.starts_with("--abbrev=") => {
                // `diff_opt_parse()` reads the value with `strtoul()` and clamps it
                // to [MINIMUM_ABBREV, hexsz]; a non-numeric value is zero, never an
                // error.
                abbrev = crate::abbrev::parse_abbrev_arg(
                    &s["--abbrev=".len()..],
                    repo.object_hash().len_in_hex(),
                );
                abbrev_explicit = true;
                raw_abbrev = None;
            }
            // `--relative[=<path>]`/`--no-relative`: `diff_opt_relative()`. The value is
            // kept verbatim — no slash is added, so `--relative=sub` also narrows to
            // `sub2/` — and a later bare `--relative` keeps it.
            "--relative" => relative_name = true,
            "--no-relative" => relative_name = false,
            s if s.starts_with("--relative=") => {
                relative_name = true;
                relative_arg = Some(s["--relative=".len()..].to_string());
            }
            // `OPT_STRING_F(0, "src-prefix", &options->a_prefix, …)` (diff.c:6106-6110)
            // writes the slot directly, so it fills one side while leaving the other
            // for the mnemonic prefix: `-c diff.mnemonicPrefix=true diff
            // --src-prefix=SRC/` prints `SRC/` against `w/`.
            s if s.starts_with("--src-prefix=") => {
                src_prefix = Some(s.as_bytes()["--src-prefix=".len()..].to_vec());
            }
            s if s.starts_with("--dst-prefix=") => {
                dst_prefix = Some(s.as_bytes()["--dst-prefix=".len()..].to_vec());
            }
            s if s.starts_with("--line-prefix=") => {
                line_prefix = s.as_bytes()["--line-prefix=".len()..].to_vec();
            }
            // `diff_opt_diff_algorithm()`. The unknown-value `error()` is already
            // raised by `diff_optval::reject` at the top of this loop (git's own
            // callback order), so only a value it accepted reaches this arm — matched
            // case-insensitively by the one [`super::diff_optval::parse_algorithm_value`]
            // port, which is why `--diff-algorithm=MYERS` is Myers and not a fatal.
            s if s.starts_with("--diff-algorithm=") => {
                algorithm = super::diff_optval::parse_algorithm_value(&s["--diff-algorithm=".len()..]);
            }
            // `--anchored=<text>`, the attached form of the same callback. Every
            // occurrence appends, and each one re-pins the algorithm to patience — so a
            // `--histogram` in between is undone by the next `--anchored`.
            s if s.starts_with("--anchored=") => {
                algorithm = Some(gix::diff::blob::Algorithm::Patience);
                anchors.push(s["--anchored=".len()..].to_string());
            }
            // `diff_opt_find_object()`: each occurrence inserts into one `objfind`
            // oidset, resolved through [`crate::objname::find_object`] at the flag's own
            // argv position so its `error()` competes with every other argument in order.
            s if s.starts_with("--find-object=") => {
                match crate::objname::find_object(&repo, &s["--find-object=".len()..]) {
                    Ok(id) => find_object_ids.push(id),
                    Err(e) => return Ok(e.report()),
                }
            }
            // `--stat=<width>[,<name-width>[,<count>]]` (`diff_opt_stat()`), which
            // like every `--stat*` flag also requests the diffstat format.
            s if s.starts_with("--stat=") => {
                fmt |= F_DIFFSTAT;
                diffstat::parse_stat_geometry(&mut sw, &s["--stat=".len()..]);
            }
            // The four `--stat-*` widths are one `OPT_CALLBACK_F` each, so both the
            // glued `--opt=<n>` and the separated `--opt <n>` spelling reach it.
            s if is_stat_width_flag(s) => {
                fmt |= F_DIFFSTAT;
                pending_value = Some(s.to_string());
            }
            s if s.split_once('=').is_some_and(|(k, _)| is_stat_width_flag(k)) => {
                fmt |= F_DIFFSTAT;
                let (k, v) = s.split_once('=').expect("matched above");
                match v.parse::<i64>() {
                    Ok(n) => *stat_width_slot_of(&mut sw, k).expect("matched above") = n,
                    Err(_) => {
                        eprintln!("error: {} expects a numerical value", &k[2..]);
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            s if s.starts_with("--stat-") => fmt |= F_DIFFSTAT,
            // ---- rename / copy / break detection (`diffcore_std()`) -----------
            // `diff_opt_find_renames()`: an absent value parses as score 0, which
            // `diffcore_rename()` then replaces with DEFAULT_RENAME_SCORE.
            "-M" | "--find-renames" => {
                ro.rename_score = 0;
                ro.detect_rename = diffcore_rename::DETECT_RENAME;
            }
            s if s.starts_with("--find-renames=") || (s.starts_with("-M") && s.len() > 2) => {
                let raw = s.strip_prefix("--find-renames=").unwrap_or(&s[2..]);
                let (score, rest) = diffcore_rename::parse_rename_score(raw);
                if !rest.is_empty() {
                    eprintln!("error: invalid argument to find-renames");
                    return Ok(ExitCode::from(129));
                }
                ro.rename_score = score;
                ro.detect_rename = diffcore_rename::DETECT_RENAME;
            }
            // `diff_opt_find_copies()`: a second `-C` means `--find-copies-harder`.
            "-C" | "--find-copies" => {
                ro.rename_score = 0;
                if ro.detect_rename == diffcore_rename::DETECT_COPY {
                    ro.find_copies_harder = true;
                } else {
                    ro.detect_rename = diffcore_rename::DETECT_COPY;
                }
            }
            s if s.starts_with("--find-copies=") || (s.starts_with("-C") && s.len() > 2) => {
                let raw = s.strip_prefix("--find-copies=").unwrap_or(&s[2..]);
                let (score, rest) = diffcore_rename::parse_rename_score(raw);
                if !rest.is_empty() {
                    eprintln!("error: invalid argument to find-copies");
                    return Ok(ExitCode::from(129));
                }
                ro.rename_score = score;
                if ro.detect_rename == diffcore_rename::DETECT_COPY {
                    ro.find_copies_harder = true;
                } else {
                    ro.detect_rename = diffcore_rename::DETECT_COPY;
                }
            }
            "--find-copies-harder" => ro.find_copies_harder = true,
            "--no-find-copies-harder" => ro.find_copies_harder = false,
            "--no-renames" => ro.detect_rename = 0,
            "--rename-empty" => ro.rename_empty = true,
            "--no-rename-empty" => ro.rename_empty = false,
            // `diff_opt_break_rewrites()`: `-B[<n>][/<m>]`, packed as `n | (m << 16)`.
            "-B" | "--break-rewrites" => ro.break_opt = 0,
            s if s.starts_with("--break-rewrites=") || (s.starts_with("-B") && s.len() > 2) => {
                let raw = s.strip_prefix("--break-rewrites=").unwrap_or(&s[2..]);
                match diffcore_rename::parse_break_opt(raw) {
                    Ok(v) => ro.break_opt = v,
                    Err(()) => {
                        eprintln!("error: break-rewrites expects <n>/<m> form");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `-l<n>`: `OPT_INTEGER('l', NULL, &options->rename_limit, ...)`.
            //
            // `OPT_INTEGER` carries no `PARSE_OPT_OPTARG`, so parse-options takes
            // the *next* argv entry when nothing is glued on — `git diff -l 5` is
            // `git diff -l5`. Refusing the bare token outright instead made every
            // separated spelling a usage error, and it hid the value's own
            // diagnostic: `git diff -l foo` is ``switch `l' expects an integer
            // value with an optional k/m/g suffix``, which only [`crate::optint`]
            // below can word.
            "-l" => pending_value = Some(a.to_string()),
            s if s.starts_with("-l") && s.len() > 2 => {
                match parse_rename_limit(&s[2..]) {
                    Ok(n) => ro.rename_limit = n,
                    Err(code) => return Ok(code),
                }
            }
            // `-n<count>` / `-n <count>`: `handle_revision_opt()`'s short spelling
            // of `--max-count` (`revision.c`), which every `setup_revisions()`
            // caller accepts whether or not it walks. `cmd_diff()` does not — it
            // diffs the trees `setup_revisions()` left pending — so the count has
            // no effect and `git diff -n 1` prints the whole diff. What it does
            // have is a value parser, and `git diff -n foo` is
            // `fatal: 'foo': not an integer` at 128 exactly as `git log -n foo` is,
            // so the value is checked here and then dropped.
            "-n" => pending_value = Some(a.to_string()),
            s if s.starts_with("-n") && s.len() > 2 => {
                if let Err(code) = check_max_count(&s[2..]) {
                    return Ok(code);
                }
                unmerged_stage = max_count_stage(&s[2..]).or(unmerged_stage);
            }
            // `-U` / `--unified[=<n>]`: git's `diff_opt_unified()` enables patch
            // output unconditionally, so any of these implies `-p` even alongside
            // `--raw`/`--stat`/`--numstat`. A bare `-U` / `--unified` keeps the
            // default context; an attached value is parsed with strtol semantics.
            "-U" | "--unified" => fmt |= F_PATCH,
            s if s.starts_with("-U") || s.starts_with("--unified=") => {
                let val = s.strip_prefix("--unified=").unwrap_or(&s[2..]);
                match parse_unified(val) {
                    UnifiedValue::Context(n) => {
                        ctx = n;
                        fmt |= F_PATCH;
                    }
                    UnifiedValue::NotNumeric => {
                        eprintln!("error: --unified expects a numerical value");
                        return Ok(ExitCode::from(129));
                    }
                    UnifiedValue::Negative => {
                        eprintln!("error: --unified expects a non-negative integer");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            // `handle_revision_opt()`'s count-and-age arm, which `setup_revisions()`
            // reaches for every word `cmd_diff()`'s own scan left behind
            // (builtin/diff.c:536). It must come ahead of the unknown-option arm
            // below: none of these names is in [`KNOWN_LONG`], because they are
            // not diff options at all.
            s if s.starts_with('-') && crate::revopt::parse(args, arg_idx).is_some() => {
                match crate::revopt::parse(args, arg_idx) {
                    // Parsed and dropped: a two-tree diff never walks, so the
                    // only observable part is the value check.
                    Some(Ok(hit)) => consumed_next = hit.consumed == 2,
                    // `-n` alone is `error()`, every other refusal a `die()`.
                    Some(Err(message)) if message.starts_with('-') => {
                        eprintln!("error: {message}");
                        return Ok(ExitCode::from(128));
                    }
                    Some(Err(message)) => {
                        eprintln!("fatal: {message}");
                        return Ok(ExitCode::from(128));
                    }
                    None => unreachable!("guarded by the arm's own `is_some()`"),
                }
            }
            // A name git itself does not resolve is its usage error, not a gap here. The
            // report is deferred to after the loop because which of `cmd_diff`'s four
            // dispatch targets receives the leftover — and so whether the `error:` line
            // precedes the usage block — depends on whether a revision turns up, which
            // may still be later in argv (`git diff --no-such-flag HEAD`).
            "--merge-base" => merge_base = true,
            s if walk_only_option(s) => {}
            s if s.starts_with('-') && !is_known_option(s) => {
                invalid_arg.get_or_insert_with(|| s.to_owned());
            }
            // `--no-index` is `cmd_diff()`'s own pre-scan word, never an option of
            // `setup_revisions()`. Reaching this loop means the pre-scan stopped at
            // an operand before it (see the top of this function), so the word is
            // left in argv like any unknown option and ends in `usage()`: stock
            // `git diff HEAD --no-index` exits 129 with the usage block.
            "--no-index" => {
                invalid_arg.get_or_insert_with(|| "--no-index".to_owned());
            }
            // `-h` is `diff_opt_parse()`'s internal help, which `usage()`s the
            // block on **stderr** at 129 with no `error:` line — diff never
            // routes it to stdout, unlike the parse_options porcelain.
            "-h" => return Ok(usage_error()),
            // `--cc` raises `revs->combine_merges`/`dense_combined_merges`, which
            // `builtin_diff_files()` raises for itself anyway on the shape this port
            // renders:
            //
            // ```c
            //         if (revs->max_count == -1 &&
            //             (revs->diffopt.output_format & DIFF_FORMAT_PATCH))
            //                 diff_merges_set_dense_combined_if_unset(revs);
            // ```
            //
            // (builtin/diff.c:279-281). So on a patch-format worktree diff with no
            // `--base`/`--ours`/`--theirs` the flag asks for what is already set, and
            // it is a no-op — that combined patch of an unmerged path is what a plain
            // `git diff` prints too. Off that shape it is *not* a no-op:
            // `run_diff_files()` routes every unmerged path through
            // `show_combined_diff()` instead of queueing the ordinary pair, so
            // `--cc --raw` prints `::`-prefixed combined records and `--cc --stat`
            // prints nothing at all. Neither is ported; the check below refuses
            // those rather than answering them with the uncombined records.
            //
            // Against one revision and the working tree the flag is never a no-op:
            // `show_modified()` (diff-lib.c:408) renders every path the tree, the
            // index and the file all hold as a two-parent combined diff — see
            // [`OnewayCombined`].
            "--cc" => (combine_merges, dense_combined, combined_all_paths) = (true, true, false),
            // `-c`: `set_combined()`, the same as `--cc` but not dense.
            "-c" => (combine_merges, dense_combined, combined_all_paths) = (true, false, false),
            // `revs->combined_all_paths = 1` and nothing else; whether it makes
            // sense is asked once the scan is over.
            "--combined-all-paths" => combined_all_paths = true,
            // `--pickaxe-all` is `DIFF_OPT_PICKAXE_ALL`, and on its own it changes
            // nothing: `diffcore_pickaxe()` reads it only once a pickaxe kind is
            // set, so `git diff --pickaxe-all` is a plain diff (measured against
            // stock 2.55.0). Accepting it as the no-op it is also lets
            // `diff_setup_done()`'s objfind conflict below see it.
            "--pickaxe-all" => pickaxe_all = true,
            // `DIFF_PICKAXE_REGEX`: it promotes `-S` from a kwset search to a
            // `regcomp`, and it may appear on either side of the `-S` it modifies —
            // `diffcore_pickaxe()` reads `o->pickaxe_opts` once, after the whole
            // scan — so the pattern is only compiled below.
            "--pickaxe-regex" => pickaxe_regex = true,
            "--no-pickaxe-regex" => pickaxe_regex = false,
            // `handle_revision_opt()` (revision.c:2686-2696): `-i` also sets
            // `DIFF_PICKAXE_IGNORE_CASE`, which `diffcore_pickaxe()` reads. The four
            // dialect flags only choose `grep_filter.pattern_type_option`, which a
            // diff never consults — `-G` is always `REG_EXTENDED` — so they are
            // accepted and change nothing.
            "-i" | "--regexp-ignore-case" => pickaxe_icase = true,
            "-E" | "--extended-regexp" | "-F" | "--fixed-strings" | "-P" | "--perl-regexp"
            | "--basic-regexp" => {}
            // `OPT_PICKAXE_S`/`OPT_PICKAXE_G` (diff.c:6270-6275). The pattern is
            // kept raw and the kind recorded: `--pickaxe-regex` may still be ahead,
            // and `diff_setup_done()`'s two `HAS_MULTI_BITS` `die()`s run after the
            // whole option scan, so a conflict has to beat a compile failure.
            s if s.starts_with("-S") => {
                pickaxe_arg = Some((b'S', s.as_bytes()[2..].to_vec()));
            }
            s if s.starts_with("-G") => {
                pickaxe_arg = Some((b'G', s.as_bytes()[2..].to_vec()));
            }
            s if s.starts_with('-') => bail!("unsupported option {s:?}"),
            _ => {
                let s = a.as_str();
                // A positional is a revision while we are still in the revision
                // region, otherwise a pathspec. Once a positional is neither a
                // resolvable revision nor an existing path, git dies with the
                // "ambiguous argument" fatal (128) at exactly this point — before
                // any later option-value or operand-count check can fire.
                // `handle_revision_arg_1()` refuses a bare `..` ahead of
                // `handle_dotdot()`, so it is the pathspec for the parent
                // directory rather than `HEAD..HEAD` — and the pathspec layer
                // then rejects it for leaving the repository. See
                // [`crate::objname::is_parent_directory_pathspec`].
                let was_rev_region = in_rev_region;
                if in_rev_region && crate::objname::is_parent_directory_pathspec(s, seen_dashdash) {
                    in_rev_region = false;
                }
                if in_rev_region {
                    // `handle_dotdot_1()` in full, shared with every other command
                    // that takes a range: see [`crate::objname::dotdot`]. Both of
                    // the endings it dies on — an endpoint whose object is absent,
                    // and an `A...B` endpoint that is not a commit — are
                    // `dotdot_missing()`, and `dotdot_fatal` renders either with
                    // whatever `lookup_commit_reference()` printed ahead of it.
                    // `handle_dotdot_1()` resolves *both* endpoints through
                    // `repo_get_oid_with_context()` before either is looked up, so
                    // a range reaches `get_oid_basic()` once per endpoint and warns
                    // twice. A non-range token warns once, at the `resolve` below.
                    if let Some(range) = crate::objname::split_range(s) {
                        crate::objname::warn_ambiguous_refname(&repo, range.a);
                        crate::objname::warn_ambiguous_refname(&repo, range.b);
                    }
                    if let Some(fatal) = crate::objname::dotdot_fatal(&repo, s) {
                        eprint!("{fatal}");
                        return Ok(ExitCode::from(128));
                    }
                    let dotdot = crate::objname::dotdot(&repo, s);
                    // A range that did not resolve leaves its endpoints'
                    // `get_short_oid()` reports behind (revision.c:2082-2084).
                    if !matches!(dotdot, crate::objname::Dotdot::Ok { .. }) {
                        eprint!("{}", crate::objname::dotdot_report(&repo, s));
                    }
                    if let crate::objname::Dotdot::Ok { a, b } = dotdot {
                        let range = crate::objname::split_range(s)
                            .expect("dotdot() answers Ok only for a token that split");
                        // Each endpoint as `GET_OID_COMMITTISH` resolved it (revision.c:2074),
                        // a hex prefix it shares with a tree or a blob spelled out in full.
                        let endpoint = |name: &str| {
                            crate::objname::hinted_spec(&repo, name, Some("committish"))
                                .map_or_else(|| name.to_owned(), std::borrow::Cow::into_owned)
                        };
                        if range.symmetric {
                            // `A...B` diffs the merge-base of A and B against B,
                            // exactly like `git diff $(git merge-base A B) B`.
                            // `a` and `b` are already what
                            // `lookup_commit_reference()` peeled the endpoints to.
                            //
                            // `symdiff_prepare()` (builtin/diff.c:317-390) counts the
                            // `REV_CMD_MERGE_BASE` entries `handle_dotdot_1()` pended
                            // and reads the answer off that count: none at all is
                            // `die(_("%s...%s: no merge base"), sym->left,
                            // sym->right)` naming the endpoints *as typed*, and more
                            // than one keeps `rev->pending.objects[basepos]` — the
                            // first — while `cmd_diff()` (builtin/diff.c:635-637)
                            // warns which one it settled on, spelled as the full
                            // object name that pending entry carries.
                            let bases = repo.merge_bases_many(a, &[b])?;
                            let Some(base) = bases.first().map(|id| id.detach()) else {
                                eprintln!("fatal: {}...{}: no merge base", range.a, range.b);
                                return Ok(ExitCode::from(128));
                            };
                            if bases.len() > 1 {
                                eprintln!(
                                    "warning: {}...{}: multiple merge bases, using {}",
                                    range.a,
                                    range.b,
                                    base.to_hex()
                                );
                            }
                            revs.push(base.to_hex().to_string());
                        } else {
                            revs.push(endpoint(range.a));
                        }
                        // `handle_dotdot_1()`: `a_flags = flags_exclude` for `A..B`, and
                        // the merge bases a symmetric range pends go in with the same
                        // `flags_exclude` — so the left entry is UNINTERESTING and the
                        // right one (`b_flags = flags`) is not. That is already the
                        // order these two are pushed in, so the swap below never fires
                        // for a range.
                        revs_uninteresting.push(true);
                        revs.push(endpoint(range.b));
                        revs_uninteresting.push(false);
                        range_operands += 1;
                        continue;
                    }
                    // `handle_revision_arg_1()`'s parent marks (revision.c): `<c>^@`
                    // pends the parents of `<c>` in its place, `<c>^!` and `<c>^-<n>`
                    // pend them UNINTERESTING and then `<c>` itself. A mark
                    // `add_parents_only()` declines (no such parent, not a commit)
                    // leaves the operand whole, to fail as a name.
                    let mut s = s;
                    if let crate::objname::ParentsOnly::Mark { base, nth, replaces } =
                        crate::objname::parents_only(s)
                    {
                        let mut queued: Vec<(ObjectId, bool)> = Vec::new();
                        match crate::objname::add_parents_only(
                            &repo,
                            base,
                            !replaces,
                            nth,
                            &mut |_, id, not| queued.push((id, not)),
                        ) {
                            crate::objname::Parents::BadObject => {
                                let name = crate::objname::uninteresting_mark(base).0;
                                eprintln!("fatal: bad object {name}");
                                return Ok(ExitCode::from(128));
                            }
                            crate::objname::Parents::None => {}
                            crate::objname::Parents::Queued => {
                                for (id, not) in queued {
                                    parent_only_revs.push(revs.len());
                                    revs.push(id.to_hex().to_string());
                                    revs_uninteresting.push(not);
                                    other_revisions += 1;
                                }
                                if replaces {
                                    continue;
                                }
                                s = base;
                            }
                        }
                    }
                    // `if (*arg == '^') { local_flags = UNINTERESTING | BOTTOM; arg++; }`
                    // — the mark is a flag, and everything downstream
                    // (`get_oid_with_context()`, `verify_non_filename()`,
                    // `get_reference()`) sees the shortened name. The flag itself is
                    // kept because `builtin_diff_tree()` reads it back off the second
                    // of two trees (see the swap below); with one tree it changes
                    // nothing, so `^HEAD` diffs exactly what `HEAD` does.
                    let (bare, uninteresting) = crate::objname::uninteresting_mark(s);
                    // `handle_revision_arg_1()` resolves the whole token with
                    // `get_oid_with_context()` — see [`crate::objname`], which is why
                    // a full-length hex gets this far even when the object is absent.
                    if let Some(id) = crate::objname::resolve(&repo, bare) {
                        // `verify_non_filename()`: a name that is simultaneously a
                        // revision and a working-tree path is refused outright rather
                        // than guessed at.
                        //
                        // ```c
                        // if (!cant_be_filename)
                        //         verify_non_filename(the_repository, revs->prefix, arg);
                        // ```
                        // (revision.c:2227-2228, with `cant_be_filename =
                        // revarg_opt & REVARG_CANNOT_BE_FILENAME` at 2158 and
                        // `setup_revisions()` raising that bit for the whole line the
                        // moment its pre-scan finds a `--`, revision.c:3036-3037.) A
                        // separator anywhere therefore settles the question before it
                        // is asked: `git diff dual --` diffs the branch, where plain
                        // `git diff dual` refuses to guess. Outside a work tree —
                        // a bare repository, or a cwd inside the git directory —
                        // `verify_non_filename()` returns before it stats anything
                        // (setup.c:301-302), so the bare gitdir's own `HEAD` file
                        // does not make `git diff --cached HEAD` ambiguous there.
                        if !seen_dashdash {
                            if let Some(message) = crate::setup::verify_non_filename(&repo, bare) {
                                eprintln!("fatal: {message}");
                                return Ok(ExitCode::from(128));
                            }
                        }
                        // `get_reference()`'s `die("bad object %s", name)`: the name
                        // resolved, the object is simply not there. The name printed is
                        // the one past the mark, which is where the pointer stands.
                        if repo.find_object(id).is_err() {
                            eprintln!("fatal: bad object {bare}");
                            return Ok(ExitCode::from(128));
                        }
                        revs.push(bare.to_string());
                        revs_uninteresting.push(uninteresting);
                        other_revisions += 1;
                        continue;
                    }
                    // `if (seen_dashdash || *arg == '^') die(_("bad revision '%s'"), arg);`
                    // — a marked operand never reaches the pathspec fallback, and keeps
                    // its mark in the message because `setup_revisions()` still holds
                    // the original `argv[i]`.
                    //
                    // `seen_dashdash` is the same gate and it is *not* positional:
                    // `setup_revisions()` scans the whole vector for the separator up
                    // front (see the scan this function opens with), so a `--` anywhere
                    // makes every earlier operand revision-only. That is why
                    // `git diff nosuchthing..HEAD --` is `bad revision`, while the same
                    // operand without the separator is still free to become a pathspec
                    // and gets the `ambiguous argument` wording below instead.
                    if uninteresting || seen_dashdash {
                        eprint!(
                            "{}",
                            super::log::bad_revision_message_in_gated(&repo, s, seen_dashdash)
                        );
                        return Ok(ExitCode::from(128));
                    }
                    // `verify_filename(revs->prefix, argv[i], 1)` — the whole of
                    // it, not an `lstat()`: `looks_like_pathspec()` lets a
                    // wildcard or `:(…)` magic through without a stat, and
                    // `die_verify_filename()` prefers
                    // `maybe_die_on_misspelt_object_name()`'s message, which is
                    // how `git diff nosuchref:f` reads
                    // `fatal: invalid object name 'nosuchref'.` in stock 2.55.0.
                    if let Some(message) =
                        crate::objpath::verify_filename_fatal(&repo, s, true)
                    {
                        eprintln!("fatal: {message}");
                        return Ok(ExitCode::from(128));
                    }
                    in_rev_region = false;
                }
                // The pathspec break of `setup_revisions()` (revision.c:2896-2910):
                //
                // ```c
                // for (j = i; j < argc; j++)
                //         verify_filename(revs->prefix, argv[j], j == i);
                // ```
                //
                // `argc` was already cut at the `--`, and the first element was
                // checked above with the misspelt-revision wording. Every later one,
                // options included, must name something in the worktree — so
                // `git diff README.md main..HEAD` is `main..HEAD: no such path`.
                if was_rev_region && !in_rev_region {
                    let end = args.iter().position(|t| t == "--").unwrap_or(args.len());
                    for t in args.get(arg_idx + 1..end).unwrap_or_default() {
                        if let Some(msg) = crate::setup::verify_filename(t, false) {
                            eprintln!("fatal: {msg}");
                            return Ok(ExitCode::from(128));
                        }
                    }
                }
                paths.push(s.to_string());
            }
        }
    }
    // The anchor list is final once the scan is: `--patience` may have cleared it and
    // a later `--anchored` may have refilled it. It reaches the blob differ through
    // the process-wide slot rather than through a parameter — see
    // [`super::diff_pairs::set_anchor_texts`].
    super::diff_pairs::set_anchor_texts(anchors);

    // A value-taking option left at the end of the command line never reaches its
    // callback: parse-options reports it and exits 129 before any revision or
    // pathspec is looked at.
    if let Some(flag) = pending_value {
        return Ok(missing_value_refusal(&flag));
    }
    // `diff_merges_setup_revs()` (diff-merges.c:184-185), which `setup_revisions()`
    // runs just ahead of `diff_setup_done()` (revision.c:3170-3174): past every
    // positional, ahead of the pickaxe conflicts and of `cmd_diff()`'s unknown-option
    // usage.
    if combined_all_paths && !combine_merges {
        eprintln!("fatal: --combined-all-paths makes no sense without -c or --cc");
        return Ok(ExitCode::from(128));
    }
    // `diff_setup_done()`'s two pickaxe `die()`s, in git's order. They close
    // `setup_revisions()`, so they run once the whole option scan and every
    // positional is behind them — measured against stock 2.55.0, they beat an
    // unknown option in either argv position and lose to a bad positional, to a
    // rejected option *value* and to `diff_opt_find_object()`'s own `error()`,
    // all of which fire while the scan is still running. Both texts and the
    // whole-argv kind scan are [`super::diff_optval`]'s, shared with the two
    // plumbing verbs.
    if super::diff_optval::pickaxe_conflict(args) {
        eprintln!("{}", super::diff_optval::PICKAXE_CONFLICT);
        return Ok(ExitCode::from(128));
    }
    if pickaxe_all && !find_object_ids.is_empty() {
        eprintln!("{}", super::diff_optval::PICKAXE_ALL_OBJFIND_CONFLICT);
        return Ok(ExitCode::from(128));
    }
    // `cmd_diff`'s dispatch (builtin/diff.c:611): with no tree-ish pending the leftover
    // reaches `builtin_diff_files()`, which names it; with one it reaches
    // `builtin_diff_index()`, which prints the usage block alone. `--cached` counts as a
    // pending tree-ish because `cmd_diff` supplies HEAD for it.
    if let Some(arg) = &invalid_arg {
        return Ok(invalid_option(arg, !revs.is_empty() || cached));
    }
    // `diffcore_pickaxe()` compiles the needle once, past the two conflict `die()`s
    // above: `-S` is a literal kwset search unless `--pickaxe-regex` promotes it,
    // `-G` is always a regex, and `--find-object` overrides both because
    // `pickaxe_match()` tests `o->objfind` before it looks at a needle at all.
    // A pattern that will not compile is git's `fatal: invalid regex: …` at 128.
    let mut pickaxe = None;
    if let Some((kind, pat)) = pickaxe_arg {
        match super::diff_pickaxe::compile_needle(pat, kind == b'G' || pickaxe_regex, pickaxe_icase) {
            Ok(needle) if kind == b'S' => pickaxe = Some(super::diff_pickaxe::Kind::Occurrences(needle)),
            Ok(needle) => pickaxe = Some(super::diff_pickaxe::Kind::Grep(needle)),
            Err(msg) => {
                eprintln!("fatal: invalid regex: {msg}");
                return Ok(ExitCode::from(128));
            }
        }
    }
    if !find_object_ids.is_empty() {
        pickaxe = Some(super::diff_pickaxe::Kind::ObjFind(std::mem::take(&mut find_object_ids)));
    }
    paths.extend(trailing_paths);
    // `parse_pathspec()` runs inside `setup_revisions()`, so a rejected element
    // is fatal here — before the tree/index/worktree dispatch below, which for a
    // plain `git diff` builds no `PathspecMatcher` at all and would otherwise
    // meet the failure inside gitoxide's status iterator.
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &paths) {
        eprintln!("fatal: {msg}");
        return Ok(ExitCode::from(128));
    }

    // `symdiff_prepare()` (builtin/diff.c:337-367): a second `REV_CMD_LEFT` is
    // `usage(builtin_diff_usage)`, and so is any plain revision beside a range —
    // "git diff A..B C..D" and "git diff A..B C" are both refused.
    if range_operands > 1 || (range_operands == 1 && other_revisions > 0) {
        return Ok(usage_error());
    }

    // `cmd_diff()` sorts the pending objects into two arrays before it dispatches
    // (builtin/diff.c:576-604):
    //
    // ```c
    // obj = deref_tag(the_repository, obj, NULL, 0);
    // if (!obj)
    //         die(_("invalid object '%s' given."), name);
    // if (obj->type == OBJ_COMMIT)
    //         obj = &repo_get_commit_tree(the_repository,
    //                                     ((struct commit *)obj))->object;
    //
    // if (obj->type == OBJ_TREE) {
    //         …
    //         add_object_array(obj, name, &ent);
    //         …
    // } else if (obj->type == OBJ_BLOB) {
    //         if (2 <= blobs)
    //                 die(_("more than two blobs given: '%s'"), name);
    //         blob[blobs] = entry;
    //         blobs++;
    //
    // } else {
    //         die(_("unhandled object '%s' given."), name);
    // }
    // ```
    //
    // and then (builtin/diff.c:611-631):
    //
    // ```c
    // if (!ent.nr) {
    //         switch (blobs) {
    //         case 0:  builtin_diff_files(&rev, argc, argv); break;
    //         case 1:  if (paths != 1) usage(builtin_diff_usage);
    //                  builtin_diff_b_f(&rev, argc, argv, blob); break;
    //         case 2:  if (paths) usage(builtin_diff_usage);
    //                  builtin_diff_blobs(&rev, argc, argv, blob); break;
    //         default: usage(builtin_diff_usage);
    //         }
    // }
    // else if (blobs)
    //         usage(builtin_diff_usage);
    // ```
    //
    // So a blob operand is not a tree-ish that failed to peel — it is its own
    // arm, and every shape but "one blob and exactly one path" or "two blobs and
    // no path" is the plain usage block at 129. Without this the blob fell through
    // to the tree dispatch below and surfaced gitoxide's "was blob while trying to
    // peel to tree" at exit 1. Only a blob (or a type git refuses outright) is
    // intercepted here; a tree-ish operand takes exactly the path it always did.
    //
    // The loop reads `entry->item` — the object `setup_revisions()` already
    // attached to the pending entry — and `entry->name` only to *name* it in a
    // `die()`. It does not resolve the name a second time, so this classification
    // costs no second trip through `get_oid_basic()` and therefore no second
    // ambiguity warning. [`crate::objname::resolve_quiet`] is that distinction:
    // `revs` holds names already resolved (and already warned about) in the
    // operand loop above, so warning again here made `git diff <40-hex-ref>` say
    // twice what stock says once.
    let mut blob_ops: Vec<BlobOperand> = Vec::new();
    let mut trees = 0usize;
    for name in &revs {
        let Some(id) = crate::objname::resolve_quiet(&repo, name) else {
            continue;
        };
        let Ok(object) = repo.find_object(id) else {
            continue;
        };
        // `deref_tag()` walks the whole tag chain; a chain that cannot be walked is
        // git's NULL and the `die()` above it.
        let Ok(peeled) = object.peel_tags_to_end() else {
            crate::git_fatal!("invalid object '{name}' given.");
        };
        match peeled.kind {
            // `repo_get_commit_tree()`: a commit *is* its tree from here on.
            gix::object::Kind::Commit | gix::object::Kind::Tree => trees += 1,
            gix::object::Kind::Blob => {
                if blob_ops.len() >= 2 {
                    crate::git_fatal!("more than two blobs given: '{name}'");
                }
                blob_ops.push(blob_operand(&repo, name, peeled.id));
            }
            gix::object::Kind::Tag => crate::git_fatal!("unhandled object '{name}' given."),
        }
    }
    // `builtin_diff_blobs()` (builtin/diff.c:111-134): two blob operands and no
    // pathspec, queued as one pair and run through the ordinary diffcore.
    let mut blob_pair: Option<Delta> = None;
    let mut blob_run = false;
    if !blob_ops.is_empty() {
        // `paths` is `rev.prune_data.nr`, the pathspec elements — the `--`-separated
        // tail included, which is why this is read after `trailing_paths` merged in.
        let two_blobs_no_path = trees == 0 && blob_ops.len() == 2 && paths.is_empty();
        let blob_vs_file = trees == 0 && blob_ops.len() == 1 && paths.len() == 1;
        if !two_blobs_no_path && !blob_vs_file {
            return Ok(usage_error());
        }
        if blob_vs_file {
            // `builtin_diff_b_f()` (builtin/diff.c:81-113): the one pathspec is a literal path
            // of the work tree, and a blob named without a path or a mode takes the file's.
            use std::os::unix::fs::PermissionsExt;
            let path = crate::pathspec::prefix_path(&repo, paths[0].as_str().into()).map_err(crate::fatal::die)?;
            let root = repo.workdir().ok_or_else(|| crate::fatal::need_work_tree())?;
            let meta = match std::fs::symlink_metadata(root.join(gix::path::from_bstr(path.as_bstr()))) {
                Ok(meta) => meta,
                Err(e) => crate::git_fatal!("failed to stat '{path}': {}", crate::external::strerror(&e)),
            };
            let kind = match () {
                () if meta.is_symlink() => EntryKind::Link,
                () if meta.is_file() && meta.permissions().mode() & 0o100 != 0 => EntryKind::BlobExecutable,
                () if meta.is_file() => EntryKind::Blob,
                () => crate::git_fatal!("'{path}': not a regular file or symlink"),
            };
            let one = &blob_ops[0];
            let (old_path, old_kind) = match one.found {
                true => (one.path.clone(), one.kind),
                false => (path.clone(), kind),
            };
            // `stuff_change()` swaps the ids under `-R` but not their `oid_valid`
            // (builtin/diff.c:62-76), so the pre-image is the null id taken for a real one, and
            // the first read of the pair dies.
            if reverse {
                crate::git_fatal!("unable to read {}", repo.object_hash().null());
            }
            let mut d = Delta::plain(path, Some((one.id, old_kind)), NewSide::Worktree(kind));
            if old_path != d.path {
                d.src_path = Some(old_path);
            }
            blob_pair = Some(d);
        }
        blob_run = true;
    }
    if let [one, two] = &blob_ops[..] {
        let (one, two) = (one, two);
        // ```c
        //         if (!is_null_oid(old_oid) && !is_null_oid(new_oid) &&
        //             oideq(old_oid, new_oid) && (old_mode == new_mode))
        //                 return;
        // ```
        //
        // `stuff_change()` (builtin/diff.c:53-55) queues nothing for two names of
        // the same content, so the run prints nothing and exits 0.
        if !(one.id == two.id && one.kind == two.kind) {
            let mut d = Delta::plain(
                two.path.clone(),
                Some((one.id, one.kind)),
                NewSide::Blob(two.id, two.kind),
            );
            // git's two filespecs carry a path each — `blob_path()`, which is the
            // operand's `oc.path` or, for a raw object name, the name itself — so a
            // pair naming two different paths renders `a/<one>` against `b/<two>`.
            if one.path != two.path {
                d.src_path = Some(one.path.clone());
            }
            blob_pair = Some(d);
        }
    }

    // Apply the `diff.algorithm` default only when no `--minimal`/`--histogram`/
    // `--patience`/`--diff-algorithm=` flag set the algorithm on the command line
    // (git's precedence).
    if algorithm.is_none() {
        if let Some(a) = config_algorithm {
            algorithm = Some(a);
        }
    }

    // `diff_setup_done()`: --name-only / --name-status / -s are mutually exclusive
    // and, when present, suppress every other output format.
    // `HAS_MULTI_BITS(options->output_format & (DIFF_FORMAT_NAME |
    // DIFF_FORMAT_NAME_STATUS | DIFF_FORMAT_CHECKDIFF | DIFF_FORMAT_NO_OUTPUT))`.
    // `--check` is `DIFF_FORMAT_CHECKDIFF`, one of the four, which is why the message
    // names it.
    if (fmt & (F_NAME | F_NAME_STATUS | F_NO_OUTPUT)).count_ones() + u32::from(check) > 1 {
        eprintln!(
            "fatal: options '--name-only', '--name-status', '--check', and '-s' cannot be used together"
        );
        return Ok(ExitCode::from(128));
    }
    // The clearing that follows the check names only three of the four: `-s` is an
    // assignment, so by the time it is read there is nothing left to clear, and a
    // format that arrives *after* it survives — measured, `git diff -s --stat` prints
    // the stat block and `git diff -s --raw` prints the raw records.
    if fmt & (F_NAME | F_NAME_STATUS) != 0 || check {
        fmt &= !(F_RAW | F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT | F_PATCH);
    }
    // `--name-only`/`--name-status` suppress `--summary`, but `-s` does not.
    if fmt & (F_NAME | F_NAME_STATUS) != 0 {
        fmt &= !F_SUMMARY;
    }
    // `cmd_diff()` (builtin/diff.c): the patch default only fills an output format
    // that is still *empty*, and `--check` has already put `DIFF_FORMAT_CHECKDIFF`
    // there — which is why `git diff --check` prints checkdiff lines and no patch.
    if fmt == 0 && !check {
        fmt = F_PATCH;
    }

    // `revs->combine_merges` as `run_diff_files()` reads it, now that the format is
    // settled. `-c`/`--cc` raise it outright; otherwise `builtin_diff_files()` raises
    // it for the patch format when no `--base`/`--ours`/`--theirs` was given:
    //
    // ```c
    // if (revs->max_count == -1 &&
    //     (revs->diffopt.output_format & DIFF_FORMAT_PATCH))
    //         diff_merges_set_dense_combined_if_unset(revs);
    // ```
    //
    // (builtin/diff.c:280-282.) `diff_setup_done()` has already cleared
    // `DIFF_FORMAT_PATCH` under `--name-only`/`--name-status`/`--check`, so those
    // never combine unless asked to. `--quiet` is `flags.quick`, which
    // `diff_setup_done()` turns into `DIFF_FORMAT_NO_OUTPUT` (diff.c:5348-5353), so it
    // does not combine either. `--cached` and the tree forms never read it
    // here; against one revision it is [`oneway_combined_path`]'s.
    let diff_files_shape = revs.is_empty() && !cached && !blob_run;
    let files_combine =
        diff_files_shape && (combine_merges || (!quiet && unmerged_stage.is_none() && fmt & F_PATCH != 0));
    let mut files_combined: Vec<CombinedPath> = Vec::new();

    // `builtin_diff_tree()` (builtin/diff.c:196):
    //
    // ```c
    // /*
    //  * We saw two trees, ent0 and ent1.  If ent1 is uninteresting,
    //  * swap them.
    //  */
    // if (ent1->item->flags & UNINTERESTING)
    //         swap = 1;
    // oid[swap] = &ent0->item->oid;
    // oid[1 - swap] = &ent1->item->oid;
    // ```
    //
    // The one place a `^` mark is visible in this command's *output* rather than only
    // in its diagnostics: `git diff HEAD ^HEAD~1` diffs `HEAD~1` against `HEAD`, not
    // the other way round. It reads `ent1` alone, so `^A ^B` swaps and `^A B` does not.
    if revs.len() == 2 && revs_uninteresting.get(1) == Some(&true) {
        revs.swap(0, 1);
    }

    // `cmd_diff()` rejects `--cached`/`--staged` with two or more revisions as a
    // usage error (129), printing the full usage stream — this is checked after
    // `setup_revisions()`, so an earlier ambiguous positional (128) wins.
    if cached && revs.len() >= 2 {
        return Ok(usage_error());
    }

    // `--merge-base`: `builtin_diff_index()` (one tree-ish, or `--cached`) and
    // `builtin_diff_tree()` (two) replace the first operand with
    // `diff_get_merge_base()`'s answer (diff-lib.c), whose second child is the
    // other operand or `HEAD`. Three or more operands reach neither and are the
    // usage block; none at all reaches `builtin_diff_files()`, which names the
    // option it does not know.
    if merge_base {
        // `builtin_diff_blobs()` leaves the word in argv and `usage()`s on it.
        if blob_run {
            return Ok(usage_error());
        }
        if revs.is_empty() && !cached {
            return Ok(invalid_option("--merge-base", false));
        }
        if revs.len() > 2 {
            return Ok(usage_error());
        }
        if range_operands > 0 || revs_uninteresting.iter().any(|&u| u) {
            eprintln!("fatal: --merge-base does not work with ranges");
            return Ok(ExitCode::from(128));
        }
        let mut children: Vec<&str> = revs.iter().map(String::as_str).collect();
        // `--cached` with no operand pends `HEAD` itself, and the missing
        // second child is `HEAD` again.
        while children.len() < 2 {
            children.push("HEAD");
        }
        // `lookup_commit_reference()` reports a child that does not peel to a
        // commit, and `repo_get_merge_bases()` then has nothing to answer with.
        let mut commits = Vec::with_capacity(2);
        for name in &children {
            let id = crate::objname::resolve_quiet(&repo, name)
                .ok_or_else(|| anyhow::anyhow!("unable to get {name}"))?;
            match repo.find_object(id)?.peel_tags_to_end() {
                Ok(o) if o.kind == gix::object::Kind::Commit => commits.push(o.id),
                Ok(o) => {
                    eprintln!("error: object {} is a {}, not a commit", o.id, o.kind);
                    eprintln!("fatal: no merge base found");
                    return Ok(ExitCode::from(128));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let bases = repo.merge_bases_many(commits[0], &[commits[1]]).unwrap_or_default();
        match bases.len() {
            0 => {
                eprintln!("fatal: no merge base found");
                return Ok(ExitCode::from(128));
            }
            1 => {}
            _ => {
                eprintln!("fatal: multiple merge bases found");
                return Ok(ExitCode::from(128));
            }
        }
        let base = bases[0].detach().to_hex().to_string();
        match revs.first_mut() {
            Some(first) => *first = base,
            None => revs.push(base),
        }
    }

    // `diff_set_mnemonic_prefix()` (diff.c:3720-3726):
    //
    // ```c
    // void diff_set_mnemonic_prefix(struct diff_options *options, const char *a, const char *b)
    // {
    //         if (!options->a_prefix)
    //                 options->a_prefix = a;
    //         if (!options->b_prefix)
    //                 options->b_prefix = b;
    // }
    // ```
    //
    // Only a slot `diff_setup()` left NULL is filled, so config and the
    // `--*-prefix` flags both win, per side. git calls it from whichever
    // comparison the command ended up running, and the letter names that
    // comparison's two ends:
    //
    //   * `run_diff_files()` — `i/` vs `w/` (diff-lib.c:121), which is bare
    //     `git diff`: the index against the worktree.
    //   * `run_diff_index()` — `c/` vs `i/` when `--cached`, `c/` vs `w/`
    //     otherwise (diff-lib.c:663), which is `git diff <commit>`.
    //   * `builtin_diff_no_index()` — `1/` vs `2/` (diff-no-index.c:425), handled
    //     in [`super::diff_no_index`].
    //   * `builtin_diff_b_f()` — `o/` vs `w/` (builtin/diff.c:100), a blob against
    //     a file; this port refuses a blob operand before reaching it.
    //
    // A tree-against-tree comparison — `git diff <commit> <commit>`, `A...B`, and
    // the three-or-more-revision combined form — has no such call, so it falls
    // through to `builtin_diff()`'s own `diff_set_mnemonic_prefix(o, "a/", "b/")`
    // (diff.c:3838) and stays `a/`/`b/` even with the key on. `--cc` output goes
    // further and never consults the option at all: `show_combined_header()` reads
    // `opt->a_prefix ? opt->a_prefix : "a/"` (combine-diff.c:931-932).
    //
    // Every letter here was read back from stock git 2.55.0 rather than inferred.
    {
        let (a, b): (&[u8], &[u8]) = if blob_run {
            // `builtin_diff_b_f()` (builtin/diff.c:100); two blobs make no mnemonic call.
            match blob_ops.len() {
                1 => (b"o/", b"w/"),
                _ => (b"a/", b"b/"),
            }
        } else if cached {
            (b"c/", b"i/")
        } else if revs.len() >= 2 {
            // Tree vs tree: no mnemonic call, so `builtin_diff()`'s fallback.
            (b"a/", b"b/")
        } else if revs.len() == 1 {
            (b"c/", b"w/")
        } else {
            (b"i/", b"w/")
        };
        // The call is unconditional in git — it is only ever a no-op because
        // `diff_setup()` already filled both slots whenever the key is off.
        src_prefix.get_or_insert_with(|| a.to_vec());
        dst_prefix.get_or_insert_with(|| b.to_vec());
    }
    // `builtin_diff()`'s own `diff_set_mnemonic_prefix(o, "a/", "b/")` (diff.c:3838):
    // the last resort for a slot nothing above claimed.
    let mut src_prefix = src_prefix.unwrap_or_else(|| b"a/".to_vec());
    let mut dst_prefix = dst_prefix.unwrap_or_else(|| b"b/".to_vec());

    // Three or more revisions request a dense combined ("--cc") diff of the first
    // revision against the rest, exactly like `builtin_diff_combined()`
    // (builtin/diff.c:211) handing them to `diff_tree_combined()`
    // (combine-diff.c:1491).
    //
    // `diff_tree_combined()` serves the requested formats from two different
    // sources. The stat family is "computed solely against the first parent"
    // (combine-diff.c:1370-1377, 1571-1584): an ordinary two-tree diff of parent 0
    // against the result, flushed through a *copy* of the diff options before
    // anything combined is printed. Raw/name/name-status and the patch come from
    // the combined path set instead. So the revisions are rewritten here to that
    // first-parent pair and the format mask is narrowed to the stat family, letting
    // the ordinary machinery below render the stat half; the combined half is
    // appended once it has.
    let combined = !cached && revs.len() >= 3;
    // `show_combined_header()` reads `opt->a_prefix`/`opt->b_prefix` as they were
    // configured, so the pair is captured before `-R` swaps them for the ordinary
    // pair machinery below.
    let mut combined_req = CombinedRequest {
        result: String::new(),
        parents: Vec::new(),
        fmt,
        reverse,
        a_prefix: src_prefix.clone(),
        b_prefix: dst_prefix.clone(),
        // `diff_merges_set_dense_combined_if_unset()` (builtin/diff.c:227): only a
        // `-c` already on the line keeps the sparse form.
        dense: !combine_merges || dense_combined,
    };
    if combined {
        // `builtin_diff_combined()`: the result is `ent[first_non_parent]` and every
        // other entry is a parent, in order.
        let Some(result) = (0..revs.len()).find(|i| !parent_only_revs.contains(i)) else {
            eprintln!("fatal: no merge given, only parents.");
            return Ok(ExitCode::from(128));
        };
        combined_req.result = revs[result].clone();
        combined_req.parents =
            revs.iter().enumerate().filter(|(i, _)| *i != result).map(|(_, r)| r.clone()).collect();
        revs = vec![combined_req.parents[0].clone(), combined_req.result.clone()];
        fmt &= F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT | F_SUMMARY | F_DIRSTAT;
    }

    // `--base`/`--ours`/`--theirs` are read by `builtin_diff_files()` alone
    // (builtin/diff.c:252). The other three entry points scan the same leftover
    // arguments with their own loops — `builtin_diff_index()` accepts only
    // `--cached`/`--merge-base`, `builtin_diff_tree()` only `-m` — and every one of
    // them answers an unknown leading `-` with `usage(builtin_diff_usage)`.
    if unmerged_stage.is_some() && (cached || !revs.is_empty()) {
        return Ok(usage_error());
    }

    // ---- collect the normalized change list -------------------------------
    let hash_kind = repo.object_hash();
    let mut deltas: Vec<Delta> = Vec::new();
    let mut worktree_mode = false;
    let mut cache;
    // The pre-image tree, kept so `--find-copies-harder` can add the unmodified
    // pairs git's tree walk emits under `DIFF_OPT_FIND_COPIES_HARDER`.
    let mut old_tree_id: Option<ObjectId> = None;

    if blob_run && blob_ops.len() == 2 {
        // `builtin_diff_blobs()` queues the one pair itself and goes straight to
        // `diffcore_std()`/`diff_flush()`; there is no tree, index or worktree to
        // walk, and no pathspec — the arity check above already refused one. Two
        // names for the same content queue nothing at all, which is an empty diff
        // and exit 0.
        deltas.extend(blob_pair.take());
        cache = repo.diff_resource_cache_for_tree_diff()?;
    } else if cached {
        // No second revision can reach here: `cmd_diff()`'s `--cached` arity check
        // above returns `usage_error()` (129) for `revs.len() >= 2` before any of this
        // runs, so the tree-vs-index collection below always has exactly one endpoint.
        // One resolution for the one pending tree, as `cmd_diff()` has.
        let tree_id = tree_id_for(&repo, revs.first())?;
        old_tree_id = Some(tree_id);
        collect_tree_index(&repo, tree_id, &mut deltas, ita_invisible)?;
        cache = repo.diff_resource_cache_for_tree_diff()?;
    } else if revs.len() == 2 {
        let old_tree = rev_object(&repo, revs[0].as_str())?.peel_to_tree()?;
        old_tree_id = Some(old_tree.id);
        let new_tree = rev_object(&repo, revs[1].as_str())?.peel_to_tree()?;
        let changes =
            repo.diff_tree_to_tree(Some(&old_tree), Some(&new_tree), Some(gix::diff::Options::default()))?;
        for change in changes {
            collect_tree_change(change, &mut deltas)?;
        }
        cache = repo.diff_resource_cache_for_tree_diff()?;
    } else {
        let workdir = repo
            .workdir()
            .ok_or_else(|| crate::fatal::need_work_tree())?
            .to_owned();
        if blob_run {
            deltas.extend(blob_pair.take());
        } else if revs.len() == 1 {
            old_tree_id = Some(tree_id_for(&repo, revs.first())?);
            collect_tree_worktree(
                &repo,
                &revs[0],
                &paths,
                &mut deltas,
                ignore_submodules.status_mode(),
            )?;
        } else {
            collect_index_worktree(
                &repo,
                &workdir,
                &paths,
                &mut deltas,
                ignore_submodules.status_mode(),
                ita_invisible,
                unmerged_stage,
                files_combine,
                &mut files_combined,
            )?;
            // `run_diff_files()` walks the index in order, so the combined paths
            // print in path order.
            files_combined.sort_by(|a, b| a.path.cmp(&b.path));
        }
        // The gitlinks this pass hands to `match_stat_with_submodule()`
        // (diff-lib.c:88-107), each of which is a child `git status` inside the
        // submodule — and a second reader of `diff.submodule`.
        if !blob_run {
            submodule_probe_warnings(
                &repo,
                &workdir,
                &paths,
                &mut ignore_submodules,
                fmt & F_PATCH != 0,
            );
        }
        // The side the platform resolves by *reading the path* rather than by id.
        // `-R` swaps the two filespecs, so the worktree side becomes the pre-image
        // and the root has to travel with it.
        cache = repo.diff_resource_cache(
            Mode::ToGit,
            if reverse {
                WorktreeRoots {
                    old_root: Some(workdir.clone()),
                    new_root: None,
                }
            } else {
                WorktreeRoots {
                    old_root: None,
                    new_root: Some(workdir.clone()),
                }
            },
        )?;
        // Every worktree side reaches `convert_to_git()` through `diff_populate_filespec()`,
        // which demotes `core.safecrlf=true` to a warning (diff.c:4483-4489).
        super::convert_to_git::demote_roundtrip_die(cache.filter.worktree_filter.options_mut());
        worktree_mode = true;
    }

    // For tree/index sources, apply literal pathspec filtering here (the worktree
    // iterators already filtered via `patterns`).
    if !worktree_mode && !paths.is_empty() {
        let specs = super::log::PathspecMatcher::new(&repo, &paths)?;
        deltas.retain(|d| specs.matches(&d.path));
    }

    // `diff_queue_addremove()` (diff.c:7610) drops a creation or deletion whose one
    // side is a gitlink, and `diff_queue_change()` (diff.c:7663-7665) drops a change
    // whose *both* sides are — in each case only when `is_submodule_ignored()` says
    // so. A gitlink replaced by a blob (or the reverse) therefore survives whatever
    // `--ignore-submodules` says, because one of its two modes is not a gitlink.
    // Both sit inside the tree walk, so the pathspec has already had its say and
    // the `o->prefix` (`--relative`) test below has not.
    if let Some(code) = ignore_submodules.load(&repo, &deltas) {
        return Ok(code);
    }
    deltas.retain(|d| !ignore_submodules.drops(d));

    // `--relative[=<path>]` narrows the change list to what lives under the
    // prefix. The names are shortened later, once every side has been read:
    // stripping here would leave the worktree reads looking for `one.txt` at the
    // repository root.
    //
    // `diff_setup_done()` (diff.c:5270-5275) drops the prefix without the flag, and
    // the test itself is `strncmp(path, prefix, prefix_length)` in
    // `diff_queue_addremove()`, `diff_queue_change()` and `diff_unmerge()`
    // (diff.c:7609-7610, :7654-7655, :7727-7728): a byte prefix, not a directory.
    let relative: Option<String> = relative_name
        .then(|| relative_arg.unwrap_or_else(|| cwd_prefix(&repo)))
        .filter(|p| !p.is_empty());
    if let Some(prefix) = &relative {
        deltas.retain(|d| d.path.starts_with(prefix.as_bytes()));
        files_combined.retain(|cp| cp.path.starts_with(prefix.as_bytes()));
    }

    // `show_modified()`'s combined arm (diff-lib.c:408-424): against one revision
    // and the working tree, `-c`/`--cc` take every path out of the queue that the
    // tree, the index and the file all hold and print it on the spot. See
    // [`oneway_combined_path`]. It runs inside the tree walk, after the pathspec and
    // the `--relative` prefix test and ahead of `-R`, diffcore and every format.
    let mut walk_combined: Vec<CombinedPath> = files_combined;
    if combine_merges && worktree_mode && revs.len() == 1 {
        let index = repo.index_or_empty()?;
        let mut kept: Vec<Delta> = Vec::with_capacity(deltas.len());
        for d in deltas.drain(..) {
            match oneway_combined_path(&repo, &index, &d)? {
                Some(cp) => walk_combined.push(cp),
                None => kept.push(d),
            }
        }
        deltas = kept;
        // An entry the tree and the index agree on, whose file only moved its stat
        // data, is in the queue too ([`collect_tree_worktree`]): `get_stat_data()`
        // hands `show_modified()` the null id for it, so it combines as well, its
        // result the unchanged file. `unpack_trees()` reaches `show_modified()` in
        // index order.
        walk_combined.sort_by(|a, b| a.path.cmp(&b.path));
    }
    // `show_patch_diff()` reads each worktree result as the walk reaches it, ahead
    // of the queue's own reads, and only when the combined patch is what it prints
    // (`show_combined_diff()`, combine-diff.c:1284-1296).
    let combined_die = match !quiet && fmt & (F_RAW | F_NAME | F_NAME_STATUS) == 0 && fmt & F_PATCH != 0 {
        true => convert_combined_results(&repo, &mut walk_combined, allow_textconv, true)?,
        false => None,
    };

    // `diff_setup_done()` (diff.c:4899): the four whitespace-ignoring options and
    // `-I<re>` make "is there a change?" a question only the rendered content can
    // answer, so they raise `flags.diff_from_contents`. `--ignore-blank-lines` is
    // deliberately *not* on that list, and the difference is visible: measured
    // against 2.55.0, `git diff -w --raw` and `git diff -I<re> --raw` print a real
    // post-image object name for a worktree side while `git diff
    // --ignore-blank-lines --raw` prints all-zero.
    // `diff_setup_done()` (diff.c:5360): "External diffs could declare non-identical
    // contents equal", so `--exit-code`/`--quiet` beside an allowed external driver
    // also has to look at what the rendering pass found.
    let from_contents = ws != Whitespace::Keep
        || !ignore.lines.is_empty()
        || (allow_external && want_exit_code);

    // `diffcore_skip_stat_unmatch()` (diff.c:7376-7399), the first pass of
    // `diffcore_std()` (diff.c:7485-7486), which `cmd_diff()` arms through
    // `skip_stat_unmatch = !!diff_auto_refresh_index` (builtin/diff.c:525) for every
    // form but `--no-index`. Only a worktree side lacks an object name, so the tree,
    // index and blob forms never drop anything here. A combined section that died on
    // its conversion ended the walk before `diffcore_std()` was reached.
    //
    // `diff_can_quit_early()` (diff.c:7539-7544) stops the walk at the first pair that
    // sets `has_changes` under `--quiet`, but only when neither `--diff-filter` nor
    // `diff_from_contents` is in play; the pairs behind it are never queued.
    if combined_die.is_some() {
        // The walk died inside `show_patch_diff()`: nothing after the dying path was
        // queued, and the queue is never flushed, so none of its files are read.
        deltas.clear();
    } else if worktree_mode && auto_refresh_index {
        let quick_quit = quiet && diff_filter.is_none() && !from_contents;
        // `rev.diffopt.skip_stat_unmatch - 1`, which decides `refresh_index_quietly()`.
        if skip_stat_unmatch(&repo, &mut deltas, quick_quit)? > 0 {
            *refresh = Some(repo.clone());
        }
    }

    // `-R`: swap the two sides of every pair, before diffcore and every format sees
    // them, the way `diff_change()` does. `diff_unmerge()` (diff.c:7722-7736) never
    // looks at `reverse_diff`, so a `U` pair keeps its sides: the worktree file stays
    // `p->two`, still a rename destination, and `--cached`'s tree entry `p->one`.
    if reverse {
        std::mem::swap(&mut src_prefix, &mut dst_prefix);
        let null = repo.object_hash().null();
        for d in deltas.iter_mut().filter(|d| !d.unmerged) {
            reverse_delta(d, null);
        }
    }

    // `diff_setup_done()` (diff.c:5288): `--find-copies-harder` on its own turns copy
    // detection on. A bare `-C -C` reaches here through the second `-C`, but a lone
    // `--find-copies-harder` sets only the flag, and without this the whole pass —
    // including the unmodified-source pairs below — would never run.
    if ro.find_copies_harder {
        ro.detect_rename = diffcore_rename::DETECT_COPY;
    }
    // `diff_setup_done()`: `--quiet` turns rename and copy detection off outright.
    if quiet {
        ro.detect_rename = 0;
        ro.find_copies_harder = false;
    }
    // `diff_setup_done()`: `diff.renameLimit` fills in an unset `-l`.
    if ro.detect_rename != 0 && ro.rename_limit < 0 {
        ro.rename_limit = rename_limit_default;
    }
    ro.hash_kind = hash_kind;

    // `--find-copies-harder` asks for copies whose source was *not* itself modified.
    // git supplies those by making the tree walk emit unchanged pairs
    // (`DIFF_OPT_FIND_COPIES_HARDER` in `tree-diff.c`); reproduce that by adding one
    // unmodified pair per pre-image blob the change list does not already cover.
    // `diffcore_rename()`'s write-back drops every surviving unmodified pair, so they
    // can only ever act as copy sources.
    if ro.find_copies_harder && ro.detect_rename == diffcore_rename::DETECT_COPY {
        add_unmodified_pairs(&repo, old_tree_id, &paths, worktree_mode, &mut deltas)?;
    }

    // ---- diffcore_std(): break, rename/copy, merge-broken -----------------
    // Sorting here rather than after the filter puts the queue in the path order
    // git's tree walk produces, which is the order the rename passes iterate in.
    deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));
    let mut rename_warnings = diffcore_rename::Warnings::default();
    if ro.detect_rename != 0 || ro.break_opt != -1 {
        rename_warnings =
            run_diffcore_rename(&repo, &mut cache, &mut deltas, &ro, worktree_mode, fmt & F_PATCH != 0)?;
    }

    // `diffcore_pickaxe()` (diff.c:7517), which `diffcore_std()` runs immediately
    // after the rename passes and before `diffcore_order()`.
    if let Some(pickaxe) = &pickaxe {
        let null = repo.object_hash().null();
        if let super::diff_pickaxe::Kind::ObjFind(ids) = pickaxe {
            // `pickaxe_match()` answers the objfind kind from the *recorded* ids and
            // returns before it would fill either filespec, so no content is read.
            deltas.retain(|d| {
                super::diff_pickaxe::objfind_hit(
                    ids,
                    // `DIFF_FILE_VALID(p->one)` and `p->one->oid`: a worktree pre-image
                    // (only `-R` produces one) carries `old_raw_id`, which is that field.
                    d.old.map(|(id, _)| if d.old_worktree { d.old_raw_id.unwrap_or(null) } else { id }),
                    // `DIFF_FILE_VALID(p->two)` and `p->two->oid`.
                    match &d.new {
                        NewSide::Absent => None,
                        NewSide::Blob(id, _) => Some(*id),
                        NewSide::Worktree(_) => Some(d.new_id.unwrap_or(null)),
                    },
                )
            });
        } else {
            // `-S`/`-G` fill both filespecs, so each surviving pair is read once here.
            let objects = repo.objects.clone();
            let pickaxe_workdir = repo.workdir().map(|p| p.to_owned());
            // `pickaxe_match()` (diffcore-pickaxe.c:148-170) resolves each side's
            // `get_textconv()` before it reads anything and then searches
            // `fill_textconv()`'s images, not the raw blobs:
            //
            // ```c
            // if (o->flags.allow_textconv) {
            //         textconv_one = get_textconv(o->repo, p->one);
            //         textconv_two = get_textconv(o->repo, p->two);
            // }
            // …
            // mf1.size = fill_textconv(o->repo, textconv_one, p->one, &mf1.ptr);
            // mf2.size = fill_textconv(o->repo, textconv_two, p->two, &mf2.ptr);
            // ```
            //
            // So `git -c diff.markdown.textconv='tr a-z A-Z <' log -S 'MORE PROSE'`
            // finds the commit and `-S 'more prose'` does not — measured against git
            // 2.55.0, which is the reverse of what searching the blobs answers.
            //
            // This is a second converter pass over the queue: `apply_textconv()`
            // below runs for the *patch*, which is downstream of the filter and sees
            // only the pairs that survived it. git pays the same price — the images
            // `pickaxe_match()` allocates are freed before `diff_flush()` converts
            // again.
            //
            // Not modelled here: `if (textconv_one == textconv_two &&
            // diff_unmodified_pair(p)) return 0;` (diffcore-pickaxe.c:160). It is
            // unreachable in this port — the tree and worktree walks only queue
            // changed pairs, and the unmodified pairs `--find-copies-harder` adds are
            // dropped again by `diffcore_rename()`'s write-back above.
            // One attribute stack for both jobs, the way `diff_filespec_load_driver()`
            // reaches one `attr_check`: `get_textconv()` needs it to find a converter
            // and `diff_filespec_is_binary()` needs it for the driver's `binary`
            // tri-state, whether or not conversion is allowed.
            let mut conv = super::cat_file::Textconv::new(&repo)?;
            let mut hits = Vec::with_capacity(deltas.len());
            for d in deltas.iter() {
                let one_raw = pickaxe_side(&objects, pickaxe_workdir.as_deref(), d, true)?;
                let two_raw = pickaxe_side(&objects, pickaxe_workdir.as_deref(), d, false)?;
                let one = pickaxe_textconv(&mut conv, allow_textconv, d.old_path(), one_raw)?;
                let two = pickaxe_textconv(&mut conv, allow_textconv, &d.path, two_raw)?;
                // `if ((o->pickaxe_opts & DIFF_PICKAXE_KIND_G) && !o->flags.text &&
                //  ((!textconv_one && diff_filespec_is_binary(o->repo, p->one)) ||
                //   (!textconv_two && diff_filespec_is_binary(o->repo, p->two))))
                //         return 0;` (diffcore-pickaxe.c:164-168).
                //
                // `-S` has no such guard: measured against git 2.55.0 over a pair
                // whose post-image carries a NUL byte, `diff --name-only -S NEEDLE`
                // listed it and `-G NEEDLE` did not.
                let skip_binary = matches!(pickaxe, super::diff_pickaxe::Kind::Grep(_))
                    && !ignore.text
                    && (pickaxe_binary_side(&mut conv, d.old_path(), &one, d.judged.0)?
                        || pickaxe_binary_side(&mut conv, &d.path, &two, d.judged.1)?);
                hits.push(!skip_binary && pickaxe.content_hit(one.side.as_deref(), two.side.as_deref()));
            }
            // `DIFF_OPT_PICKAXE_ALL`: one hit keeps the whole queue.
            if !(pickaxe_all && hits.iter().any(|h| *h)) {
                let mut it = hits.into_iter();
                deltas.retain(|_| it.next().unwrap_or(false));
            }
        }
    }

    // `--diff-filter`: keep only deltas whose status letter is selected.
    if let Some(filter) = &diff_filter {
        retain_diff_filter(filter, &mut deltas, |d| (status_char(d), d.score));
    }

    deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));

    // `-O<file>` / `diff.orderFile` (`diffcore_order`): stably reorder the queue so
    // pairs whose path matches an earlier pattern in the order file come first. git
    // runs it last in `diffcore_std()`, after rename detection and `--diff-filter`.
    // `diffcore_order()` opens with `if (!q->nr) return;`, so an order file that
    // cannot be read is only fatal when there is a queue to reorder.
    if let (Some(of), false) = (&order_file, deltas.is_empty()) {
        let order = diff_files::read_order_file(of)?;
        deltas.sort_by_cached_key(|d| diff_files::match_order(&order, d.path.as_slice()));
    }

    // `diffcore_rotate()` (diff.c:6763): re-anchor the queue on the named pair —
    // `--skip-to` drops everything before it, `--rotate-to` wraps it to the end. The
    // comparison is against `p->two->path`, the repository-root relative name, so it
    // runs here rather than after `--relative` has shortened anything. The function
    // opens with `if (!q->nr) return;`, which is why `git diff --skip-to=nowhere` on a
    // clean tree prints nothing and exits 0 instead of dying.
    if let Some((is_skip, target)) = &skip_or_rotate {
        if !deltas.is_empty() {
            match deltas.iter().position(|d| d.path == *target) {
                Some(k) if *is_skip => deltas.drain(..k).for_each(drop),
                Some(k) => deltas.rotate_left(k),
                None => {
                    let mut msg = b"fatal: No such path '".to_vec();
                    msg.extend_from_slice(target.as_slice());
                    msg.extend_from_slice(b"' in the diff\n");
                    std::io::stderr().lock().write_all(&msg)?;
                    // `die()`: `refresh_index_quietly()` is never reached.
                    refresh.take();
                    return Ok(ExitCode::from(128));
                }
            }
        }
    }

    // `userdiff_find_by_path()` for every queued pair, on the repository-relative
    // names — `run_diff()` reads `attr_path` off `p->one->path` before
    // `strip_prefix()` shortens anything (diff.c:5036-5038), and `--relative`'s
    // shortening here happens later still.
    let lookups = crate::unpack_sparse::HeldLookups::new(&repo);
    let mut drivers = DriverCache::new(&repo)?;
    resolve_drivers(&mut drivers, &mut deltas)?;

    // ---- analyze every delta once -----------------------------------------
    // `--quiet`/`-s` produce no output, so the patch bodies are never needed.
    let workdir = repo.workdir().map(|p| p.to_owned());
    // `diff_flush()` (diff.c:6828): `--quiet`/`-s` produce no output, but with
    // `diff_from_contents` and `--exit-code` git still runs the patch machinery with
    // its output redirected to `/dev/null` purely to learn the exit status.
    let exit_needs_patch = (quiet || fmt & F_NO_OUTPUT != 0) && want_exit_code && from_contents;
    // `diff_flush()` (diff.c:7210): under `diff_from_contents` the raw/name formats
    // run every pair through `diff_flush_patch_quietly()` first and skip the ones
    // that report no change, so they too need the patch machinery.
    let names_need_patch = from_contents && !quiet && fmt & (F_RAW | F_NAME | F_NAME_STATUS) != 0;
    let want_patch =
        (fmt & F_PATCH != 0 || check || exit_needs_patch || names_need_patch) && (!quiet || exit_needs_patch);
    // Analysis reads both sides of every changed file, so it runs only for the
    // formats that consume it: the counts (`--numstat`/`--stat`/`--shortstat`)
    // and the patch body. `--name-only`, `--name-status`, `--raw` and `--summary`
    // render from the change list alone, and paying for blob reads there is pure
    // waste — the same reason `--quiet` skips it.
    // `--check` walks the same hunks the patch body is built from, so it needs
    // the analysis even though it prints no patch.
    // `--dirstat` needs the analysis too: its `lines` mode reads the same counts
    // the stat formats do, and its default mode needs each pair's content damage.
    let want_dirstat = fmt & F_DIRSTAT != 0;
    let want_analysis = check
        || want_dirstat
        || exit_needs_patch
        || names_need_patch
        || fmt & (F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT | F_PATCH) != 0;
    // `fill_textconv()` is reached from `builtin_diff()` and `emit_rewrite_diff()`
    // and from nowhere else: `builtin_diffstat()`, `run_checkdiff()`,
    // `show_dirstat()` and every name/raw format read the filespec straight. So a
    // `--stat`-only or `--raw`-only run never starts a converter, and a converter
    // that would have died never gets the chance — measured against git 2.55.0,
    // `git -c diff.markdown.textconv=false diff --raw HEAD~2 HEAD~1` prints the raw
    // record and exits 0 while the same command with `-p` is fatal.
    if allow_textconv && (fmt & F_PATCH != 0 || exit_needs_patch) {
        apply_textconv(&repo, &mut drivers, &mut deltas, repo.workdir())?;
    }

    // `run_diff()`, `run_diffstat()` and `run_checkdiff()` each begin a pair with
    // `diff_fill_oid_info()` on both sides, so the first pair whose worktree file
    // cannot be hashed ends the command there: what the formats printed for the
    // pairs ahead of it stays, nothing after it is reached. See [`first_unhashable`].
    // `show_dirstat()` reads the filespecs without filling them and is left alone;
    // `--dirstat=lines` is `show_dirstat_by_line()` over the diffstat.
    let counts = fmt & (F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT) != 0 || want_dirstat && dirstat.by_line;
    let fills_oids = check || exit_needs_patch || names_need_patch || counts || fmt & F_PATCH != 0;
    let unhashable = match (!quiet || exit_needs_patch) && fills_oids {
        true => {
            use super::filespec::Flush;
            let env = match allow_external {
                true => external_diff_program(&repo)?,
                false => None,
            };
            let quiet_patch = exit_needs_patch || names_need_patch;
            let pairs = deltas.iter().map(|d| {
                d.threshold_pair(
                    allow_textconv,
                    match () {
                        () if check => Flush::Check,
                        () if counts && !quiet_patch => Flush::Stat,
                        () if allow_external && external_for_pair(d, env.as_ref()).is_some() => match counts {
                            true => Flush::Stat,
                            false => Flush::External,
                        },
                        () => Flush::Patch { rewrite: false, text: ignore.text, loads: binary, irreversible_delete: ignore.irreversible_delete },
                    },
                )
            });
            Unhashable::or_threshold(first_unhashable(workdir.as_deref(), &deltas), &repo, pairs)?
        }
        false => None,
    };
    ignore.loaded = check || binary && !counts;
    let analyzed = unhashable.as_ref().map_or(deltas.len(), |u| u.index);
    let mut analyses: Vec<Analysis> = Vec::new();
    if (!quiet || exit_needs_patch) && want_analysis {
        analyses = analyze_all(
            &repo,
            &mut cache,
            &deltas[..analyzed],
            ctx,
            ws,
            indent_heuristic,
            hash_kind,
            workdir.as_deref(),
            want_patch,
            algorithm,
            worktree_mode,
            reverse,
            want_dirstat && !dirstat.by_line && !dirstat.by_file,
            // Only a rendered patch carries the payload, so a `--stat`-only run with
            // `--binary` reads nothing extra.
            binary && want_patch,
            func_context,
            &ignore,
        )?;
    }
    // `builtin_checkdiff()` (diff.c:4296-4307) runs xdiff with its own zeroed
    // `xpp`/`xecfg`: `xpp.flags = 0`, no `ignore_regex`, `ctxlen = 1`. So neither
    // `-w`/`-b`/`--ignore-*`, `-I`, `--ignore-blank-lines`, the diff algorithm nor
    // the indent heuristic changes which added lines `--check` inspects, and it
    // asks `diff_filespec_is_binary()` without `--text`. The analysis above was
    // built with every one of them, so the check gets one of its own when any is set.
    let check_analyses: Option<Vec<Analysis>> = match check
        && !quiet
        && !combined
        && (ws != Whitespace::Keep
            || indent_heuristic
            || algorithm.is_some()
            || ignore.blank_lines
            || !ignore.lines.is_empty()
            || ignore.text)
    {
        true => Some(analyze_all(
            &repo,
            &mut cache,
            &deltas[..analyzed],
            1,
            Whitespace::Keep,
            false,
            hash_kind,
            workdir.as_deref(),
            true,
            None,
            worktree_mode,
            reverse,
            false,
            false,
            false,
            &IgnoreOpts { loaded: true, ..IgnoreOpts::default() },
        )?),
        false => None,
    };

    let passes: Vec<super::filespec::Pass> = {
        use super::filespec::Pass;
        let shown = !quiet || exit_needs_patch;
        [
            (names_need_patch || exit_needs_patch, Pass::Patch),
            (shown && check, Pass::Check),
            (shown && counts, Pass::Stat),
            (shown && want_dirstat && !dirstat.by_line && !dirstat.by_file, Pass::Dirstat),
            (shown && !exit_needs_patch && fmt & F_PATCH != 0, Pass::Patch),
        ]
        .into_iter()
        .filter_map(|(runs, pass)| runs.then_some(pass))
        .collect()
    };
    let flushed: Vec<_> = deltas.iter().take(analyzed).filter_map(Delta::flush_pair).collect();
    // A diff of two trees or two blobs reads no index.
    let flush_order = |held: Vec<crate::unpack_sparse::Lookup>| {
        super::filespec::flush_lookups(&repo, cached || worktree_mode, &flushed, &passes, &held)
    };

    // `external_diff()` (diff.c:5026), read once for the whole command as git's
    // function-scoped static is.
    let ext_program = match allow_external {
        true => external_diff_program(&repo)?,
        false => None,
    };

    // `run_diff()` splits a type change into a deletion patch and a creation patch
    // (diff.c:5052) — but only for the patch formats, so the split lives beside
    // `deltas` rather than in it. The entry is `None` for every pair git renders
    // whole, which is all of them in the overwhelmingly common case; the two halves
    // are analyzed here so the patch loop has hunks for each.
    let mut splits: Vec<Option<(Delta, Analysis, Delta, Analysis)>> = Vec::new();
    // `if (!pgm && ... (S_IFMT & one->mode) != (S_IFMT & two->mode))`: with an
    // environment or configured external program in play the pair goes to the driver
    // whole. A `diff.<driver>.command` reached through the path's attribute does not
    // suppress the split — `run_diff()` tests `pgm` before either half re-resolves
    // the attribute.
    if want_patch && ext_program.is_none() && deltas.iter().any(Delta::type_changed) {
        // The deletion half's post-image is git's invalid filespec — no content at
        // all. A worktree diff's blob platform resolves a null object id by *reading
        // the path*, which for a type change is the file that replaced the old one,
        // so that half is analyzed through a platform with no worktree root, where a
        // null id really is empty. The creation half keeps the caller's platform,
        // since its post-image is exactly the worktree file.
        let mut null_cache = repo.diff_resource_cache_for_tree_diff()?;
        // `-R` swaps which half owns the worktree: the deletion half's *pre*-image is
        // then the file, and the creation half's pre-image is the invalid filespec.
        let reversed_worktree = reverse && worktree_mode;
        for delta in &deltas[..analyzed] {
            splits.push(match split_type_change(delta) {
                Some((del, add)) => {
                    let (del_an, add_an) = if reversed_worktree {
                        let del_an = analyze(
                            &mut cache,
                            &repo.objects,
                            &del,
                            ctx,
                            ws,
                            indent_heuristic,
                            hash_kind,
                            workdir.as_deref(),
                            true,
                            algorithm,
                            None,
                            false,
                            binary,
                            func_context,
                            &ignore,
                        )?;
                        let add_an = analyze(
                            &mut null_cache,
                            &repo.objects,
                            &add,
                            ctx,
                            ws,
                            indent_heuristic,
                            hash_kind,
                            None,
                            true,
                            algorithm,
                            None,
                            false,
                            binary,
                            func_context,
                            &ignore,
                        )?;
                        (del_an, add_an)
                    } else {
                        let del_an = analyze(
                            &mut null_cache,
                            &repo.objects,
                            &del,
                            ctx,
                            ws,
                            indent_heuristic,
                            hash_kind,
                            None,
                            true,
                            algorithm,
                            None,
                            false,
                            binary,
                            func_context,
                            &ignore,
                        )?;
                        let add_an = analyze(
                            &mut cache,
                            &repo.objects,
                            &add,
                            ctx,
                            ws,
                            indent_heuristic,
                            hash_kind,
                            workdir.as_deref(),
                            true,
                            algorithm,
                            None,
                            false,
                            binary,
                            func_context,
                            &ignore,
                        )?;
                        (del_an, add_an)
                    };
                    Some((del, del_an, add, add_an))
                }
                None => None,
            });
        }
    }
    /// The pairs a patch format renders for one queued delta: the delta itself, or
    /// the deletion/creation halves of a type change.
    fn patch_steps<'a>(
        delta: &'a Delta,
        an: &'a Analysis,
        split: Option<&'a (Delta, Analysis, Delta, Analysis)>,
    ) -> Vec<(&'a Delta, &'a Analysis)> {
        match split {
            Some((del, del_an, add, add_an)) => vec![(del, del_an), (add, add_an)],
            None => vec![(delta, an)],
        }
    }

    // With no explicit `--abbrev`, the `index` line honors `core.abbrev`
    // (git's DEFAULT_ABBREV / auto), not a hardcoded 7. `--full-index` still
    // wins at render time regardless of this length.
    if !abbrev_explicit {
        abbrev = crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex());
    }

    let r = Render {
        raw_abbrev: raw_abbrev.unwrap_or(abbrev),
        abbrev,
        full_index,
        binary,
        text: ignore.text,
        irreversible_delete,
        z,
        src_prefix,
        dst_prefix,
        indicators,
        hash_kind,
    };

    // `--color[=<when>]` and `--no-color`, falling back to `color.diff` /
    // `diff.color` / `color.ui` and the terminal test.
    let colors = diff_color::DiffColors::resolve(&repo, diff_color::resolve_color(&repo, color_when));
    let ws_rule = diff_color::whitespace_rule_cfg(&repo);
    // One `whitespace` check for the run, which `--check` and the patch share as git's
    // one `attr_whitespace_rule` (ws.c:84-90), built by its first lookup.
    let mut ws_rules: Option<WsRules<'_>> = None;
    // `run_checkdiff()` resolves the `whitespace` attribute through `attr_path`
    // (diff.c:5122-5133 at v2.55.0), which is the pair's post-image name *before*
    // `strip_prefix()` shortens the printed one — so the lookup has to happen ahead
    // of the `--relative` rewrite below, whose whole job is to shorten `d.path`.
    // `ll_merge_marker_size()` reads the same `attr_path` (diff.c:4277).
    // A lookup that dies is `whitespace_rule()`'s `die()`, raised when the check
    // reaches that pair.
    let check_rules: Option<Vec<Result<(u32, usize), String>>> = (check && !quiet && !combined).then(|| {
        let rules = ws_rules.get_or_insert_with(|| WsRules::new(&repo));
        let mut found = Vec::with_capacity(deltas.len());
        for d in &deltas {
            let rule = match d.unmerged {
                // `run_checkdiff()` returns before either lookup (diff.c:5097-5100).
                true => Ok((ws_rule, super::diff_files::DEFAULT_CONFLICT_MARKER_SIZE)),
                false => rules.rule(d.path.as_bstr()).map(|rule| (rule, rules.marker_size(d.path.as_bstr()))),
            };
            let died = rule.is_err();
            found.push(rule);
            if died {
                break;
            }
        }
        found
    });
    let extra = match move_word.resolve(&repo) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("{msg}");
            // `die()`: `refresh_index_quietly()` is never reached.
            refresh.take();
            return Ok(ExitCode::from(128));
        }
    };

    // `--relative`: git reports each path through `relative_path()` at output
    // time, so the shortening happens here — after every blob has been read by
    // its real path, and in one place rather than at each of the format writers.
    // `strip_prefix()` (diff.c:4988-5001) drops `prefix_length` bytes and then one
    // `/` if that is what follows. The full names are kept for `diff_summary()`,
    // `show_dirstat()` and an unmerged pair's diffstat row, which never strip.
    if let Some(prefix) = &relative {
        let strip = |name: &BString| -> BString {
            let rest = &name[prefix.len()..];
            rest.strip_prefix(b"/").unwrap_or(rest).into()
        };
        for d in &mut deltas {
            d.unstripped = Some((d.path.clone(), d.src_path.clone()));
            d.path = strip(&d.path);
            if let Some(src) = &d.src_path {
                if src.starts_with(prefix.as_bytes()) {
                    d.src_path = Some(strip(src));
                }
            }
        }
    }

    // `--check` replaces every other format: `diff_flush()` routes the queue
    // through `diff_flush_checkdiff()`, which prints one line per added line
    // that breaks a whitespace rule and nothing else. Its exit status is 2, the
    // one `git diff --check` gives a caller that greps for problems.
    //
    // `diff_setup_done()` lets `DIFF_FORMAT_CHECKDIFF` clear every other output
    // format (diff.c), and `diff_tree_combined()` in turn never looks at
    // `DIFF_FORMAT_CHECKDIFF` — so a combined diff asked for `--check` prints
    // nothing at all, whatever else was asked for alongside it, and exits 0.
    if check && combined {
        return Ok(ExitCode::SUCCESS);
    }
    // `run_diff_cmd()` reaches an external program only when one is
    // configured somewhere: the environment, `diff.external`, or a driver a
    // queued path's `diff` attribute names. With none of those the whole
    // apparatus — a second gitattributes stack included — is never built.
    let want_ext = allow_external
        && (ext_program.is_some()
            || deltas.iter().any(|d| {
                d.drivers.one.as_ref().is_some_and(|x| x.settings.external.is_some())
            }));
    let ext_drivers = match want_ext {
        true => Some(std::cell::RefCell::new(super::cat_file::Textconv::new(&repo)?)),
        false => None,
    };
    let ext = ext_drivers
        .as_ref()
        .map(|d| ext_context(d, ext_program.clone()));
    // `GIT_DIFF_PATH_TOTAL`: `q->nr`, the queue as `diff_flush()` received it.
    let ext_total = deltas.len();
    let ext_naming = super::diff_pairs::IndexNaming {
        base_abbrev: r.abbrev,
        full_index: r.full_index,
        abbrev_explicit: abbrev_explicit.then_some(abbrev),
    };
    let null_id = repo.object_hash().null();
    // `diff_flush_patch_quietly()` (diff.c:6545-6558) for the queue's pair `i`: `run_diff()` with
    // nowhere to write, so an external program is asked through its exit status, if it can be.
    let mut scratch: Vec<u8> = Vec::new();
    let mut pair_reported = |i: usize, delta: &Delta, an: &Analysis, whole: bool| -> Result<bool> {
        let split = splits.get(i).and_then(|s| s.as_ref());
        let asked = allow_external && ext.is_some();
        let steps = match whole && !asked {
            true => vec![(delta, an)],
            false => patch_steps(delta, an, split),
        };
        let mut reported = false;
        for (delta, an) in steps {
            let program = match (&ext, delta.unmerged) {
                (Some(ctx), false) => external_for_pair(delta, ctx.env.as_ref()).map(|pgm| (ctx, pgm)),
                _ => None,
            };
            let Some((ctx, pgm)) = program else {
                reported |= pair_reports_change(&mut scratch, &repo, delta, an, &r, submodule_format)?;
                continue;
            };
            let pair = ext_pair(delta, an.old_id, an.new_id, null_id);
            let run = super::diff_pairs::run_external_diff(&pgm, &repo, ctx, &pair, &ext_naming, ext_total, false)
                .map_err(crate::fatal::die)?;
            if let Some(message) = run.died {
                return Err(crate::fatal::die(message));
            }
            reported |= run.found_changes;
        }
        Ok(reported)
    };
    // `--quiet` is `flags.quick`, and `diff_setup_done()` acts on it *after* the
    // `--name-only`/`--name-status`/`--check`/`-s` conflict test: it assigns
    // `output_format = DIFF_FORMAT_NO_OUTPUT` outright (diff.c:5348-5353), so the
    // checkdiff format is gone by the time `diff_flush()` runs. `git diff --check
    // --quiet` therefore prints nothing and never contributes `diff_result_code()`'s
    // `02` bit — it falls through to the ordinary silent path below, whose exit
    // status is the `01` bit `flags.quick` also turned on.
    if check && !quiet {
        let mut found = false;
        // `diff_flush()` (diff.c:7203-7216) runs checkdiff through the same loop as
        // the raw and name formats, so `diff_from_contents` filters its pairs the
        // same way: each is rendered quietly first, dropped when it reports nothing,
        // and the ones that survive set `o->found_changes`.
        let mut found_changes = false;
        let mut buf: Vec<u8> = Vec::new();
        let rules = check_rules.as_deref().unwrap_or_default();
        for (i, (delta, analysis)) in deltas.iter().zip(analyses.iter()).enumerate() {
            if from_contents {
                match pair_reported(i, delta, analysis, true) {
                    Ok(true) => found_changes = true,
                    Ok(false) => continue,
                    // The pairs ahead of the one the program died on are out.
                    Err(e) => {
                        let mut stdout = std::io::stdout().lock();
                        let _ = stdout.write_all(&apply_line_prefix(buf, &line_prefix)).and_then(|()| stdout.flush());
                        return Err(e);
                    }
                }
            }
            let (rule, marker_size) = match rules.get(i) {
                Some(Ok(found)) => *found,
                Some(Err(msg)) => {
                    let buf = apply_line_prefix(buf, &line_prefix);
                    let mut stdout = std::io::stdout().lock();
                    let _ = stdout.write_all(&buf);
                    let _ = stdout.flush();
                    return Err(crate::fatal::die(msg.clone()));
                }
                None => (ws_rule, super::diff_files::DEFAULT_CONFLICT_MARKER_SIZE),
            };
            let analysis = check_analyses.as_ref().and_then(|a| a.get(i)).unwrap_or(analysis);
            found |= report_whitespace_to(&mut buf, delta, analysis, rule, marker_size, &colors);
        }
        lookups.replace(flush_order);
        // `checkdiff_consume()` writes through `emit_line()` like every other
        // format, so `--line-prefix` reaches these lines too.
        let buf = apply_line_prefix(buf, &line_prefix);
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(&buf);
        if let Some(u) = unhashable {
            let _ = stdout.flush();
            return Err(u.die());
        }
        // `diff_result_code()` (diff.c:7536-7556) ORs two independent bits: `01` for
        // `--exit-code` with changes, `02` for a checkdiff that found a whitespace
        // error. `git diff --exit-code --check` on a dirty tree exits 3, not 2.
        let mut code = 0u8;
        if want_exit_code
            && (if from_contents {
                found_changes
            } else {
                !deltas.is_empty()
            })
        {
            code |= 1;
        }
        if found {
            code |= 2;
        }
        return Ok(ExitCode::from(code));
    }

    // ---- render, in `diff_flush()` order ----------------------------------
    // `diff_flush()` bails out before printing anything at all when the change
    // queue is empty, so even `--shortstat` stays silent on a clean tree.
    let mut out: Vec<u8> = Vec::new();
    // The spans of `out` `--line-prefix` must skip: each external driver's stdout,
    // which git's child writes past `emit_line()` entirely, and each painted patch
    // run, which the painter has already prefixed the way git does.
    let mut ext_spans: Vec<(usize, usize)> = Vec::new();
    let mut separator = false;
    // `o->found_changes`: what the whitespace-ignoring options make the exit status
    // depend on. Only a format that actually emitted something sets it — see the
    // `diff_from_contents` rewrite of `has_changes` at the end of `diff_flush()`
    // (diff.c:6861).
    let mut found_changes = false;
    if !quiet && !deltas.is_empty() {
        if fmt & (F_RAW | F_NAME | F_NAME_STATUS) != 0 {
            for (i, delta) in deltas.iter().enumerate() {
                // `diff_flush()` (diff.c:7210): with `diff_from_contents` the pair is
                // rendered quietly first and dropped when it reports nothing, so a
                // whitespace-only change is absent from these formats as well.
                if names_need_patch {
                    // The quiet render of the pair [`first_unhashable`] found dies.
                    let Some(an) = analyses.get(i) else { break };
                    match pair_reported(i, delta, an, true) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(e) => {
                            let mut stdout = std::io::stdout().lock();
                            let _ =
                                stdout.write_all(&apply_line_prefix(out, &line_prefix)).and_then(|()| stdout.flush());
                            return Err(e);
                        }
                    }
                }
                if fmt & (F_RAW | F_NAME_STATUS) != 0 {
                    // The quiet render above is `run_diff()`, so it has already left
                    // `diff_fill_oid_info()`'s hash on a worktree side.
                    render_raw(
                        &mut out,
                        &repo,
                        delta,
                        fmt,
                        &r,
                        names_need_patch.then(|| &analyses[i]),
                    );
                } else {
                    out.extend_from_slice(&name_field(&delta.path, r.z));
                    out.push(if r.z { 0 } else { b'\n' });
                }
                // `flush_one_pair()` (diff.c:6323) sets `found_changes` for every
                // pair it prints, whatever the whitespace options did.
                found_changes = true;
            }
            separator = true;
        }

        // `compute_diffstat()` fills every pair before `diff_flush()` prints any
        // count, so the unhashable pair ends the command ahead of the whole block
        // and of everything after it.
        let halted = unhashable.is_some()
            && (names_need_patch || counts);
        if !halted && fmt & (F_NUMSTAT | F_DIFFSTAT | F_SHORTSTAT) != 0 {
            let stat_pairs = diffstat_pairs(&deltas, &analyses);
            // `compute_diffstat()` (diff.c:7168) *assigns* `found_changes` from the
            // number of surviving entries, so a stat format that dropped every pair
            // clears a `found_changes` an earlier raw/name format had set.
            found_changes = !stat_pairs.is_empty();
            if fmt & F_NUMSTAT != 0 {
                render_numstat(&mut out, &stat_pairs, z);
            }
            if fmt & F_DIFFSTAT != 0 {
                diffstat::show_stats(&mut out, &stat_rows(&stat_pairs, compact_summary), &sw, &colors);
            }
            if fmt & F_SHORTSTAT != 0 {
                diffstat::show_shortstats(&mut out, &stat_rows(&stat_pairs, compact_summary));
            }
            separator = true;
        }

        // `diff_flush()`: dirstat sits between the stat formats and the summary.
        // Its `lines` mode reuses the diffstat counts (a binary pair is charged one
        // unit per 64 bytes), `--dirstat-by-file` charges one unit per changed file,
        // and the default mode uses the content damage computed with the pair.
        if !halted && fmt & F_DIRSTAT != 0 {
            let files: Vec<(BString, u64)> = deltas
                .iter()
                .zip(analyses.iter())
                .filter_map(|(d, an)| {
                    // A `U` pair has at most one valid side, and `show_dirstat()`
                    // charges it that side's whole size (diff.c:3414-3426): the
                    // tree entry `--cached` names is `p->one->size - copied` with
                    // nothing copied, the worktree file `run_diff_files()` gave a
                    // `wt_mode` is `added`, and a pair with neither — the file gone —
                    // is the `continue`. `--dirstat-by-file` charged it one unit
                    // before any of those tests.
                    if d.unmerged && !dirstat.by_file && !dirstat.by_line {
                        let size = match (&d.old, &d.new) {
                            (Some((id, _)), _) => repo.find_header(*id).map_or(0, |h| h.size()),
                            (None, NewSide::Worktree(_)) => repo
                                .workdir()
                                .and_then(|w| {
                                    std::fs::symlink_metadata(w.join(gix::path::from_bstr(d.full_path().as_bstr())))
                                        .ok()
                                })
                                .map_or(0, |m| m.len()),
                            (None, _) => return None,
                        };
                        return Some((d.full_path().clone(), size.max(1)));
                    }
                    let damage = if !dirstat.by_line && d.dirstat_oid_unchanged() {
                        // `show_dirstat()` (diff.c:3390-3399) short-circuits an
                        // oid-identical pair to zero damage *before* consulting
                        // `dirstat_by_file`, so a pure rename never appears.
                        0
                    } else if dirstat.by_file {
                        1
                    } else if dirstat.by_line {
                        // For a binary pair `added`/`deleted` are the two sizes,
                        // which `show_dirstat_by_line()` charges in 64-byte units.
                        let lines = u64::from(an.added) + u64::from(an.deleted);
                        if an.binary { lines.div_ceil(64) } else { lines }
                    } else if an.damage == 0 {
                        // `show_dirstat()` charges a pair that changed at all a
                        // single unit, so a mode-only change still shows up.
                        1
                    } else {
                        an.damage
                    };
                    Some((d.full_path().clone(), damage))
                })
                .collect();
            super::diff_files::render_dirstat(&mut out, files, &dirstat);
            separator = true;
        }

        if !halted && fmt & F_SUMMARY != 0 {
            // `diff_flush()` (diff.c:7243): `if (output_format & DIFF_FORMAT_SUMMARY
            // && !is_summary_empty(q))` — an empty summary writes nothing and does
            // not raise `separator`, so `-p --summary` over a plain content change
            // runs the patch straight on.
            let before = out.len();
            render_summary(&mut out, &deltas);
            separator |= out.len() != before;
        }

        if !halted && fmt & F_PATCH != 0 {
            if separator {
                // `DIFF_SYMBOL_SEPARATOR` is `o->line_termination` (diff.c:1436-1440),
                // so `-z` separates the earlier block from the patch with a NUL
                // instead of a blank line. The `diff_line_prefix(o)` in front of it
                // arrives with the whole-buffer `apply_line_prefix()` below.
                out.push(if r.z { 0 } else { b'\n' });
            }
            // The whole patch is assembled uncolored and then re-emitted in one
            // pass through git's `fn_out_consume()` chain, carrying each pair's own
            // whitespace state so the blank-at-EOF check never leaks from one file
            // to the next. Emitting only after the last pair is what
            // `diff_flush_patch_all_file_pairs()` does, and it is what lets
            // `--color-moved` recognize a block that moved between two files.
            let paint_opts = diff_color::PaintOptions {
                ws_error_highlight,
                suppress_blank_empty,
                indicators,
                line_prefix: line_prefix.clone(),
                ..Default::default()
            };
            let mut plain: Vec<u8> = Vec::new();
            let mut files: Vec<diff_color::FilePaint> = Vec::new();
            // `init_diff_words_data()` compiles the pair's driver word regex once
            // per pair; one compilation per distinct pattern is the same answer.
            let mut word_res: std::collections::HashMap<String, std::sync::Arc<diff_color::WordRegex>> =
                std::collections::HashMap::new();
            let want_driver_words = extra.wants_driver_word_regex();
            // `--submodule=log`/`=diff` write their lines through
            // `diff_emit_submodule_*()`, which paints each one itself instead of
            // handing it to `fn_out_consume()`. Draining the assembled patch at
            // every such pair keeps both the order and those colours intact;
            // `--color-moved` is the only thing a split buffer would cost, and this
            // command rejects it outright.
            let sub_abbrev = crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex());
            for (i, (queued, queued_an)) in deltas.iter().zip(&analyses).enumerate() {
                // The submodule branch lives in `builtin_diff()`, downstream of
                // `run_diff()`'s split, so each half is tested on its own: the
                // deletion half of a gitlink-to-blob change is a submodule pair even
                // though the whole pair is not.
                for (delta, an) in patch_steps(queued, queued_an, splits.get(i).and_then(|s| s.as_ref()))
                {
                    // `run_diff_cmd()` (diff.c:4969) hands the pair to the program and
                    // returns: the driver's stdout *is* this pair's section, written
                    // straight to git's own output descriptor, so it is never coloured
                    // and never carries `--line-prefix`. That is upstream of
                    // `builtin_diff()`, so it also pre-empts the submodule branches
                    // below.
                    let pgm = match (&ext, delta.unmerged) {
                        (Some(ctx), false) => external_for_pair(delta, ctx.env.as_ref()),
                        _ => None,
                    };
                    if let (Some(ctx), Some(pgm)) = (ext.as_ref(), pgm) {
                        let at = out.len();
                        out.extend_from_slice(&diff_color::colorize_patch_ex(
                            &plain,
                            &colors,
                            &paint_opts,
                            &files,
                            diff_color::FilePaint::new(ws_rule),
                            &extra,
                        ));
                        ext_spans.push((at, out.len()));
                        plain.clear();
                        files.clear();
                        let run = super::diff_pairs::run_external_diff(
                            &pgm,
                            &repo,
                            ctx,
                            &ext_pair(delta, an.old_id, an.new_id, null_id),
                            &ext_naming,
                            ext_total,
                            true,
                        )
                        .map_err(crate::fatal::die)?;
                        found_changes |= run.found_changes;
                        let at = out.len();
                        out.extend_from_slice(&run.stdout);
                        ext_spans.push((at, out.len()));
                        // `die(_("external diff died, stopping at %s"))` fires only
                        // after the child's own output has gone out, which it already
                        // has above.
                        if let Some(msg) = run.died {
                            // git's child wrote straight to the output descriptor, so
                            // everything printed before the failure is already out.
                            let done = apply_line_prefix_except(
                                std::mem::take(&mut out),
                                &line_prefix,
                                &ext_spans,
                            );
                            let mut stdout = std::io::stdout().lock();
                            stdout.write_all(&done)?;
                            stdout.flush()?;
                            return Err(crate::fatal::die(msg));
                        }
                        continue;
                    }
                    if submodule_format != SubmoduleFormat::Short
                        && !delta.unmerged
                        && delta.is_submodule_pair()
                    {
                        let at = out.len();
                        out.extend_from_slice(&diff_color::colorize_patch_ex(
                            &plain,
                            &colors,
                            &paint_opts,
                            &files,
                            diff_color::FilePaint::new(ws_rule),
                            &extra,
                        ));
                        ext_spans.push((at, out.len()));
                        plain.clear();
                        files.clear();
                        render_submodule(
                            &mut out,
                            &repo,
                            delta,
                            submodule_format,
                            sub_abbrev,
                            &colors,
                            &r,
                        );
                        // `builtin_diff()`'s submodule branches set `o->found_changes`
                        // unconditionally (diff.c:3570, diff.c:3579).
                        found_changes = true;
                        continue;
                    }
                    let rule = text_arm_ws_rule(ws_rules.get_or_insert_with(|| WsRules::new(&repo)), delta, an, &r);
                    let before = plain.len();
                    render_patch(&mut plain, &repo, delta, an, &r)?;
                    let file_ws_rule = match rule {
                        Ok(rule) => rule.unwrap_or(ws_rule),
                        Err(msg) => {
                            // The `die()` leaves the pairs before this one out, and of this
                            // one only its header.
                            let kept = header_before_ws_rule(delta, &plain[before..]);
                            plain.truncate(before + kept);
                            if kept != 0 {
                                files.push(diff_color::FilePaint::new(ws_rule));
                            }
                            // Under `--color-moved` the patch is held in
                            // `o->emitted_symbols` until the last pair (diff.c:7088-7120).
                            let held = colors.enabled()
                                && extra.color_moved.is_some_and(|m| m != diff_color::ColorMoved::No);
                            if !held {
                                let at = out.len();
                                out.extend_from_slice(&diff_color::colorize_patch_ex(
                                    &plain,
                                    &colors,
                                    &paint_opts,
                                    &files,
                                    diff_color::FilePaint::new(ws_rule),
                                    &extra,
                                ));
                                ext_spans.push((at, out.len()));
                            }
                            let done =
                                apply_line_prefix_except(std::mem::take(&mut out), &line_prefix, &ext_spans);
                            let mut stdout = std::io::stdout().lock();
                            stdout.write_all(&done)?;
                            stdout.flush()?;
                            return Err(crate::fatal::die(msg));
                        }
                    };
                    if plain.len() != before {
                        files.push(diff_color::FilePaint {
                            ws_rule: file_ws_rule,
                            blank_at_eof: an.blank_at_eof,
                            word_regex: driver_word_regex(
                                &mut word_res,
                                delta.drivers.one.as_deref(),
                                delta.drivers.two.as_deref(),
                                want_driver_words,
                            )
                            .map_err(crate::fatal::die)?,
                        });
                        // Every `builtin_diff()` arm that emits a header or a hunk sets
                        // `o->found_changes`, so having written anything is the answer.
                        found_changes = true;
                    }
                }
            }
            let at = out.len();
            out.extend_from_slice(&diff_color::colorize_patch_ex(
                &plain,
                &colors,
                &paint_opts,
                &files,
                diff_color::FilePaint::new(ws_rule),
                &extra,
            ));
            ext_spans.push((at, out.len()));
        }
    }

    // `diff_flush()` (diff.c:6828): the no-output formats still render every pair
    // into `/dev/null` under `diff_from_contents`, stopping at the first pair that
    // reports a change, because that is the only way to know the exit status.
    if exit_needs_patch {
        for (i, (queued, queued_an)) in deltas.iter().zip(&analyses).enumerate() {
            // `diff_flush_patch_quietly()` goes through `run_diff()` too, so a type
            // change is asked about as its two halves.
            for (delta, an) in patch_steps(queued, queued_an, splits.get(i).and_then(|s| s.as_ref()))
            {
                // `builtin_diff()` asks for the rule into `/dev/null` as well.
                let program = allow_external && external_for_pair(delta, ext_program.as_ref()).is_some();
                if !program && (!delta.is_submodule_pair() || submodule_format == SubmoduleFormat::Short) {
                    text_arm_ws_rule(ws_rules.get_or_insert_with(|| WsRules::new(&repo)), delta, an, &r)
                        .map_err(crate::fatal::die)?;
                }
            }
            if pair_reported(i, queued, queued_an, false)? {
                found_changes = true;
                break;
            }
        }
    }

    // `diff.suppressBlankEmpty` and `--line-prefix` on the ordinary patch are the
    // painter's (see [`diff_color::PaintOptions`]): `fn_out_consume()` rewrites an
    // empty context line before it is prefixed, and the word diff places the
    // prefix itself. What is left — the stat and name formats — takes the prefix
    // on every line, the painted spans and an external driver's output excepted.
    // `dump_sline()` prints the combined patch straight out, appended below with a
    // prefix of its own, because `show_combined_header()` leaves it off two of the
    // lines it prints.
    let mut out = apply_line_prefix_except(out, &line_prefix, &ext_spans);

    // combine-diff.c:1495-1497: `diff_tree_combined()` refuses before it prints anything.
    if combined && !ignore.lines.is_empty() {
        return Err(crate::fatal::die(COMBINED_IGNORE_LINES));
    }
    let combined_xdl = CombinedXdl {
        ws,
        algorithm: algorithm.unwrap_or(gix::diff::blob::Algorithm::Myers),
        indent_heuristic,
        blank_lines: ignore.blank_lines,
    };
    // `show_combined_diff()` printed each combined path while the tree walk was
    // still running (combine-diff.c:1284-1296), so all of them come ahead of
    // whatever `diff_flush()` makes of the queue — raw/name records for those
    // formats, otherwise the patch, and nothing for any other format.
    if !walk_combined.is_empty() && !quiet {
        let mut head: Vec<u8> = Vec::new();
        if fmt & (F_RAW | F_NAME | F_NAME_STATUS) != 0 {
            for cp in &walk_combined {
                render_combined_raw_at(&mut head, cp, fmt, r.raw_abbrev, r.z, &line_prefix, combined_all_paths);
            }
        } else if fmt & F_PATCH != 0 {
            let abbrev = match r.full_index {
                true => r.hash_kind.len_in_hex(),
                false => crate::abbrev::configured_abbrev(&repo, r.hash_kind.len_in_hex()),
            };
            let shown = combined_die.as_ref().map_or(walk_combined.len(), |(at, _)| *at);
            let patch = combined_patch(
                &walk_combined[..shown],
                ctx,
                // `rev->dense_combined_merges`, which `builtin_diff_files()` raises
                // along with `combine_merges` when nothing set either.
                !combine_merges || dense_combined,
                abbrev,
                &combined_req.a_prefix,
                &combined_req.b_prefix,
                &line_prefix,
                &colors,
                combined_all_paths,
                true,
                combined_xdl,
            )?;
            // `convert_to_git()` died inside the walk: the combined sections ahead of
            // that path were already printed, and the queue is never flushed.
            if let Some((_, die)) = combined_die {
                std::io::stdout().lock().write_all(&patch)?;
                return Err(die);
            }
            head = patch;
        }
        // `show_raw_diff()`, `show_combined_header()` and `dump_sline()` write with
        // `printf()`/`putchar()`, not to `opt->file` (combine-diff.c:740-873, 922-1011,
        // 1228-1276), so `--output=<file>` leaves them on stdout.
        match output_file {
            Some(_) => std::io::stdout().lock().write_all(&head)?,
            None => {
                head.extend_from_slice(&out);
                out = head;
            }
        }
    }

    // The combined half of `diff_tree_combined()` (combine-diff.c:1611-1631): the
    // raw/name formats and the patch are served from the path set the result shares
    // with every parent, after the first-parent stat formats above.
    //
    // `--quiet` is `diff_setup_done()`'s `flags.quick`, which replaces the whole
    // output format with `DIFF_FORMAT_NO_OUTPUT` (diff.c) — the combined half has
    // nothing to print either.
    if combined && !quiet {
        emit_combined(&mut out, &repo, &combined_req, &paths, ctx, &r, &mut separator, &line_prefix, &colors, allow_textconv, combined_xdl)?;
    }

    lookups.replace(flush_order);

    // `--output=<file>` pointed git's output `FILE*` at a file back at parse time;
    // every rendered byte goes there instead of to stdout, while the exit status is
    // still computed below.
    match output_file {
        Some(mut f) => {
            f.write_all(&out)?;
            f.flush()?;
        }
        None => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&out)?;
            stdout.flush()?;
        }
    }
    if let Some(u) = unhashable {
        return Err(u.die());
    }
    // `diff_result_code()` calls `diff_warn_rename_limit()` after stdout is flushed,
    // so the `-l` / `diff.renameLimit` warnings land after the diff itself.
    // A combined diff runs every diffcore pass on `diff_tree_combined()`'s *copy* of
    // the options (combine-diff.c:1524), so the limit it needed never reaches the
    // caller's and no warning is printed.
    if !combined {
        rename_warnings.emit("diff.renameLimit");
    }
    // `--exit-code`/`--quiet`: exit 1 when any difference was reported.
    //
    // `diff_change()` sets `has_changes` as each pair is queued, so normally a
    // non-empty queue is the whole answer. A whitespace-ignoring option turns on
    // `diff_from_contents` (diff.c:4899) and that queue-time shortcut is skipped:
    // `diff_flush()` re-derives `has_changes` from `found_changes` instead
    // (diff.c:6861), which only the formats that emitted something ever set.
    //
    // Neither happens for a combined diff: every pair it queues is queued on the
    // copy of the options (combine-diff.c:1524), so the caller's `has_changes` stays
    // clear and `git diff --exit-code <a> <b> <c>` exits 0 however much it printed.
    // `run_diff_files()` hands an unmerged path to `show_combined_diff()` and `continue`s
    // before `diff_unmerge()` / `diff_change()` (diff-lib.c:211-215), so a combined path
    // never sets `has_changes` either — it is not in the queue at all.
    if want_exit_code && !combined {
        let changed = if from_contents {
            found_changes
        } else {
            !deltas.is_empty()
        };
        if changed {
            return Ok(ExitCode::from(1));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Reverse (`-R`) one pair: the new side becomes the old side and vice-versa,
/// exactly as `diff_change()`/`diff_addremove()` (diff.c) swap the two filespecs
/// before queueing them.
///
/// git swaps `oid_valid` along with the ids, which is how a worktree post-image —
/// a filespec with no id, read by path — becomes a worktree *pre*-image. The same
/// bit is [`Delta::old_worktree`] here, and the blob platform's worktree root
/// moves to the old side with it (see [`diff`]).
fn reverse_delta(d: &mut Delta, null: ObjectId) {
    let (new_as_old, new_was_worktree) = match &d.new {
        NewSide::Blob(id, k) => (Some((*id, *k)), false),
        // A worktree gitlink is the one worktree side that knows an id — the commit
        // the submodule has checked out, which `run_diff_files()` keeps beside the
        // invalid filespec — so the swap carries it onto the pre-image. The side is
        // still worktree-backed (its `oid_valid` is false, which is what `--raw`
        // reports); a gitlink simply never goes through the blob platform.
        NewSide::Worktree(EntryKind::Commit) => {
            (Some((d.new_commit.unwrap_or(null), EntryKind::Commit)), true)
        }
        // Every other post-image had no id, so the pre-image it becomes has none.
        NewSide::Worktree(k) => (Some((null, *k)), true),
        NewSide::Absent => (None, false),
    };
    let old_as_new = match (d.old, d.old_worktree) {
        (Some((_, k)), true) => NewSide::Worktree(k),
        (Some((id, k)), false) => NewSide::Blob(id, k),
        (None, _) => NewSide::Absent,
    };
    d.old = new_as_old;
    d.old_worktree = new_was_worktree;
    d.new = old_as_new;
    // The id `--raw` printed for the post-image now belongs to the pre-image, and
    // the new post-image prints its own — a real one when it came out of the object
    // database, none for a side that was only ever a file.
    d.old_raw_id = d.new_id;
    d.new_id = match d.new {
        NewSide::Blob(id, _) => Some(id),
        _ => None,
    };
    // `SWAP(old_dirty_submodule, new_dirty_submodule)`: the `-dirty` marker belongs
    // to the worktree side wherever it lands.
    std::mem::swap(&mut d.old_dirty_submodule, &mut d.dirty_submodule);
}

/// `--find-copies-harder`: append an unmodified pair for every pre-image blob that
/// the change list does not already mention, so copy detection can use it as a
/// source. The pre-image is the old tree when there is one, otherwise the index (the
/// pre-image of a plain `git diff`).
fn add_unmodified_pairs(
    repo: &gix::Repository,
    old_tree_id: Option<ObjectId>,
    paths: &[String],
    worktree_mode: bool,
    deltas: &mut Vec<Delta>,
) -> Result<()> {
    // `diff_same()` (diff-lib.c:276-281, :431) queues only an entry the walk found
    // unchanged, so every path already in the queue is excluded whichever side it
    // has: a deletion `-R` turned into a creation has no pre-image left here, yet its
    // index entry is not unchanged.
    let seen: BTreeSet<BString> = deltas.iter().map(|d| d.path.clone()).collect();
    // The same pathspec filtering the change list went through. Worktree sources
    // were already limited by the dirwalk, which matches pathspecs itself.
    let mut specs = if worktree_mode || paths.is_empty() {
        None
    } else {
        Some(super::log::PathspecMatcher::new(repo, paths)?)
    };
    let mut add = |path: BString, id: ObjectId, kind: EntryKind| {
        if seen.contains(&path) {
            return;
        }
        if let Some(specs) = specs.as_mut() {
            if !specs.matches(&path) {
                return;
            }
        }
        deltas.push(Delta::plain(path, Some((id, kind)), NewSide::Blob(id, kind)));
    };

    match old_tree_id {
        Some(tree_id) => {
            let tree = repo.find_object(tree_id)?.peel_to_tree()?;
            for entry in tree.iter().filter_map(std::result::Result::ok) {
                walk_tree_blobs(repo, &entry.inner, BString::default(), &mut add)?;
            }
        }
        None => {
            let index = repo.index_or_empty()?;
            for entry in index.entries() {
                if entry.stage() != gix::index::entry::Stage::Unconflicted {
                    continue;
                }
                let Some(kind) = index_mode_kind(entry.mode) else {
                    continue;
                };
                add(entry.path(&index).into(), entry.id, kind);
            }
        }
    }
    Ok(())
}

/// Recursive helper for [`add_unmodified_pairs`]: yield every non-tree entry of
/// `entry` (itself included when it is not a tree) with its full path.
fn walk_tree_blobs(
    repo: &gix::Repository,
    entry: &gix::objs::tree::EntryRef<'_>,
    prefix: BString,
    add: &mut impl FnMut(BString, ObjectId, EntryKind),
) -> Result<()> {
    let mut path = prefix;
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(entry.filename);
    if entry.mode.is_tree() {
        let sub = repo.find_object(entry.oid)?.peel_to_tree()?;
        for child in sub.iter().filter_map(std::result::Result::ok) {
            walk_tree_blobs(repo, &child.inner, path.clone(), add)?;
        }
    } else if let Some(kind) = mode_kind(u32::from(entry.mode.value())) {
        add(path, entry.oid.to_owned(), kind);
    }
    Ok(())
}

/// Reads a filespec's content for [`diffcore_rename`], mirroring
/// `diff_populate_filespec()`.
///
/// An object-backed side is read straight from the odb. A worktree side (identified
/// by carrying no object id) goes through the same blob platform the patch pipeline
/// uses, so any checkout filter is applied exactly once and identically; when that
/// platform declines to expose the bytes (its binary/oversized path) the raw file is
/// read instead, which is what git's own populate does for such a blob.
pub(super) struct DeltaContent<'a> {
    pub(super) repo: &'a gix::Repository,
    pub(super) cache: &'a mut gix::diff::blob::Platform,
    pub(super) workdir: Option<std::path::PathBuf>,
}

impl DeltaContent<'_> {
    fn read(&mut self, spec: &diffcore_rename::FileSpec) -> Option<Vec<u8>> {
        // `diff_populate_gitlink()` (diff.c:4449-4469), which `diff_populate_filespec()`
        // takes for a gitlink before looking at `oid_valid` (diff.c:4502-4503): the
        // spec's own id, null for a worktree side, plus `-dirty` for local damage.
        if spec.mode & 0o170000 == 0o160000 {
            let dirty = if spec.dirty_submodule != 0 { "-dirty" } else { "" };
            return Some(format!("Subproject commit {}{dirty}\n", spec.oid.to_hex()).into_bytes());
        }
        if spec.oid_valid && !spec.oid.is_null() {
            return self.repo.find_object(spec.oid).ok().map(|o| o.detach().data);
        }
        let kind = mode_kind(spec.mode)?;
        let path = spec.path.as_bstr();
        let null = self.repo.object_hash().null();
        self.cache
            .set_resource(null, kind, path, ResourceKind::NewOrDestination, &self.repo.objects)
            .ok()?;
        if let Some(res) = self.cache.resource(ResourceKind::NewOrDestination) {
            if let Some(buf) = res.data.as_slice() {
                return Some(buf.to_vec());
            }
        }
        let base = self.workdir.as_deref()?;
        let full = base.join(gix::path::from_bstr(path));
        if kind == EntryKind::Link {
            return std::fs::read_link(&full)
                .ok()
                .map(|t| gix::path::into_bstr(t).into_owned().into());
        }
        std::fs::read(&full).ok()
    }
}

impl diffcore_rename::Content for DeltaContent<'_> {
    fn size(&mut self, spec: &diffcore_rename::FileSpec) -> Option<u64> {
        // `check_size_only = 1` exists to skip inflating the blob; the odb header is
        // the cheap answer for an object-backed side. A worktree side has to be read.
        if spec.oid_valid && !spec.oid.is_null() {
            if let Ok(header) = self.repo.find_header(spec.oid) {
                if header.kind() == gix::object::Kind::Blob {
                    return Some(header.size());
                }
            }
        }
        self.read(spec).map(|d| d.len() as u64)
    }

    fn data(&mut self, spec: &diffcore_rename::FileSpec) -> Option<Vec<u8>> {
        self.read(spec)
    }

    fn populate(&mut self, spec: &diffcore_rename::FileSpec) -> Option<diffcore_rename::Populated> {
        if spec.mode & 0o170000 != 0o160000 && spec.oid_valid && !spec.oid.is_null() {
            return diffcore_rename::populate_from_odb(self.repo, spec.oid);
        }
        self.read(spec).map(diffcore_rename::Populated::Data)
    }
}

/// The `diffcore_std()` rename/copy/break slice, bridged onto this module's [`Delta`]
/// list: build git's filespec/filepair queue, run the passes, resolve every status
/// letter, then rebuild the delta list from the surviving pairs.
///
/// An unmerged delta enters the queue as `diff_unmerge()`'s pair, flagged
/// `is_unmerged` and carrying whichever side its walk filled in. With a worktree file
/// behind it that pair is a rename destination (diffcore-rename.c:1420-1433): it is
/// hashed, so `--raw` prints the worktree id, and it can take a deleted path as its
/// source, which then drops out of the queue.
fn run_diffcore_rename(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    deltas: &mut Vec<Delta>,
    opts: &diffcore_rename::Options,
    worktree_mode: bool,
    // `flags.dirty_submodules`, which `diff_setup_done()` raises for a patch
    // (diff.c:5314-5315): without it `match_stat_with_submodule()` (diff-lib.c:100-103)
    // never asks a moved submodule whether it is dirty.
    dirty_submodules: bool,
) -> Result<diffcore_rename::Warnings> {
    let mut q = diffcore_rename::Queue::default();
    // The commit a worktree gitlink pre-image has checked out, which `-R` moved onto
    // `d.old` and which no filespec has room for: `run_diff_files()` queued that side
    // with the null id (diff-lib.c:290) and only `diff_fill_oid_info()` resolves it.
    let mut old_commits: BTreeMap<usize, ObjectId> = BTreeMap::new();
    // spec index -> the "new" side it came from, so a surviving pair can be turned
    // back into a delta that still knows whether to read the worktree. A gitlink
    // pair also has to keep the submodule state it arrived with, which no filespec
    // has room for.
    let mut new_sides: BTreeMap<usize, NewSide> = BTreeMap::new();
    // The same for the pre-image: `hash_filespec()` may give a worktree side a real
    // id mid-pass, so `oid_valid` alone no longer says where the content lives.
    let mut old_worktree_specs: BTreeSet<usize> = BTreeSet::new();
    // …and the printable id such a side may still carry, which no filespec has room
    // for either.
    let mut old_raw_ids: BTreeMap<usize, ObjectId> = BTreeMap::new();
    let mut submodule_state: BTreeMap<usize, (u8, Option<ObjectId>, Option<ObjectId>)> =
        BTreeMap::new();
    // The worktree specs [`skip_stat_unmatch`] already read ([`Delta::populated`]).
    let mut populated_specs: BTreeSet<usize> = BTreeSet::new();
    // The specs whose data it still holds. `diffcore_break()` frees what it held
    // (diffcore-break.c:229-230).
    let mut held_specs: BTreeSet<usize> = BTreeSet::new();

    for d in deltas.drain(..) {
        // `p->one->path`, which is `p->two->path` for every pair a tree, index or
        // worktree walk produces and a different name only for a pair queued with two
        // of them — `builtin_diff_blobs()`'s `git diff <blob> <blob>`. The pre-image
        // spec has to carry that name or the rename pass hands it back renamed to the
        // post-image's.
        let one = match d.old {
            // A worktree gitlink pre-image is `diff_change()`'s swapped `p->two`: the
            // gitlink's own id when the submodule did not move, the null id when it
            // did, which `hash_filespec()` turns into the blob of
            // `Subproject commit <null>` (diff.c:4449-4469).
            Some((commit, EntryKind::Commit)) if d.old_worktree => {
                let raw = d.old_raw_id.filter(|id| !id.is_null());
                let mut spec = diffcore_rename::FileSpec::new(
                    d.old_path().clone(),
                    kind_mode(EntryKind::Commit),
                    raw.unwrap_or(repo.object_hash().null()),
                    raw.is_some(),
                );
                spec.dirty_submodule = match raw.is_some() || dirty_submodules {
                    true => d.old_dirty_submodule,
                    false => 0,
                };
                let one = q.add_spec(spec);
                old_commits.insert(one, commit);
                one
            }
            Some((id, k)) => {
                let mut spec = diffcore_rename::FileSpec::new(
                    d.old_path().clone(),
                    kind_mode(k),
                    id,
                    !d.old_worktree,
                );
                spec.dirty_submodule = d.old_dirty_submodule;
                q.add_spec(spec)
            }
            None => q.add_spec(diffcore_rename::FileSpec::absent(d.old_path().clone())),
        };
        if d.old_worktree {
            old_worktree_specs.insert(one);
            if let Some(id) = d.old_raw_id {
                old_raw_ids.insert(one, id);
            }
        }
        let two = match &d.new {
            NewSide::Absent => q.add_spec(diffcore_rename::FileSpec::absent(d.path.clone())),
            NewSide::Blob(id, k) => {
                let mut spec =
                    diffcore_rename::FileSpec::new(d.path.clone(), kind_mode(*k), *id, true);
                spec.dirty_submodule = d.dirty_submodule;
                q.add_spec(spec)
            }
            NewSide::Worktree(k) => q.add_spec(diffcore_rename::FileSpec::new(
                d.path.clone(),
                kind_mode(*k),
                repo.object_hash().null(),
                false,
            )),
        };
        new_sides.insert(two, clone_new_side(&d.new));
        if d.populated {
            populated_specs.insert(if d.old_worktree { one } else { two });
        }
        if opts.break_opt == -1 {
            held_specs.extend([(d.judged.0, one), (d.judged.1, two)].into_iter().filter_map(|(held, spec)| held.then_some(spec)));
        }
        if d.dirty_submodule != 0 || d.new_commit.is_some() {
            submodule_state.insert(two, (d.dirty_submodule, d.new_commit, d.new_id));
        }
        let pair = q.add_pair(one, two);
        q.pairs[pair].unmerged = d.unmerged;
    }

    let workdir = if worktree_mode {
        repo.workdir().map(|p| p.to_owned())
    } else {
        None
    };
    let mut content = DeltaContent { repo, cache, workdir };
    let warnings = diffcore_rename::run(&mut q, opts, &mut content);
    diffcore_rename::resolve_rename_copy(&mut q);

    for p in &q.pairs {
        let one = &q.specs[p.one];
        let two = &q.specs[p.two];
        let path = if two.valid() { two.path.clone() } else { one.path.clone() };
        let src_path = if one.valid() && two.valid() && one.path != two.path {
            Some(one.path.clone())
        } else {
            None
        };
        let old = if one.valid() {
            mode_kind(one.mode).map(|k| (old_commits.get(&p.one).copied().unwrap_or(one.oid), k))
        } else {
            None
        };
        let new = if two.valid() {
            new_sides
                .get(&p.two)
                .map(clone_new_side)
                .unwrap_or(NewSide::Absent)
        } else {
            NewSide::Absent
        };
        let sub_state = two.valid().then(|| submodule_state.get(&p.two).copied()).flatten();
        deltas.push(Delta {
            path,
            old,
            new,
            old_worktree: old_worktree_specs.contains(&p.one),
            unmerged: p.unmerged,
            src_path,
            score: p.score,
            status: p.status,
            // `hash_filespec()` may have given a worktree post-image a real id; a
            // gitlink never goes through it, so its own id survives the queue.
            new_id: match sub_state {
                Some((_, _, id)) => id,
                None => (two.valid() && two.oid_valid).then_some(two.oid),
            },
            // `hash_filespec()` may have given the worktree *pre*-image a real id
            // too, and `diff_flush_raw()` prints that one; otherwise whatever the
            // side arrived with (a submodule sitting where the index says).
            old_raw_id: (one.valid() && one.oid_valid)
                .then_some(one.oid)
                .or_else(|| old_raw_ids.get(&p.one).copied()),
            old_dirty_submodule: q.specs[p.one].dirty_submodule,
            dirty_submodule: sub_state.map(|(d, _, _)| d).unwrap_or(0),
            new_commit: sub_state.and_then(|(_, c, _)| c),
            drivers: PairDrivers::default(),
            textconv: None,
            unstripped: None,
            populated: populated_specs.contains(&p.one) || populated_specs.contains(&p.two),
            judged: (one.judged || held_specs.contains(&p.one), two.judged || held_specs.contains(&p.two)),
        });
    }
    Ok(warnings)
}

/// `NewSide` is not `Clone` (it is normally moved once), so copy it explicitly.
fn clone_new_side(n: &NewSide) -> NewSide {
    match n {
        NewSide::Absent => NewSide::Absent,
        NewSide::Blob(id, k) => NewSide::Blob(*id, *k),
        NewSide::Worktree(k) => NewSide::Worktree(*k),
    }
}

/// An [`EntryKind`] as the numeric mode git's filespecs carry.
fn kind_mode(k: EntryKind) -> u32 {
    u32::from_str_radix(mode_str(k), 8).unwrap_or(0o100644)
}

/// The inverse of [`kind_mode`]: a numeric mode back into an [`EntryKind`].
fn mode_kind(mode: u32) -> Option<EntryKind> {
    match mode & 0o170000 {
        0o100000 => Some(if mode & 0o111 != 0 {
            EntryKind::BlobExecutable
        } else {
            EntryKind::Blob
        }),
        0o120000 => Some(EntryKind::Link),
        0o160000 => Some(EntryKind::Commit),
        0o040000 => Some(EntryKind::Tree),
        _ => None,
    }
}

/// `diffcore_apply_filter()` (diff.c:7283-7321) over one queue: which pairs it keeps,
/// each pair given as its status letter and its `p->score`. `filter` is every
/// `--diff-filter=` value as written, folded the way `diff_opt_diff_filter()` and
/// `diff_setup_done()` fold them ([`super::diff_filter`]), so `match_filter()`
/// (diff.c:7272-7281) answers `B` for a modification `-B` scored, and `*`
/// (`DIFF_STATUS_FILTER_AON`) keeps the whole queue when any pair matched and clears
/// it when none did.
pub(crate) fn diff_filter_keep(filter: &[u8], pairs: &[(u8, u32)]) -> Vec<bool> {
    let mut folded = super::diff_filter::Filter::default();
    // Each value passed `accumulate()` when it was parsed, so this cannot fail.
    let _ = folded.accumulate(&String::from_utf8_lossy(filter));
    let pairs: Vec<(u8, Option<u32>)> = pairs.iter().map(|&(status, score)| (status, (score != 0).then_some(score))).collect();
    super::diff_filter::apply(folded, &pairs)
}

/// [`diff_filter_keep`] applied to a queue in place.
pub(crate) fn retain_diff_filter<T>(filter: &[u8], queue: &mut Vec<T>, pair: impl Fn(&T) -> (u8, u32)) {
    let pairs: Vec<(u8, u32)> = queue.iter().map(pair).collect();
    let mut keep = diff_filter_keep(filter, &pairs).into_iter();
    queue.retain(|_| keep.next().unwrap_or(false));
}

// ---------------------------------------------------------------------------
// change collection
// ---------------------------------------------------------------------------

/// `<tree>` vs. the index (`--cached`). gitoxide's index diff skips unmerged
/// entries, so those are re-added here the way `do_oneway_diff()` does: a single
/// `U` pair whose old side comes from the tree.
fn collect_tree_index(
    repo: &gix::Repository,
    tree_id: ObjectId,
    deltas: &mut Vec<Delta>,
    ita_invisible: bool,
) -> Result<()> {
    // `repo_read_index()` finding no index file is an empty index, not HEAD's
    // tree (read-cache.c:2218 `if (!must_exist && errno == ENOENT)`), so a bare
    // repository, or one whose `.git/index` is gone, shows every path as deleted.
    let index = repo.index_or_empty()?;
    let start = deltas.len();
    repo.tree_index_status(
        &tree_id,
        &index,
        None,
        gix::status::tree_index::TrackRenames::Disabled,
        |change, _tree_index, _worktree_index| -> Result<_, std::convert::Infallible> {
            collect_index_change(change, deltas);
            Ok(gix::diff::index::Action::Continue(()))
        },
    )?;

    let tree = repo.find_object(tree_id)?.peel_to_tree()?;
    // `do_oneway_diff()` (diff-lib.c) nulls an `add -N` entry out only under
    // `ita_invisible_in_index`; with `--ita-visible-in-index` the entry is an
    // ordinary index record and the pair is the empty blob it names. gitoxide's
    // index diff drops every intent-to-add entry unconditionally
    // (`gix-diff/src/index/function.rs:283`), so the visible half is rebuilt here.
    if !ita_invisible {
        for e in index.entries() {
            if !e.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD) {
                continue;
            }
            let Some(kind) = index_mode_kind(e.mode) else { continue };
            let path = e.path(&index).to_owned();
            let old = tree_entry(&tree, &path)?;
            if old == Some((e.id, kind)) {
                continue;
            }
            deltas.push(Delta::plain(path, old, NewSide::Blob(e.id, kind)));
        }
        deltas[start..].sort_by(|a, b| a.path.cmp(&b.path));
    }
    for path in unmerged_paths(&index) {
        let old = tree_entry(&tree, &path)?;
        deltas.push(Delta {
            path,
            old,
            new: NewSide::Absent,
            old_worktree: false,
            unmerged: true,
            src_path: None,
            score: 0,
            status: 0,
            new_id: None,
            old_raw_id: None,
            old_dirty_submodule: 0,
            dirty_submodule: 0,
            new_commit: None,
            drivers: PairDrivers::default(),
            textconv: None,
            unstripped: None,
            populated: false,
            judged: (false, false),
        });
    }
    Ok(())
}

/// `ie_match_stat()` of each entry `run_diff_files()` and `get_stat_data()` reach
/// (diff-lib.c:246-285, :315-347): a racily clean one whose stat cannot tell it apart is
/// hashed by `ce_modified_check_fs()` (read-cache.c:436-441), and that `ce_compare_data()`
/// reads its attributes, and with them the sparse patterns, from the index (attr.c:821,
/// dir.c:1557-1574).
///
/// Past that lookup `index_fd()` asks for `core.bigFileThreshold` unless a required filter driver
/// streams the path (object-file.c:952-957), so an unparsable value dies there, before anything
/// is queued: [`super::read_tree::HashRefusal`].
pub(super) fn racy_content_check_attrs(
    repo: &gix::Repository,
    index: &gix::index::File,
    paths: &[impl AsRef<[u8]>],
) -> Result<()> {
    use gix::index::entry::Flags;
    let Some(workdir) = repo.workdir() else { return Ok(()) };
    let patterns: Vec<BString> = paths.iter().map(|p| BString::from(p.as_ref())).collect();
    let Ok(mut ps) = repo.pathspec(
        false,
        &patterns,
        false,
        index,
        gix::worktree::stack::state::attributes::Source::IdMapping,
    ) else {
        return Ok(());
    };
    let backing = index.path_backing();
    let mut refusal = super::read_tree::HashRefusal::new(repo);
    for e in index.entries() {
        let path = e.path_in(backing);
        if e.stage_raw() != 0
            || e.flags.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID | Flags::UPTODATE)
            || !ps.is_included(path, Some(false))
        {
            continue;
        }
        if crate::index_racy::ie_match_stat_compares_data(repo, index, e, &workdir.join(gix::path::from_bstr(path))) {
            // `compute_default_attr_source()` dies before the lookup reads a frame (attr.c:1221-1226).
            if let Some(message) = refusal.as_ref().and_then(|r| r.attr_source()) {
                return Err(crate::fatal::die(message));
            }
            crate::unpack_sparse::convert_attrs(
                repo,
                path,
                crate::unpack_sparse::Istate::Current,
                crate::unpack_sparse::Direction::Checkin,
            );
            if let Some(message) = refusal.as_mut().and_then(|r| r.at(repo, path)) {
                return Err(crate::fatal::die(message));
            }
        }
    }
    Ok(())
}

/// `<tree>` vs. the worktree. Reproduces `diff-index`: start from the tree-to-index
/// difference, then let the index-to-worktree difference override the "new" side.
///
/// An entry whose stat data no longer matches the file while its content still does
/// is changed to `get_stat_data()` (diff-lib.c:315-347), which asks
/// `match_stat_with_submodule()` with no `CE_MATCH_*` option: its `oid` is the null
/// id, so `show_modified()` queues it against the tree (diff-lib.c:426-431) for
/// [`skip_stat_unmatch`] to drop when the file matches the tree, and its combined arm
/// (diff-lib.c:408-424) prints it under `-c`. An entry whose stat matches and whose
/// content was only checked because it was racy is not: `ie_match_stat()` settles it
/// through `ce_modified_check_fs()`.
fn collect_tree_worktree(
    repo: &gix::Repository,
    spec: &str,
    paths: &[String],
    deltas: &mut Vec<Delta>,
    submodules: gix::status::Submodule,
) -> Result<()> {
    let stat_opts = repo.stat_options()?;
    let tree_id = rev_object(repo, spec)?.peel_to_tree()?.id;
    racy_content_check_attrs(repo, &*repo.index_or_empty()?, paths)?;
    let patterns: Vec<BString> = paths.iter().map(|p| BString::from(p.as_str())).collect();

    // Path -> new side and its `dirty_submodule` bits, in index order (the order
    // `diff-index` reports in).
    let mut new_sides: BTreeMap<BString, (NewSide, u8, Option<ObjectId>)> = BTreeMap::new();
    // `trust_executable_bit` / `has_symlinks` for `ce_mode_from_stat()`.
    let mode_rules = super::update_index::ModeRules::from_repo(repo);

    let mut iter = repo
        .status(gix::progress::Discard)?
        .head_tree(tree_id)
        .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
        .index_worktree_submodules(submodules)
        .index_worktree_options_mut(|o| {
            o.dirwalk_options = None; // exclude untracked files, matching `git diff`
            o.rewrites = None; // no rename detection
            // `convert_attrs()`' one check reports, where `ie_match_stat()` and
            // `diff_populate_filespec()` read a file ([`racy_content_check_attrs`],
            // [`skip_stat_unmatch`]).
            o.quiet_attributes = true;
        })
        .into_iter(patterns)?;

    for item in iter.by_ref() {
        match item? {
            gix::status::Item::TreeIndex(change) => {
                use gix::diff::index::ChangeRef;
                let deleted = matches!(change, ChangeRef::Deletion { .. });
                let (loc, _, entry_mode, oid) = change.fields();
                let (location, id) = (loc.to_owned(), oid.to_owned());
                // `show_modified()` takes the post-image from `get_stat_data()` of the
                // index entry (diff-lib.c:315-347, :399), so a worktree side for the
                // path always wins over the index side. gix runs the tree↔index and
                // index↔worktree passes on two threads whose items arrive in either
                // order, so the index side only fills a path the worktree pass has
                // not already claimed; inserting it unconditionally let a late
                // tree↔index item overwrite the file and print the index id.
                let side = match if deleted { None } else { index_mode_kind(entry_mode) } {
                    // A gitlink the index already moved: the worktree pass
                    // overrides this with the submodule's checked-out `HEAD` when
                    // the two disagree.
                    Some(k) => NewSide::Blob(id, k),
                    None => NewSide::Absent,
                };
                new_sides.entry(location).or_insert((side, 0, None));
            }
            gix::status::Item::IndexWorktree(item) => {
                if let Some((path, new, dirty, head)) = worktree_new_side(repo.workdir(), mode_rules, item)? {
                    new_sides.insert(path, (new, dirty, head));
                }
            }
        }
    }
    // gix proved these entries' content equal and keeps them for an index write
    // instead of yielding them; the stat comparison on the new stat tells the
    // touched file from the racily clean one, as `diff-files` does. The touched one
    // is `get_stat_data()`'s changed entry: its post-image is the file, under the
    // null id, whether or not the index moved off the tree.
    if let Some(outcome) = iter.outcome_mut() {
        let index = &outcome.worktree_index;
        for (at, new_stat) in outcome.needs_update() {
            let entry = &index.entries()[at];
            if new_stat.matches(&entry.stat, stat_opts) {
                continue;
            }
            if let Some(kind) = index_mode_kind(entry.mode) {
                new_sides.insert(entry.path(index).to_owned(), (NewSide::Worktree(kind), 0, None));
            }
        }
    }

    let tree = repo.find_object(tree_id)?.peel_to_tree()?;
    for (path, (new, dirty, head)) in new_sides {
        let old = tree_entry(&tree, &path)?;
        // A path that neither existed in the tree nor exists now is not a change.
        if old.is_none() && matches!(new, NewSide::Absent) {
            continue;
        }
        // Unchanged content that only travelled through the index is not a change —
        // unless it is a submodule whose worktree is dirty, which `diff_unmodified_pair()`
        // (diff.c:6528) keeps precisely because of that bit.
        if let (Some((oid, ok)), NewSide::Blob(nid, nk)) = (&old, &new) {
            if oid == nid && ok == nk && dirty == 0 {
                continue;
            }
        }
        // The same test for a gitlink whose post-image is the submodule's worktree:
        // the tree already names the commit it has checked out.
        if let (Some((oid, EntryKind::Commit)), Some(h)) = (&old, head) {
            if *oid == h && dirty == 0 {
                continue;
            }
        }
        let mut delta = Delta::plain(path, old, new);
        delta.dirty_submodule = dirty;
        delta.new_commit = head;
        // As in `collect_index_worktree()`: only a gitlink that did not move keeps
        // a printable post-image id.
        delta.new_id = head.filter(|h| old.map(|(id, _)| id) == Some(*h));
        deltas.push(delta);
    }
    Ok(())
}

/// One blob operand of `git diff <blob> <blob>`, as `cmd_diff()` files it into
/// its `blob[]` array (builtin/diff.c:583-589).
struct BlobOperand {
    id: ObjectId,
    /// `blob_path()` (builtin/diff.c:37-40): the operand's `oc.path` — the path arm
    /// it was reached through — or the argument itself when there is none, which is
    /// why `git diff <sha1> <sha1>` names the two sides by their hex object names.
    path: BString,
    /// `blob[i]->mode`, which `add_object_array_with_path()` takes from `oc.mode`,
    /// and which `builtin_diff_blobs()` defaults for an operand that has none:
    ///
    /// ```c
    ///         const unsigned mode = canon_mode(S_IFREG | 0644);
    ///         if (blob[0]->mode == S_IFINVALID)
    ///                 blob[0]->mode = mode;
    /// ```
    kind: EntryKind,
    /// Whether the name carried a path, and so a mode: without one `builtin_diff_b_f()` takes both
    /// from the file it compares with.
    found: bool,
}

/// Resolve one blob operand's `oc.path` and `oc.mode`.
///
/// Only the two path spellings record either — `:<stage>:<path>` reads the index
/// entry and `<tree-ish>:<path>` reads the tree entry — so every other spelling
/// (a raw object name, a tag that peels to a blob) keeps the argument as its name
/// and takes `builtin_diff_blobs()`'s `100644` default.
fn blob_operand(repo: &gix::Repository, name: &str, id: ObjectId) -> BlobOperand {
    let fallback = BlobOperand {
        id,
        path: BString::from(name),
        kind: EntryKind::Blob,
        found: false,
    };
    let Ok(canonical) = crate::objpath::canonical_paths(repo, name) else {
        return fallback;
    };
    match crate::objpath::split(canonical.as_ref()) {
        crate::objpath::Split::Index { stage, path } => {
            let mode = repo.index_or_empty().ok().and_then(|index| {
                index
                    .entries()
                    .iter()
                    .find(|e| e.stage() as u8 == stage && e.path(&index) == path)
                    .and_then(|e| index_mode_kind(e.mode))
            });
            BlobOperand {
                id,
                path: BString::from(path),
                kind: mode.unwrap_or(EntryKind::Blob),
                found: true,
            }
        }
        crate::objpath::Split::Tree { rev, path } => {
            let kind = rev_object(repo, rev)
                .ok()
                .and_then(|o| o.peel_to_tree().ok())
                .and_then(|tree| tree_entry(&tree, &BString::from(path)).ok().flatten())
                .map(|(_, k)| k);
            BlobOperand {
                id,
                path: BString::from(path),
                kind: kind.unwrap_or(EntryKind::Blob),
                found: true,
            }
        }
        _ => fallback,
    }
}

/// The *second* `diff.submodule` warning, and the child process behind it.
///
/// `match_stat_with_submodule()` (diff-lib.c:88-107) is where the index↔worktree
/// walk decides a gitlink's dirtiness:
///
/// ```c
/// int changed = ie_match_stat(diffopt->repo->index, ce, st, ce_option);
/// if (S_ISGITLINK(ce->ce_mode)) {
///         if (!diffopt->flags.override_submodule_config)
///                 set_diffopt_flags_from_submodule_config(diffopt, ce->name);
///         if (diffopt->flags.ignore_submodules)
///                 changed = 0;
///         else if (!diffopt->flags.ignore_dirty_submodules &&
///                  (!changed || diffopt->flags.dirty_submodules))
///                 *dirty_submodule = is_submodule_modified(ce->name,
///                                          diffopt->flags.ignore_untracked_in_submodules);
/// }
/// ```
///
/// and `is_submodule_modified()` (submodule.c:1880-1915) does not read the
/// submodule in-process. It spawns a **child git**:
///
/// ```c
/// strvec_pushl(&cp.args, "status", "--porcelain=2", NULL);
/// if (ignore_untracked)
///         strvec_push(&cp.args, "-uno");
/// prepare_submodule_repo_env(&cp.env);
/// cp.git_cmd = 1;
/// cp.dir = path;
/// ```
///
/// `prepare_submodule_repo_env()` (submodule.c:495-498) is
/// `prepare_other_repo_env()` (run-command.c:2006-2010), whose
/// `sanitize_repo_env()` (run-command.c:1995-2004) clears every variable of
/// `local_repo_env` **except** two:
///
/// ```c
/// for (var = local_repo_env; *var; var++)
///         if (strcmp(*var, CONFIG_DATA_ENVIRONMENT) &&
///             strcmp(*var, CONFIG_COUNT_ENVIRONMENT))
///                 strvec_push(env, *var);
/// ```
///
/// `GIT_CONFIG_PARAMETERS` and `GIT_CONFIG_COUNT` survive, so the child is an
/// ordinary `git status` inside the submodule that still carries the parent's `-c`
/// overrides — and `git_status_config()` ends in `git_diff_ui_config()`
/// (diff.c:453-460), which prints the unknown-format warning again. Once per
/// probed submodule, on the child's inherited stderr.
///
/// Every row below was measured against git 2.55.0 in a superproject with two
/// populated submodules:
///
/// ```text
/// -c diff.submodule=bogus diff HEAD~1 -- sub              2
/// -c diff.submodule=bogus diff HEAD~1                     3   one child per submodule
/// -c diff.submodule=bogus diff --cached HEAD~1 -- sub     1   no worktree pass
/// -c diff.submodule=bogus diff HEAD~1 HEAD -- sub         1   tree to tree
/// -c diff.submodule=bogus diff HEAD~1 -- x.txt            1   pathspec excludes it
/// diff.submodule=bogus in .git/config, diff HEAD~1 -- sub 1   not the child's config
/// diff.submodule=bogus in ~/.gitconfig, diff HEAD~1 -- sub 2  that one is
/// -c … --stat/--raw/--name-only, submodule HEAD moved     1   no DIFF_FORMAT_PATCH
/// -c … --ignore-submodules=all, or =dirty                 1   no probe at all
/// -c … --ignore-submodules=untracked                      2
/// ```
///
/// Which configuration the child can see is the whole of the rule, so rather than
/// guess at scopes this reopens each probed submodule and asks *its* snapshot: the
/// system, global and inherited command-line values are in it (this port delivers
/// `-c` through `GIT_CONFIG_COUNT`/`_KEY_N`/`_VALUE_N` as well, which is the
/// channel `sanitize_repo_env()` keeps), and the superproject's own `.git/config`
/// is not.
///
/// The gate is the first line: with no `diff.submodule` configured anywhere there
/// is nothing for a child to reject, and nothing below runs.
fn submodule_probe_warnings(
    repo: &gix::Repository,
    workdir: &std::path::Path,
    paths: &[String],
    ignore: &mut SubmoduleIgnore,
    patch_output: bool,
) {
    if repo.config_snapshot().string("diff.submodule").is_none() {
        return;
    }
    // `!diffopt->flags.ignore_dirty_submodules`: no gitlink is probed at all.
    if ignore.ignore_dirty {
        return;
    }
    let Ok(index) = repo.index_or_empty() else {
        return;
    };
    // An empty pathspec is "no limiting", which is why the matcher is built only
    // for a non-empty one — the same contract `PathspecMatcher::new` documents.
    let specs = match paths.is_empty() {
        true => None,
        false => match super::log::PathspecMatcher::new(repo, paths) {
            Ok(m) => Some(m),
            Err(_) => return,
        },
    };
    ignore.load_per_path(repo);
    for entry in index.entries() {
        if entry.stage() != gix::index::entry::Stage::Unconflicted
            || index_mode_kind(entry.mode) != Some(EntryKind::Commit)
        {
            continue;
        }
        let path = entry.path(&index).to_owned();
        if specs.as_ref().is_some_and(|s| !s.matches(&path)) {
            continue;
        }
        // `flags.ignore_submodules` -> `changed = 0` and no probe.
        if ignore.ignored(&path) {
            continue;
        }
        // submodule.c:1896-1902: a path that is not a git directory is "not checked
        // out, so it is not modified" and returns before `start_command()`.
        let Ok(sub) = gix::open(workdir.join(gix::path::from_bstr(path.as_bstr()).as_ref())) else {
            continue;
        };
        // `ie_match_stat()` on a gitlink is `ce_compare_gitlink()`: the entry counts
        // as changed when the submodule's `HEAD` no longer resolves to the object the
        // gitlink records. Without `DIFF_FORMAT_PATCH` (`flags.dirty_submodules`,
        // diff.c:5335-5336) that cancels the probe.
        let changed = sub.head_id().map(gix::Id::detach).ok() != Some(entry.id);
        if changed && !patch_output {
            continue;
        }
        if let Some(v) = sub.config_snapshot().string("diff.submodule") {
            let raw = v.to_str_lossy();
            if parse_submodule_params(&raw).is_none() {
                eprintln!("warning: Unknown value for 'diff.submodule' config variable: '{raw}'");
            }
        }
    }
}

/// The index vs. the worktree (plain `git diff`).
fn collect_index_worktree(
    repo: &gix::Repository,
    workdir: &std::path::Path,
    paths: &[String],
    deltas: &mut Vec<Delta>,
    // `match_stat_with_submodule()`'s view of a gitlink: [`SubmoduleIgnore::status_mode`].
    submodules: gix::status::Submodule,
    ita_invisible: bool,
    // `revs->max_count` → `diff_unmerged_stage` (diff-lib.c:107): which conflict
    // stage the ordinary pair of an unmerged path compares. `None` is git's `-1`,
    // which `run_diff_files()` reads as stage 2.
    unmerged_stage: Option<u8>,
    // `revs->combine_merges`: a path with both stage 2 and stage 3 goes to
    // `combined` instead of the queue.
    combine: bool,
    combined: &mut Vec<CombinedPath>,
) -> Result<()> {
    let index = repo.index_or_empty()?;
    racy_content_check_attrs(repo, &index, paths)?;
    let stage_table = conflict_stage_table(&index);
    let conflicts = conflict_stages(&index);
    let patterns: Vec<BString> = paths.iter().map(|p| BString::from(p.as_str())).collect();
    let stat_opts = repo.stat_options()?;
    let mut iter = repo
        .status(gix::progress::Discard)?
        .index_worktree_submodules(submodules)
        .index_worktree_options_mut(|o| {
            o.dirwalk_options = None; // exclude untracked files, matching `git diff`
            o.rewrites = None; // no rename detection
            // `convert_attrs()`' one check reports, where `ie_match_stat()` and
            // `diff_populate_filespec()` read a file ([`racy_content_check_attrs`],
            // [`skip_stat_unmatch`]).
            o.quiet_attributes = true;
        })
        .into_index_worktree_iter(patterns)?;

    let mut seen_conflicts: Vec<BString> = Vec::new();
    let mode_rules = super::update_index::ModeRules::from_repo(repo);
    for item in iter.by_ref() {
        let item = item?;
        if let gix::status::index_worktree::Item::Modification {
            rela_path, status, ..
        } = &item
        {
            if matches!(
                status,
                gix::status::plumbing::index_as_worktree::EntryStatus::Conflict { .. }
            ) {
                if !seen_conflicts.contains(rela_path) {
                    seen_conflicts.push(rela_path.clone());
                }
                continue;
            }
        }
        if let Some((path, new, dirty, head)) = worktree_new_side(Some(workdir), mode_rules, item)? {
            // A worktree entry with no index counterpart cannot happen here (the
            // dirwalk is off), so the old side is always the index entry.
            let entry = index
                .entry_by_path(path.as_bstr())
                .ok_or_else(|| anyhow::anyhow!("no index entry for {path:?}"))?;
            let old_kind = index_mode_kind(entry.mode).unwrap_or(EntryKind::Blob);
            // `run_diff_files()` (diff-lib.c): under `ita_invisible_in_index` an
            // `add -N` entry is reported through `diff_addremove('+', …)` — an
            // addition with no pre-image at all — rather than as a modification of
            // the empty blob the entry names. `--ita-visible-in-index` is the other
            // half: the entry stands, and the pair is the ordinary modification.
            // Only the entry gix reported *as* intent-to-add: a removed one took
            // `check_removed()`'s branch above the flag test in `run_diff_files()`
            // and is a plain deletion against the empty blob the entry names.
            let ita = ita_invisible
                && matches!(new, NewSide::Worktree(_))
                && entry.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD);
            let old = (!ita).then_some((entry.id, old_kind));
            let mut delta = Delta::plain(path, old, new);
            delta.dirty_submodule = dirty;
            delta.new_commit = head;
            // `run_diff_files()` leaves a moved gitlink's post-image invalid, so
            // `--raw` prints all-zero for it; a submodule that is only dirty keeps
            // the id, since the gitlink itself did not move.
            delta.new_id = head.filter(|h| *h == entry.id);
            deltas.push(delta);
        }
    }
    // An entry whose stat data `ie_match_stat()` rejects is queued by `diff_change()`
    // with the null post-image id whatever its content (diff-lib.c:278-285); gix
    // proved these entries' content equal and keeps them for an index write instead
    // of yielding them, so they are queued here for [`skip_stat_unmatch`] to drop and
    // count. A racily clean entry whose stat still matches is `ie_match_stat()`'s own
    // content check (read-cache.c:418-420) and never reaches the queue.
    if let Some(outcome) = iter.outcome_mut() {
        let wt_index = &outcome.worktree_index;
        for (at, new_stat) in outcome.needs_update() {
            let entry = &wt_index.entries()[at];
            if new_stat.matches(&entry.stat, stat_opts) {
                continue;
            }
            let Some(kind) = index_mode_kind(entry.mode) else {
                continue;
            };
            let path = entry.path(wt_index).to_owned();
            deltas.push(Delta::plain(path, Some((entry.id, kind)), NewSide::Worktree(kind)));
        }
    }

    // `run_diff_files()` reports an unmerged path twice: once as the `U` pair, and
    // once as the ordinary stage-2-vs-worktree modification — unless the combined
    // diff takes it first:
    //
    // ```c
    // if (revs->combine_merges && num_compare_stages == 2) {
    //         show_combined_diff(dpath, 2, revs);
    //         free(dpath);
    //         continue;
    // }
    // ```
    //
    // (diff-lib.c:211-215.) `dpath` is the file as the result — `wt_mode` from
    // `ce_mode_from_stat()`, `0` for a removed file, and the null id — against
    // stage 2 as the first parent and stage 3 as the second, each `M`. Neither the
    // `U` pair nor the stage pair is queued for such a path.
    for path in seen_conflicts {
        // `wt_mode` (diff-lib.c:157-167) is `check_removed()` and
        // `ce_mode_from_stat()` against the path's first entry, its lowest stage.
        let first_stage_kind = stage_table
            .get(&path)
            .and_then(|s| s.iter().flatten().next().map(|(_, k)| *k))
            .unwrap_or(EntryKind::Blob);
        let unmerged_kind = conflict_worktree_kind(workdir, mode_rules, first_stage_kind, &path);
        if let (true, Some(s)) = (combine, conflicts.get(&path)) {
            // `grab_blob()` (combine-diff.c:313-321): a gitlink stage reads as its
            // `Subproject commit` line, never as an object.
            let side = |(id, kind): (ObjectId, EntryKind)| -> Result<CombinedSide> {
                Ok(CombinedSide { kind: Some(kind), id, bytes: grab_blob(repo, kind, id)?, status: b'M', path: None })
            };
            // `dpath->mode` is `wt_mode`, which `show_raw_diff()` prints; the patch
            // reads the file again and takes the mode its own `lstat()` gives
            // (combine-diff.c:1079), a directory `check_removed()` called removed
            // reading as an empty result rather than a deleted one.
            let parents = vec![side(s.ours)?, side(s.theirs)?];
            let id = repo.object_hash().null();
            let (patch_kind, bytes, result_deleted, convert_result) =
                combined_worktree_result(repo, workdir, &path, unmerged_kind, id, &parents)?;
            combined.push(CombinedPath {
                path: path.clone(),
                kind: unmerged_kind,
                patch_kind,
                result_deleted,
                convert_result,
                binary: None,
                id,
                bytes,
                parents,
            });
            continue;
        }
        deltas.push(Delta {
            path: path.clone(),
            old: None,
            old_worktree: false,
            new: match unmerged_kind {
                Some(k) => NewSide::Worktree(k),
                None => NewSide::Absent,
            },
            unmerged: true,
            src_path: None,
            score: 0,
            status: 0,
            new_id: None,
            old_raw_id: None,
            old_dirty_submodule: 0,
            dirty_submodule: 0,
            new_commit: None,
            drivers: PairDrivers::default(),
            textconv: None,
            unstripped: None,
            populated: false,
            judged: (false, false),
        });
        // ```c
        // pair = diff_unmerge(&revs->diffopt, ce->name);
        // ...
        // if (ce_stage(ce) != diff_unmerged_stage)
        //         continue;
        // ```
        // (diff-lib.c:221-226.) `ce` is the *last* entry of the path that matched
        // the wanted stage, so a path that never carried it — `--base` on a file
        // both sides created — stops at the `U` pair alone.
        let wanted = stage_table
            .get(&path)
            .and_then(|s| {
                usize::from(unmerged_stage.unwrap_or(2))
                    .checked_sub(1)
                    .and_then(|at| s.get(at).copied().flatten())
            });
        // The stage entry goes through `check_removed()` and `ce_mode_from_stat()`
        // again as `ce` (diff-lib.c:258-273). A file it cannot find is
        // `diff_addremove('-', ...)` of the stage entry (diff-lib.c:252-262), the
        // same deletion a stage-0 entry gets.
        let stage_kind = wanted.and_then(|(_, k)| conflict_worktree_kind(workdir, mode_rules, k, &path));
        if let (Some(side), None) = (wanted, stage_kind) {
            deltas.push(Delta::plain(path, Some(side), NewSide::Absent));
        } else if let (Some(side), Some(k)) = (wanted, stage_kind) {
            // The stage's zeroed stat never matches, so the pair is queued with the null
            // post-image id; a file that still holds the stage blob is dropped (and
            // counted) by [`skip_stat_unmatch`], though the `U` pair stays.
            deltas.push(Delta::plain(path, Some(side), NewSide::Worktree(k)));
        }
    }
    Ok(())
}

/// The post-image of an index-vs-worktree type change: the worktree's own type,
/// which `run_diff_files()` derives with `ce_mode_from_stat()` and `run_diff()`
/// then renders as a deletion followed by a creation.
///
/// A directory never reaches here. gix-status intercepts `metadata.is_dir()`
/// (`gix-status/src/index_as_worktree/function.rs:379-393`) before
/// `change_to_match_fs()` runs and reports `Change::Removed` for every non-submodule
/// entry, so `change_to_match_fs()`'s `stat.is_dir() => Mode::COMMIT` arm
/// (`gix-index/src/entry/mode.rs:60-61`) is unreachable from this path and
/// `new_kind` is never `Commit` unless `old_kind` already was. The directory case
/// is handled where gix raises it, in [`removed_or_gitlink`].
fn worktree_type_change(
    rela_path: BString,
    worktree_mode: gix::index::entry::Mode,
) -> Result<Option<(BString, NewSide, u8, Option<ObjectId>)>> {
    let Some(new_kind) = index_mode_kind(worktree_mode) else {
        bail!(
            "worktree mode {:o} at {rela_path:?} has no tree-entry equivalent",
            worktree_mode.bits()
        )
    };
    Ok(Some((rela_path, NewSide::Worktree(new_kind), 0, None)))
}

/// `check_removed()` (diff-lib.c:22) deciding whether a vanished blob really is a
/// deletion:
///
/// ```c
/// if (S_ISDIR(st->st_mode)) {
///         struct object_id sub;
///         if (!S_ISGITLINK(ce->ce_mode) &&
///             resolve_gitlink_ref(ce->name, "HEAD", &sub))
///                 return 1;
/// }
/// return 0;
/// ```
///
/// A tracked blob whose name a *directory* has taken is only removed when that
/// directory is not a repository. When it is one, `check_removed()` returns 0 and
/// `run_diff_files()` gives the pair `ce_mode_from_stat()`'s `S_IFGITLINK`, so the
/// change is a type change to `160000` — `T` in `--raw`, `mode change 100644 =>
/// 160000` in `--summary`, and a deletion section followed by a
/// `Subproject commit <oid>` creation in the patch.
///
/// gix-status cannot make that call: it reports `Change::Removed` for any
/// non-submodule entry whose path is a directory, so the lookup happens here.
/// `resolve_gitlink_ref()` is `gix::open(<dir>)` + `head_id()` — the same two calls
/// [`super::commit`] uses to stage a directory that turned out to be a submodule.
/// A repository whose `HEAD` is unborn resolves to nothing, and git treats that as
/// a plain removal too.
fn removed_or_gitlink(
    workdir: Option<&std::path::Path>,
    rela_path: BString,
) -> Option<(BString, NewSide, u8, Option<ObjectId>)> {
    let removed = (rela_path.clone(), NewSide::Absent, 0, None);
    let Some(workdir) = workdir else { return Some(removed) };
    let abs = workdir.join(gix::path::from_bstr(rela_path.as_bstr()).as_ref());
    if !abs.is_dir() {
        return Some(removed);
    }
    match gix::open(&abs)
        .ok()
        .and_then(|sub| sub.head_id().ok().map(|h| h.detach()))
    {
        // `run_diff_files()` leaves the worktree gitlink's filespec invalid, so the
        // post-image keeps no `--raw` id; the commit rides along for the patch.
        Some(head) => Some((rela_path, NewSide::Worktree(EntryKind::Commit), 0, Some(head))),
        None => Some(removed),
    }
}

/// The "new" side an index-vs-worktree status item implies, together with the
/// `DIRTY_SUBMODULE_*` bits and the checked-out submodule commit it carries, or
/// `None` when the item is not a change.
fn worktree_new_side(
    workdir: Option<&std::path::Path>,
    mode_rules: super::update_index::ModeRules,
    item: gix::status::index_worktree::Item,
) -> Result<Option<(BString, NewSide, u8, Option<ObjectId>)>> {
    use gix::status::index_worktree::Item;
    use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};

    let Item::Modification {
        entry,
        rela_path,
        status,
        ..
    } = item
    else {
        // Untracked/ignored entries never appear in `git diff` (the dirwalk is off),
        // and rename tracking is disabled.
        return Ok(None);
    };
    let old_kind = index_mode_kind(entry.mode).unwrap_or(EntryKind::Blob);
    if matches!(old_kind, EntryKind::Commit) {
        // A gitlink's post-image is the commit its worktree currently has checked
        // out — `run_diff_files()` fills the filespec with that id and leaves it
        // marked invalid, which is why `--raw` still prints all-zero for it once it
        // has moved. Local damage inside the submodule rides along as
        // `two->dirty_submodule`.
        return Ok(match status {
            EntryStatus::Change(Change::SubmoduleModification(sm)) => {
                let head = sm.checked_out_head_id.unwrap_or(entry.id);
                let dirty = if sm.changes.as_ref().is_some_and(|c| !c.is_empty()) {
                    super::diff_pairs::DIRTY_SUBMODULE_MODIFIED
                } else {
                    0
                };
                Some((rela_path, NewSide::Worktree(EntryKind::Commit), dirty, Some(head)))
            }
            // The whole submodule directory is gone from the worktree.
            EntryStatus::Change(Change::Removed) => Some((rela_path, NewSide::Absent, 0, None)),
            // The gitlink's path is no longer a directory. `ce_mode_from_stat()`
            // gives the pair the worktree's own type and `run_diff()` then splits it.
            EntryStatus::Change(Change::Type { worktree_mode }) => {
                worktree_type_change(rela_path, worktree_mode)?
            }
            _ => None,
        });
    }
    Ok(match status {
        EntryStatus::Change(Change::Modification {
            executable_bit_changed,
            ..
        }) => {
            let new_kind = if executable_bit_changed {
                toggle_exec(old_kind)
            } else {
                old_kind
            };
            Some((rela_path, NewSide::Worktree(new_kind), 0, None))
        }
        // gix reports every non-submodule entry whose path became a directory as a
        // removal; `check_removed()` only agrees when the directory is not a
        // repository. See [`removed_or_gitlink`].
        EntryStatus::Change(Change::Removed) => removed_or_gitlink(workdir, rela_path),
        EntryStatus::Change(Change::Type { worktree_mode }) => {
            worktree_type_change(rela_path, worktree_mode)?
        }
        // Only `git diff <rev>` reaches here with a conflicted path (`git diff` with
        // no revision intercepts it first). `unpack_trees()` hands `oneway_diff()`
        // the path's lowest stage as `idx`, which is `entry`, and `show_modified()`
        // asks `get_stat_data()` (diff-lib.c:315-342) for the worktree side:
        // `check_removed()` finding no file — or failing — returns -1, which
        // `report_missing` turns into the tree entry's deletion (diff-lib.c:400-406);
        // a file that is there never matches the stage's zeroed stat, so the pair
        // takes `ce_mode_from_stat(idx, st.st_mode)` and the null id.
        EntryStatus::Conflict { .. } => {
            let Some(root) = workdir else {
                return Ok(Some((rela_path, NewSide::Worktree(old_kind), 0, None)));
            };
            match conflict_worktree_kind(root, mode_rules, old_kind, &rela_path) {
                None => Some((rela_path, NewSide::Absent, 0, None)),
                // The submodule's checked-out commit rides along, as in
                // [`removed_or_gitlink`].
                Some(EntryKind::Commit) => {
                    let abs = root.join(gix::path::from_bstr(rela_path.as_bstr()));
                    let head = gix::open(&abs).ok().and_then(|sub| sub.head_id().ok().map(|h| h.detach()));
                    Some((rela_path, NewSide::Worktree(EntryKind::Commit), 0, head))
                }
                Some(kind) => Some((rela_path, NewSide::Worktree(kind), 0, None)),
            }
        }
        // gix reports an `add -N` entry as its own status rather than as a
        // modification. The file is known to exist — the removal and directory
        // tests both run ahead of the flag check
        // (`gix-status/src/index_as_worktree/function.rs:415-442`) — so its
        // post-image is the worktree's own content, at `ce_mode_from_stat()`'s mode.
        EntryStatus::IntentToAdd => workdir
            .and_then(|root| worktree_kind(root, &rela_path))
            .map(|k| (rela_path, NewSide::Worktree(k), 0, None)),
        // Submodule content modification and stat-only refreshes produce no
        // textual diff.
        EntryStatus::Change(Change::SubmoduleModification(_)) | EntryStatus::NeedsUpdate(_) => None,
    })
}

/// The stage 2 ("ours") and stage 3 ("theirs") blobs of a conflicted path.
struct Stages {
    ours: (ObjectId, EntryKind),
    theirs: (ObjectId, EntryKind),
}

/// Every conflicted path's three stages, indexed `[base, ours, theirs]`.
///
/// `run_diff_files()` walks the entries of one path in index order and keeps the one
/// whose `ce_stage()` equals `diff_unmerged_stage` (diff-lib.c:203-204), so an absent
/// stage simply leaves that slot empty — which is the whole of `--base`'s behaviour
/// on a path both sides created.
fn conflict_stage_table(
    index: &gix::index::State,
) -> BTreeMap<BString, [Option<(ObjectId, EntryKind)>; 3]> {
    let mut per_path: BTreeMap<BString, [Option<(ObjectId, EntryKind)>; 3]> = BTreeMap::new();
    for entry in index.entries() {
        let slot = match entry.stage() {
            gix::index::entry::Stage::Base => 0,
            gix::index::entry::Stage::Ours => 1,
            gix::index::entry::Stage::Theirs => 2,
            gix::index::entry::Stage::Unconflicted => continue,
        };
        let kind = index_mode_kind(entry.mode).unwrap_or(EntryKind::Blob);
        per_path.entry(entry.path(index).to_owned()).or_default()[slot] = Some((entry.id, kind));
    }
    per_path
}

fn conflict_stages(index: &gix::index::State) -> BTreeMap<BString, Stages> {
    let mut per_path: BTreeMap<BString, [Option<(ObjectId, EntryKind)>; 2]> = BTreeMap::new();
    for entry in index.entries() {
        let slot = match entry.stage() {
            gix::index::entry::Stage::Ours => 0,
            gix::index::entry::Stage::Theirs => 1,
            _ => continue,
        };
        let kind = index_mode_kind(entry.mode).unwrap_or(EntryKind::Blob);
        per_path
            .entry(entry.path(index).to_owned())
            .or_default()[slot] = Some((entry.id, kind));
    }
    per_path
        .into_iter()
        .filter_map(|(path, [ours, theirs])| {
            Some((
                path,
                Stages {
                    ours: ours?,
                    theirs: theirs?,
                },
            ))
        })
        .collect()
}

/// Every path with at least one non-zero stage, in index order.
fn unmerged_paths(index: &gix::index::State) -> Vec<BString> {
    let mut out: Vec<BString> = Vec::new();
    for entry in index.entries() {
        if entry.stage() == gix::index::entry::Stage::Unconflicted {
            continue;
        }
        let path = entry.path(index).to_owned();
        if out.last() != Some(&path) {
            out.push(path);
        }
    }
    out
}

/// The worktree side of a conflicted entry `ce` whose stat cannot match (an
/// unmerged stage carries none): `check_removed()` (diff-lib.c:42-66), then
/// `ce_mode_from_stat(ce, st.st_mode)` (read-cache.h:8-21) for an entity that is
/// still there. `None` is a removed file — no `lstat()`, a symlink leading the path,
/// or a directory that is neither the gitlink `ce` names nor a repository — and
/// also `check_removed()`'s -1, which `get_stat_data()` reports as the same
/// deletion (diff-lib.c:322-324).
fn conflict_worktree_kind(
    workdir: &std::path::Path,
    rules: super::update_index::ModeRules,
    ce_kind: EntryKind,
    path: &BString,
) -> Option<EntryKind> {
    let abs = workdir.join(gix::path::from_bstr(path.as_bstr()));
    let meta = gix::index::fs::Metadata::from_path_no_follow(&abs).ok()?;
    if super::check_ignore::has_symlink_leading_path(workdir, path.as_bstr()) {
        return None;
    }
    if meta.is_dir() {
        // `if (!S_ISGITLINK(ce->ce_mode) && resolve_gitlink_ref(ce->name, "HEAD", &sub))
        //         return 1;` — and a directory that stays is `create_ce_mode(S_IFDIR)`.
        let repo_head = gix::open(&abs).ok().and_then(|sub| sub.head_id().ok().map(|h| h.detach()));
        return (ce_kind == EntryKind::Commit || repo_head.is_some()).then_some(EntryKind::Commit);
    }
    let ce_mode = gix::index::entry::Mode::from_bits_truncate(kind_mode(ce_kind));
    index_mode_kind(super::update_index::ce_mode_from_stat(rules, Some(ce_mode), &meta))
}

fn worktree_kind(workdir: &std::path::Path, path: &BString) -> Option<EntryKind> {
    let full = workdir.join(gix::path::from_bstr(path.as_bstr()));
    let meta = std::fs::symlink_metadata(&full).ok()?;
    if meta.is_symlink() {
        return Some(EntryKind::Link);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return Some(EntryKind::BlobExecutable);
        }
    }
    Some(EntryKind::Blob)
}

fn tree_entry(tree: &gix::Tree<'_>, path: &BString) -> Result<Option<(ObjectId, EntryKind)>> {
    let components: Vec<&[u8]> = path.as_slice().split(|b| *b == b'/').collect();
    let entry = tree.lookup_entry(components)?;
    Ok(entry.map(|e| (e.object_id(), e.mode().kind())))
}

/// One revision spec as the object `setup_revisions()` pended for it.
///
/// `get_oid_basic()` reads a `<ref>@{…}` operand with `repo_dwim_log()` and then
/// `read_ref_at()` (`object-name.c:742-789`), never with the revspec grammar, and
/// the two disagree: gitoxide answers with the selected entry's raw *new* id where
/// `read_ref_at()` keeps the ref's current value — the null id for the record a
/// `git branch -m` round trip leaves behind. See [`crate::objname::reflog_oid`].
/// The operand loop resolves the same way, so this only keeps the second look-up
/// (the one that wants a tree) in step with the first.
fn rev_object<'r>(repo: &'r gix::Repository, spec: &str) -> Result<gix::Object<'r>> {
    if crate::objname::is_reflog_operand(spec) {
        if let Some(id) = crate::objname::reflog_oid(repo, spec) {
            return Ok(repo.find_object(id)?);
        }
    }
    // `repo_get_oid()` and not gitoxide's grammar, for the same reason the reflog
    // branch above is here: `get_oid_basic()`'s rewrites are not gitoxide's.
    // A bare `rev_parse_single()` here left `git diff @@{u}`, `git diff @{-2}@{u}`
    // and `git diff @{push}@{0}` reporting gitoxide's parser error —
    // `unconsumed input: "@{u}"` — where stock 2.55.0 diffs against the upstream.
    // [`crate::objname::resolve_quiet`] rather than `resolve`, because the
    // operand loop has already resolved this name once and `get_oid_basic()`
    // warns once per resolution.
    if let Some(id) = crate::objname::resolve_quiet(repo, spec) {
        return Ok(repo.find_object(id)?);
    }
    Ok(repo.rev_parse_single(spec)?.object()?)
}

/// A single revision spec into a tree id, defaulting to `HEAD^{tree}` (or the empty
/// tree if `HEAD` is unborn) when no spec is given.
fn tree_id_for(repo: &gix::Repository, spec: Option<&String>) -> Result<ObjectId> {
    Ok(match spec {
        Some(s) => rev_object(repo, s.as_str())?.peel_to_tree()?.id,
        // `add_head_to_pending()` (revision.c:335-345) is `repo_get_oid("HEAD")`,
        // and `cmd_diff()` pends the empty tree when that finds nothing
        // (builtin/diff.c:558-565).
        None => match crate::objname::resolve(repo, "HEAD") {
            Some(id) => repo.find_object(id)?.peel_to_tree()?.id,
            None => ObjectId::empty_tree(repo.object_hash()),
        },
    })
}

/// The `setup_revisions()` options that only shape a history walk or a commit
/// header — ordering, simplification, parent rewriting, the pretty format, notes
/// display. `git diff` runs the same parser, so it accepts every one of them, and
/// none reaches anything a diff prints: `cmd_diff()` never walks and never
/// formats a commit. Options that pend refs (`--all`, `--branches`), that select
/// a diff-merges mode (`-m`, `-c`, `--cc`), that `builtin_diff_index()` refuses
/// (`--max-count`, `--since`), or that validate a value are deliberately absent.
///
/// Measured against stock git 2.56.0: for each entry, `git diff <fmt> <opt>
/// <operands>` is byte-identical to the same line without it, on stdout, stderr
/// and exit code, for `--stat`, `-p`, `--raw` and `--cc` over no operand, one
/// commit, two commits, `--cached`, a three-tree combined diff, `<merge>^@`,
/// `A...B` and two blobs.
fn walk_only_option(a: &str) -> bool {
    matches!(
        a,
        "--graph"
            | "--oneline"
            | "--pretty"
            | "--first-parent"
            | "--exclude-first-parent-only"
            | "--no-walk"
            | "--do-walk"
            | "--reverse"
            | "--abbrev-commit"
            | "--no-abbrev-commit"
            | "--left-right"
            | "--left-only"
            | "--right-only"
            | "--topo-order"
            | "--date-order"
            | "--author-date-order"
            | "--in-commit-order"
            | "--boundary"
            | "--cherry"
            | "--cherry-mark"
            | "--cherry-pick"
            | "--merges"
            | "--no-merges"
            | "--no-min-parents"
            | "--no-max-parents"
            | "--dense"
            | "--sparse"
            | "--full-history"
            | "--simplify-merges"
            | "--simplify-by-decoration"
            | "--ancestry-path"
            | "--show-pulls"
            | "--remove-empty"
            | "--parents"
            | "--children"
            | "--log-size"
            | "--relative-date"
            | "--show-signature"
            | "--show-linear-break"
            | "--expand-tabs"
            | "--no-expand-tabs"
            | "--notes"
            | "--no-notes"
            | "--show-notes"
            | "--standard-notes"
            | "--no-standard-notes"
            | "--unpacked"
            | "--objects"
            | "--no-kept-objects"
            | "--invert-grep"
            | "--all-match"
            | "--single-worktree"
    )
}

/// Every option name stock `git diff` resolves — the union of what `setup_revisions()`
/// and `diff_opt_parse()` consume plus the handful `cmd_diff` dispatches on. A name
/// missing from this table is one git itself rejects, which is the only case that may
/// take the `invalid option` path; anything present here that this port has not
/// implemented keeps saying so, rather than blaming git for the gap.
///
/// Established by running every candidate name through stock git 2.55.0 and keeping
/// those it does not answer with `error: invalid option:`.
const KNOWN_LONG: &[&str] = &[
    "--abbrev",
    "--abbrev-commit",
    "--all",
    "--anchored",
    "--base",
    "--basic-regexp",
    "--binary",
    "--bisect",
    "--branches",
    "--break-rewrites",
    "--cached",
    "--cc",
    "--check",
    "--children",
    "--color",
    "--color-moved",
    "--color-moved-ws",
    "--color-words",
    "--combined-all-paths",
    "--compact-summary",
    "--count",
    "--cumulative",
    "--date-order",
    "--default-prefix",
    "--diff-algorithm",
    "--diff-filter",
    "--diff-merges",
    "--dirstat",
    "--dirstat-by-file",
    "--dst-prefix",
    "--exclude-hidden",
    "--exit-code",
    "--extended-regexp",
    "--ext-diff",
    "--find-copies",
    "--find-copies-harder",
    "--find-object",
    "--find-renames",
    "--fixed-strings",
    "--follow",
    "--full-index",
    "--function-context",
    "--histogram",
    "--ignore-all-space",
    "--ignore-blank-lines",
    "--ignore-cr-at-eol",
    "--ignore-matching-lines",
    "--ignore-space-at-eol",
    "--ignore-space-change",
    "--ignore-submodules",
    "--indent-heuristic",
    "--inter-hunk-context",
    "--irreversible-delete",
    "--ita-invisible-in-index",
    "--ita-visible-in-index",
    "--left-only",
    "--left-right",
    "--line-prefix",
    "--max-age",
    "--max-count",
    "--max-depth",
    "--min-age",
    "--minimal",
    "--name-only",
    "--name-status",
    "--no-abbrev",
    "--no-color",
    "--no-color-moved",
    "--no-color-moved-ws",
    "--no-compact-summary",
    "--no-diff-merges",
    "--no-exit-code",
    "--no-ext-diff",
    "--no-find-copies-harder",
    "--no-follow",
    "--no-full-index",
    "--no-function-context",
    "--no-ignore-matching-lines",
    "--no-indent-heuristic",
    "--no-index",
    "--no-max-parents",
    "--no-merges",
    "--no-min-parents",
    "--no-notes",
    "--no-patch",
    "--no-prefix",
    "--no-quiet",
    "--no-relative",
    "--no-rename-empty",
    "--no-renames",
    "--no-text",
    "--no-textconv",
    "--notes",
    "--numstat",
    "--ours",
    "--output",
    "--output-indicator-context",
    "--output-indicator-new",
    "--output-indicator-old",
    "--parents",
    "--patch",
    "--patch-with-raw",
    "--patch-with-stat",
    "--patience",
    "--perl-regexp",
    "--pickaxe-all",
    "--pickaxe-regex",
    "--quiet",
    "--raw",
    "--regexp-ignore-case",
    "--relative",
    "--remerge-diff",
    "--remotes",
    "--remove-empty",
    "--rename-empty",
    "--reverse",
    "--right-only",
    "--rotate-to",
    "--shortstat",
    "--skip-to",
    "--sparse",
    "--src-prefix",
    "--staged",
    "--stat",
    "--stat-count",
    "--stat-graph-width",
    "--stat-name-width",
    "--stat-width",
    "--stdin",
    "--summary",
    "--tags",
    "--text",
    "--textconv",
    "--theirs",
    "--topo-order",
    "--unified",
    "--unpacked",
    "--word-diff",
    "--word-diff-regex",
    "--ws-error-highlight",
];

/// The short options the same probe found stock `git diff` accepts.
const KNOWN_SHORT: &[u8] = b"abcghilmnpqrstuvwzBCDEFGIMOPRSUWX0123";

/// Whether stock `git diff` resolves `arg` to an option at all.
///
/// A long option is looked up without its `=<value>`; a short option carries its value
/// attached (`-S<string>`, `-U3`), so only the letter is looked up.
/// Which slot of `options->output_indicators[]` a `--output-indicator-*` name
/// names, in git's `OUTPUT_INDICATOR_NEW`/`_OLD`/`_CONTEXT` order (diff.h:378-380).
fn indicator_slot(name: &str) -> Option<usize> {
    match name {
        "--output-indicator-new" => Some(0),
        "--output-indicator-old" => Some(1),
        "--output-indicator-context" => Some(2),
        _ => None,
    }
}

/// `diff_opt_char()` (diff.c:5593): store `arg[0]`, refusing anything longer than
/// one byte. The empty string stores the NUL that terminates it, which
/// `emit_line_0()` then declines to write.
fn set_indicator(
    indicators: &mut (u8, u8, u8),
    name: &str,
    val: &str,
) -> std::result::Result<(), String> {
    let Some(slot) = indicator_slot(name) else {
        return Ok(());
    };
    if val.len() > 1 {
        return Err(format!("error: {} expects a character, got '{val}'", &name[2..]));
    }
    let c = val.as_bytes().first().copied().unwrap_or(0);
    match slot {
        0 => indicators.0 = c,
        1 => indicators.1 = c,
        _ => indicators.2 = c,
    }
    Ok(())
}

/// Whether a valid `--diff-merges` value selects `set_combined()` or
/// `set_dense_combined()` (diff-merges.c:76-79), i.e. leaves `revs->combine_merges`
/// raised. `m`/`on` run `set_to_default`, which only `log.diffMerges` can point
/// anywhere but `set_separate()`, and `git diff` never reads that key.
fn diff_merges_combines(v: &str) -> bool {
    matches!(v, "c" | "combined" | "cc" | "dense-combined")
}

/// Whether a valid `--diff-merges` value selects `set_dense_combined()`
/// (diff-merges.c:78-79).
fn diff_merges_dense(v: &str) -> bool {
    matches!(v, "cc" | "dense-combined")
}

/// `func_by_opt()` (diff-merges.c:68-86): the `--diff-merges=<v>` values git maps to
/// a setup function. Anything else is `die("invalid value for '%s': '%s'")`.
fn is_diff_merges_value(v: &str) -> bool {
    matches!(
        v,
        "off"
            | "none"
            | "1"
            | "first-parent"
            | "separate"
            | "c"
            | "combined"
            | "cc"
            | "dense-combined"
            | "r"
            | "remerge"
            | "m"
            | "on"
    )
}

pub(crate) fn is_known_option(arg: &str) -> bool {
    match arg.starts_with("--") {
        true => KNOWN_LONG.contains(&arg.split_once('=').map_or(arg, |(n, _)| n)),
        false => arg.as_bytes().get(1).is_some_and(|c| KNOWN_SHORT.contains(c)),
    }
}

/// `builtin_diff_files()` (builtin/diff.c:267) reporting an argument no part of
/// `setup_revisions()` claimed:
///
/// ```text
/// error(_("invalid option: %s"), argv[1]);
/// usage(builtin_diff_usage);
/// ```
///
/// The other three dispatch targets — `builtin_diff_index()` (diff.c:150),
/// `builtin_diff_tree()` (diff.c:187) and `builtin_diff_combined()` (diff.c:220) — reach
/// the same leftover through a bare `usage(builtin_diff_usage)` with no `error()` ahead
/// of it, so the message appears only when no revision was given. Both exit 129, since
/// `usage()` is what ends the process either way.
fn invalid_option(arg: &str, have_revision: bool) -> ExitCode {
    if !have_revision {
        eprintln!("error: invalid option: {arg}");
    }
    usage_error()
}

/// What `git diff` says about a value-taking option whose value slot is empty —
/// because the option stood last on the line, or because the next slot held the
/// `--` that `setup_revisions()` cuts the option region at.
///
/// Three parsers own these options and each words the refusal its own way, which
/// is why this is one function rather than an `eprintln!` at each site:
///
///   * parse-options' `get_arg()` (parse-options.c:59-60) — ``error: <name>
///     requires a value``, no usage block, exit **129**. That covers everything
///     in `diff_opt_parse()`'s table, short (`-S`, `-l`, `-O`) and long alike;
///     `optname()` decides between ``switch `<c>'`` and ``option `<name>'`` from
///     the spelling, which is what [`diff_color::missing_value`] renders.
///   * `parse_long_opt()` (`revision.c`) for `--diff-merges`, whose
///     `die("Option '--%s' requires a value", ...)` is a `fatal:` at exit **128**.
///   * `handle_revision_opt()`'s own `-n` check (`revision.c`), which is neither:
///     ``error: -n requires an argument`` — an `error:` line at exit **128**.
///
/// All three are the observed stderr and status of git 2.55.0.
///
/// `-l`'s and `-n`'s value, wherever it was written: glued on (`-l5`, `-n5`) or in
/// the next argv slot (`-l 5`, `-n 5`). Both spellings reach the same parser, so
/// both reach the same refusal.
///
/// `-l` is `OPT_INTEGER('l', NULL, &options->rename_limit, ...)`, so the
/// diagnostic is parse-options' integer wording at 129 — ``switch `l' expects an
/// integer value with an optional k/m/g suffix``.
pub(super) fn parse_rename_limit(value: &str) -> Result<i64, ExitCode> {
    crate::optint::integer(&crate::optint::short_opt('l'), value).map_err(|e| {
        eprintln!("error: {e}");
        ExitCode::from(129)
    })
}

/// `-n`'s value through `parse_count()` (`revision.c`), whose `die()` is
/// `fatal: '<value>': not an integer` at 128. The parsed count is discarded:
/// `cmd_diff()` diffs the pending trees rather than walking, so `--max-count`
/// changes nothing it prints.
/// `revs->max_count` as `run_diff_files()` reads it for `diff_unmerged_stage`: any non-negative
/// count, with stages above 3 simply matching nothing.
fn max_count_stage(value: &str) -> Option<u8> {
    match super::log::parse_max_count(value) {
        Ok(Some(n)) => Some(u8::try_from(n).unwrap_or(u8::MAX)),
        _ => None,
    }
}

fn check_max_count(value: &str) -> Result<(), ExitCode> {
    match super::log::parse_max_count(value) {
        Ok(_) => Ok(()),
        Err(()) => {
            eprintln!("fatal: '{value}': not an integer");
            Err(ExitCode::from(128))
        }
    }
}

fn missing_value_refusal(flag: &str) -> ExitCode {
    if flag == "--diff-merges" {
        eprintln!("fatal: Option '--diff-merges' requires a value");
        return ExitCode::from(128);
    }
    if flag == "-n" {
        eprintln!("error: -n requires an argument");
        return ExitCode::from(128);
    }
    eprintln!("error: {}", diff_color::missing_value(flag));
    ExitCode::from(129)
}

/// `git_xmerge_config()`'s `diff.algorithm` arm:
///
/// ```c
/// if (!strcmp(var, "diff.algorithm")) {
///         int value_i = parse_algorithm_value(value);
///         if (value_i < 0)
///                 return error(_("unknown value for config '%s': %s"), var, value);
///         ...
/// }
/// ```
///
/// The same [`super::diff_optval::parse_algorithm_value`] table the flag reads, so
/// the config accepts exactly the four names, case-insensitively. An unrecognized
/// one is a hard config error (git exits 128) even when a CLI flag would have
/// overridden it.
pub(crate) fn parse_config_algorithm(name: &gix::bstr::BStr) -> Result<gix::diff::blob::Algorithm> {
    match super::diff_optval::parse_algorithm_value(&name.to_str_lossy()) {
        Some(alg) => Ok(alg),
        None => crate::git_fatal!("diff algorithm {:?} is not available", name.to_str_lossy()),
    }
}

/// The three outcomes of parsing a `-U`/`--unified` value, mirroring the two
/// distinct `error()` paths in git's `diff_opt_unified()`.
enum UnifiedValue {
    Context(u32),
    /// Trailing non-digit bytes (`*s != '\0'`) — "expects a numerical value".
    NotNumeric,
    /// A negative integer — "expects a non-negative integer".
    Negative,
}

/// Parse a `-U`/`--unified` value with git's `strtol(arg, &s, 10)` semantics:
/// leading whitespace and an optional sign are skipped, decimal digits are read,
/// and any trailing byte that is not part of the number (`*s != '\0'`) makes the
/// value non-numerical. An empty string yields context 0 (`strtol("")` performs no
/// conversion and leaves `*s` at the terminating NUL, which git accepts). Overflow
/// saturates rather than wrapping to a negative like git's `int` truncation would.
fn parse_unified(arg: &str) -> UnifiedValue {
    let b = arg.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let neg = matches!(b.get(i), Some(b'-'));
    if matches!(b.get(i), Some(b'+') | Some(b'-')) {
        i += 1;
    }
    let digits_start = i;
    let mut val: i64 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        val = val.saturating_mul(10).saturating_add((b[i] - b'0') as i64);
        i += 1;
    }
    // No digits consumed: strtol performs no conversion and leaves `s` at the
    // original pointer (offset 0), so anything but a wholly empty string is junk.
    let end = if i == digits_start { 0 } else { i };
    if end < b.len() {
        return UnifiedValue::NotNumeric;
    }
    if neg && val != 0 {
        return UnifiedValue::Negative;
    }
    UnifiedValue::Context(val.min(u32::MAX as i64) as u32)
}

/// Convert an index-entry mode into an [`EntryKind`], or `None` for tree entries.
fn index_mode_kind(mode: gix::index::entry::Mode) -> Option<EntryKind> {
    mode.to_tree_entry_mode().map(|m| m.kind())
}

/// Record a change from a tree-vs-index diff. Gitlink (`160000`) entries flow
/// through as `EntryKind::Commit` deltas, which `analyze()` renders as the
/// `Subproject commit <oid>` short-format submodule diff.
fn collect_index_change(change: gix::diff::index::ChangeRef<'_, '_>, deltas: &mut Vec<Delta>) {
    use gix::diff::index::ChangeRef;
    match change {
        ChangeRef::Addition {
            location,
            entry_mode,
            id,
            ..
        } => {
            if let Some(k) = index_mode_kind(entry_mode) {
                deltas.push(Delta::plain(
                    location.into_owned(),
                    None,
                    NewSide::Blob(id.into_owned(), k),
                ));
            }
        }
        ChangeRef::Deletion {
            location,
            entry_mode,
            id,
            ..
        } => {
            if let Some(k) = index_mode_kind(entry_mode) {
                deltas.push(Delta::plain(
                    location.into_owned(),
                    Some((id.into_owned(), k)),
                    NewSide::Absent,
                ));
            }
        }
        ChangeRef::Modification {
            location,
            previous_entry_mode,
            previous_id,
            entry_mode,
            id,
            ..
        } => {
            let ok = index_mode_kind(previous_entry_mode);
            let nk = index_mode_kind(entry_mode);
            if let (Some(ok), Some(nk)) = (ok, nk) {
                deltas.push(Delta::plain(
                    location.into_owned(),
                    Some((previous_id.into_owned(), ok)),
                    NewSide::Blob(id.into_owned(), nk),
                ));
            }
        }
        // Rewrites are disabled, so this never fires; ignore defensively.
        ChangeRef::Rewrite { .. } => {}
    }
}

/// Record a change from a tree-vs-tree diff.
fn collect_tree_change(
    change: gix::object::tree::diff::ChangeDetached,
    deltas: &mut Vec<Delta>,
) -> Result<()> {
    use gix::object::tree::diff::ChangeDetached;
    match change {
        ChangeDetached::Addition {
            location,
            entry_mode,
            id,
            ..
        } => {
            // Gitlinks (`160000`) flow through as `EntryKind::Commit` and are rendered
            // by `analyze()` as a `Subproject commit` submodule diff.
            if !entry_mode.is_tree() {
                deltas.push(Delta::plain(location, None, NewSide::Blob(id, entry_mode.kind())));
            }
        }
        ChangeDetached::Deletion {
            location,
            entry_mode,
            id,
            ..
        } => {
            if !entry_mode.is_tree() {
                deltas.push(Delta::plain(location, Some((id, entry_mode.kind())), NewSide::Absent));
            }
        }
        ChangeDetached::Modification {
            location,
            previous_entry_mode,
            previous_id,
            entry_mode,
            id,
        } => {
            if !entry_mode.is_tree() {
                deltas.push(Delta::plain(
                    location,
                    Some((previous_id, previous_entry_mode.kind())),
                    NewSide::Blob(id, entry_mode.kind()),
                ));
            }
        }
        // Rewrites are disabled, so this never fires; ignore defensively.
        ChangeDetached::Rewrite { .. } => {}
    }
    Ok(())
}

/// The `-p`/`--patch` body for one commit: its tree diffed against `parent`'s
/// tree (the empty tree for a root commit), rendered as git's `diff --git` patch
/// with `ctx` lines of context. This runs the exact delta pipeline `git diff`'s
/// tree-vs-tree path uses — `collect_tree_change` → `analyze` → `render_patch` —
/// so `git log -p` and `git diff` produce byte-identical patches (same index-line
/// abbreviation, `a/`/`b/` prefixes, and hunk formatting). Merge commits are the
/// caller's concern: git shows no diff for them without `-m`/`-c`/`--cc`, so `log`
/// only invokes this for commits with a single parent (or none).
#[allow(dead_code)] // shared single-parent patch renderer; kept for `log -p`/`diff` parity.
pub(crate) fn commit_patch(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parent: Option<ObjectId>,
    ctx: u32,
) -> Result<Vec<u8>> {
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;
    let r = patch_render(repo, &PatchOpts { ctx, ..Default::default() });
    let mut checks = AttrChecks::new(repo);
    commit_patch_with(repo, &mut cache, &mut checks, &r, commit.id, parent, &PatchOpts { ctx, ..Default::default() }, None, false, None)
}

/// The render settings `log -p`/`show` use for a patch body. Resolved once per
/// worker rather than per commit: `core.abbrev` cannot change mid-command, and
/// reading it is a config lookup.
fn patch_render(repo: &gix::Repository, opts: &PatchOpts) -> Render {
    let hash_kind = repo.object_hash();
    Render {
        // `git log -p`/`git show` honor core.abbrev on the index line, same as
        // `git diff` — resolved once here rather than hardcoded.
        abbrev: opts
            .index_abbrev
            .unwrap_or_else(|| crate::abbrev::configured_abbrev(repo, hash_kind.len_in_hex())),
        // This renderer only produces patches, so the raw width never applies.
        raw_abbrev: crate::abbrev::configured_abbrev(repo, hash_kind.len_in_hex()),
        full_index: opts.full_index,
        // `--binary`: `setup_revisions()` reaches the same `diff_opt_parse()` arm
        // (revision.c:2721) a bare `git diff` does, so a binary pair under
        // `log -p --binary` carries the `GIT binary patch` payload.
        binary: opts.binary,
        text: opts.text,
        // `-D`/`--irreversible-delete`.
        irreversible_delete: opts.irreversible_delete,
        z: false,
        src_prefix: opts.src_prefix.clone(),
        dst_prefix: opts.dst_prefix.clone(),
        indicators: opts.indicators,
        hash_kind,
    }
}

/// The diff options a history command can hand to the per-commit patch renderer.
///
/// These are the `diff_options` fields `setup_revisions()` fills from the same flags
/// `git diff` takes; everything not listed keeps `diff_setup()`'s default.
#[derive(Clone)]
pub(crate) struct PatchOpts {
    /// `-U<n>`/`--unified=<n>`: context lines.
    pub ctx: u32,
    /// `-w`/`-b`/`--ignore-space-at-eol`.
    pub ws: Whitespace,
    /// `--full-index`: the whole object name on the `index` line.
    pub full_index: bool,
    /// `-a`/`--text`: diff a binary file as text.
    pub text: bool,
    /// `-W`/`--function-context`.
    pub func_context: bool,
    /// `flags.allow_textconv`: `cmd_log_init_defaults()` (builtin/log.c) raises it for
    /// every history command, and `--no-textconv` lowers it again. With it clear no
    /// `diff.<driver>.textconv` program is run.
    pub allow_textconv: bool,
    /// `flags.allow_external`: unlike `allow_textconv` the history commands leave this
    /// down, so `GIT_EXTERNAL_DIFF`, `diff.external` and a driver's
    /// `diff.<name>.command` are inert until `--ext-diff` raises it.
    pub allow_external: bool,
    /// `o->diff_path_counter`, which counts external programs across every commit shown.
    pub ext_path_counter: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// `flags.exit_with_status` (`--exit-code`).
    pub exit_with_status: bool,
    /// The patches that raised `o->found_changes`, by commit and parent: a patch may be rendered
    /// ahead of its record, and the flag belongs to the record. Filled under `exit_with_status`.
    pub reported: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<(ObjectId, Option<ObjectId>)>>>,
    /// The gitlink pairs never queued: `diff.ignoreSubmodules`, `--ignore-submodules` and each
    /// submodule's `ignore`. `None` queues them all.
    pub submodules: Option<std::sync::Arc<SubmoduleIgnore>>,
    /// `--no-prefix`/`--src-prefix=`/`--dst-prefix=`.
    pub src_prefix: Vec<u8>,
    pub dst_prefix: Vec<u8>,
    /// `--no-renames`/`--renames`/`-M[<n>]`. `None` leaves `diff.renames` — and the
    /// porcelain default of on — in charge.
    pub renames: Option<u8>,
    /// `-M<n>`'s similarity threshold in `MAX_SCORE` units; `0` is git's own 50%.
    pub rename_score: u32,
    /// `-C`/`--find-copies`: pair a new file with an unchanged one it was copied
    /// from. A second `-C` (`--find-copies-harder`) widens the candidate set.
    pub find_copies_harder: bool,
    /// `-B[<n>][/<m>]`: `diffcore_break()`'s packed score, `-1` when off.
    pub break_opt: i64,
    /// `--rename-empty` / `--no-rename-empty` (`o->flags.rename_empty`,
    /// `diff_setup()`'s default 1). With it off, `record_if_better()`
    /// (diffcore-rename.c) refuses a pair whose surviving side is an empty blob, so
    /// an empty file that moved reports as a deletion plus an addition rather than
    /// an `R100`.
    pub rename_empty: bool,
    /// `-l<n>`: `options->rename_limit` (diff.c:6167), `-1` until given; a
    /// negative value leaves `diff.renameLimit` in charge (diff.c:5317-5318).
    pub rename_limit: i64,
    /// The `index` line's abbreviation, when it must differ from `core.abbrev`:
    /// `--no-abbrev` zeroes `revs->abbrev`, which the raw format reads as "print the
    /// whole id" while the `index` line falls back to the configured default.
    pub index_abbrev: Option<usize>,
    /// `--minimal`/`--patience`/`--histogram`/`--diff-algorithm=<v>`, and the
    /// `diff.algorithm` config default behind them (`git_diff_ui_config()`,
    /// diff.c:78). `None` leaves the `xdl_diff()` default (Myers) in charge.
    pub algorithm: Option<gix::diff::blob::Algorithm>,
    /// `--indent-heuristic`/`--no-indent-heuristic` (`XDF_INDENT_HEURISTIC`): run the
    /// slider post-processing pass. On by default since git 2.14, so this starts
    /// `true` and only `--no-indent-heuristic` clears it.
    pub indent_heuristic: bool,
    /// `--binary`: emit a `GIT binary patch` payload for a binary pair and widen that
    /// pair's `index` line to full object names.
    pub binary: bool,
    /// `-D`/`--irreversible-delete`: a deletion loses its `---`/`+++` pair and hunks.
    pub irreversible_delete: bool,
    /// `--ignore-blank-lines` (`XDF_IGNORE_BLANK_LINES`).
    pub blank_lines: bool,
    /// `-I<re>` / `--ignore-matching-lines=<re>` (`xpp.ignore_regex`): a change whose
    /// every line matches one of these is marked ignorable by
    /// `xdl_mark_ignorable_regex()` and drops out of the hunk set.
    pub ignore_lines: Vec<super::diff_pickaxe::Needle>,
    /// `--inter-hunk-context=<n>` (`xecfg.interhunkctxlen`): the gap two changes may
    /// span and still share one hunk.
    pub inter_hunk_ctx: usize,
    /// `--submodule[=<format>]` (`o->submodule_format`). `Short` is git's default and
    /// renders a gitlink pair as the synthetic `Subproject commit <oid>` blob; the
    /// other two take `builtin_diff()`'s submodule branches (diff.c:3870).
    pub submodule_format: SubmoduleFormat,
    /// `o->output_indicators[]` — see [`Render::indicators`].
    pub indicators: (u8, u8, u8),
    /// `--diff-filter=<letters>` (`o->filter`): the status letters a pair must
    /// carry to survive `diffcore_apply_filter()`. `None` keeps every pair.
    pub diff_filter: Option<Vec<u8>>,
    /// `--relative[=<path>]` (`o->flags.relative_name` plus `o->prefix`): the
    /// repository-relative prefix, with a trailing slash, that narrows the change
    /// list and is then stripped from every reported name. `None` is
    /// `--no-relative`, git's default.
    pub relative: Option<String>,
    /// `o->ws_error_highlight` (`--ws-error-highlight=<kind>` and
    /// `diff.wsErrorHighlight`), read by `emit_line_ws_markup()` (diff.c:1374).
    pub ws_error_highlight: u32,
    /// `o->color_moved` / `o->word_diff` / `o->word_regex`: the two families that
    /// re-emit the assembled patch rather than change how it is generated.
    pub extra: diff_color::ExtraPaint,
    /// The palette the re-emit pass paints with. `git log`/`git show` leave the
    /// patch body uncolored unless `--color-words`/`--word-diff=color` forced
    /// `use_color = GIT_COLOR_ALWAYS` (`diff_opt_word_diff()`), so this is the
    /// disabled table for an ordinary run.
    pub colors: diff_color::DiffColors,
    /// `o->orderfile` (`-O<file>` / `diff.orderFile`), already read by
    /// `prepare_order()`: the patterns `diffcore_order()` sorts each commit's queue
    /// by. `None` leaves the queue in path order.
    pub order: Option<std::sync::Arc<Vec<Vec<u8>>>>,
    /// `diff_line_prefix(o)` (`--line-prefix=<s>`), placed by the shared painter
    /// (see [`diff_color::PaintOptions::line_prefix`]) so the word diff's records
    /// carry it only where git writes it. A submodule line gets it like any
    /// `emit_line()` output; an external driver's stdout never does, since the
    /// child writes to git's own descriptor. A caller that sets it must leave the
    /// returned patch out of its own prefixing pass. Empty prefixes nothing.
    pub line_prefix: Vec<u8>,
    /// `-R` (`flags.reverse_diff`): swap the two sides of every pair, and with
    /// them the `a/`/`b/` prefixes. Read by the history verbs' own queue builder.
    pub reverse: bool,
}

impl Default for PatchOpts {
    fn default() -> Self {
        PatchOpts {
            ctx: 3,
            ws: Whitespace::Keep,
            full_index: false,
            text: false,
            func_context: false,
            allow_textconv: true,
            allow_external: false,
            ext_path_counter: Default::default(),
            exit_with_status: false,
            reported: Default::default(),
            submodules: None,
            src_prefix: b"a/".to_vec(),
            dst_prefix: b"b/".to_vec(),
            renames: None,
            rename_score: 0,
            find_copies_harder: false,
            break_opt: -1,
            rename_empty: true,
            rename_limit: -1,
            index_abbrev: None,
            algorithm: None,
            // `XDF_INDENT_HEURISTIC` is git's default (diff.c `diff_setup()`).
            indent_heuristic: true,
            binary: false,
            irreversible_delete: false,
            blank_lines: false,
            ignore_lines: Vec::new(),
            inter_hunk_ctx: 0,
            submodule_format: SubmoduleFormat::Short,
            indicators: (b'+', b'-', b' '),
            diff_filter: None,
            relative: None,
            // `diff_setup()` (diff.c:5150): `WSEH_NEW`.
            ws_error_highlight: diff_color::WSEH_NEW,
            extra: diff_color::ExtraPaint::default(),
            colors: diff_color::DiffColors::disabled(),
            order: None,
            line_prefix: Vec::new(),
            reverse: false,
        }
    }
}

impl PatchOpts {
    /// `-R` reaches a merge's combined path set only through
    /// `find_paths_generic()` (combine-diff.c:1378-1420), whose
    /// `diff_tree_oid(parent_i, result)` queues pairs `diff_change()` and
    /// `diff_addremove()` have swapped (diff.c:7605-7607, 7647-7652) before
    /// `intersect_paths()` records them. The all-trees-at-once
    /// `find_paths_multitree()` reports the trees as they are, so `-R` leaves
    /// the combined diff alone there. The generic scan runs when
    /// `need_generic_pathscan` holds (combine-diff.c:1542-1548):
    ///
    /// ```c
    /// need_generic_pathscan = opt->skip_stat_unmatch ||
    ///         opt->flags.follow_renames ||
    ///         opt->break_opt != -1 ||
    ///         opt->detect_rename ||
    ///         (opt->pickaxe_opts &
    ///          (DIFF_PICKAXE_KINDS_MASK & ~DIFF_PICKAXE_KIND_OBJFIND)) ||
    ///         opt->filter;
    /// ```
    ///
    /// `log` and `show` never raise `skip_stat_unmatch`, and `detect_rename` is
    /// `diff.renames` (porcelain default on) unless `-M`/`-C`/`--no-renames` said
    /// otherwise, with `--find-copies-harder` forcing copies (diff.c:5267-5268).
    /// `generic_filter` is the `-S`/`-G`/`--follow` part, which these options do
    /// not carry. `None` is the all-trees-at-once `find_paths_multitree()`.
    pub(crate) fn generic_scan(&self, repo: &gix::Repository, generic_filter: bool) -> Option<GenericScan> {
        let cfg = repo.config_snapshot();
        let mut detect_rename = self.renames.unwrap_or_else(|| {
            diffcore_rename::config_rename(cfg.string("diff.renames").as_deref().map(|v| v.as_bstr()))
        });
        if self.find_copies_harder {
            detect_rename = diffcore_rename::DETECT_COPY;
        }
        let need_generic_pathscan =
            generic_filter || detect_rename != 0 || self.break_opt != -1 || self.diff_filter.is_some();
        need_generic_pathscan.then(|| GenericScan {
            reverse: self.reverse,
            rename: diffcore_rename::Options {
                detect_rename,
                rename_score: self.rename_score,
                // `-l<n>`, else `diff.renameLimit` (diff.c:5317-5318).
                rename_limit: match self.rename_limit < 0 {
                    true => cfg.integer("diff.renameLimit").unwrap_or(diffcore_rename::DEFAULT_RENAME_LIMIT),
                    false => self.rename_limit,
                },
                find_copies_harder: self.find_copies_harder,
                rename_empty: self.rename_empty,
                break_opt: self.break_opt,
                hash_kind: repo.object_hash(),
            },
            filter: self.diff_filter.clone(),
            keep: None,
            pickaxe: None,
        })
    }
}

/// The `a/` and `b/` a history command starts from before its own options are
/// read: `diff_setup()`'s prefix decision (diff.c:5149-5153) over the values
/// `git_diff_ui_config()` loaded, which `git log`, `git show` and
/// `git format-patch` all read.
///
/// ```c
/// if (diff_no_prefix) {
///         diff_set_noprefix(options);
/// } else if (!diff_mnemonic_prefix) {
///         diff_set_default_prefix(options);
/// }
/// ```
///
/// With `diff.mnemonicPrefix` on, neither slot is assigned and the `a/`/`b/`
/// fallback stands, so `diff.srcPrefix` is ignored. `honor_noprefix` is false
/// for `format-patch`, whose `git_format_config()` swallows `diff.noprefix`
/// before the diff layer sees it (it has `format.noprefix` instead).
pub(crate) fn ui_config_prefixes(
    snap: &gix::config::Snapshot<'_>,
    honor_noprefix: bool,
) -> (Vec<u8>, Vec<u8>) {
    if honor_noprefix && snap.boolean("diff.noPrefix") == Some(true) {
        return (Vec::new(), Vec::new());
    }
    if snap.boolean("diff.mnemonicPrefix") == Some(true) {
        return (b"a/".to_vec(), b"b/".to_vec());
    }
    let slot = |key: &str, default: &[u8]| {
        snap.string(key).map_or_else(|| default.to_vec(), |p| p.to_vec())
    };
    (slot("diff.srcPrefix", b"a/"), slot("diff.dstPrefix", b"b/"))
}

/// [`commit_patches`] on the calling thread, asking `checks` for every pair: the
/// form a command that renders its commits one call at a time (`show`) uses to keep
/// one stack per attribute check across all of them.
pub(crate) fn commit_patches_with(
    repo: &gix::Repository,
    checks: &mut AttrChecks<'_>,
    jobs: &[(ObjectId, Option<ObjectId>)],
    opts: &PatchOpts,
    paths: &[String],
    follow: bool,
) -> Result<Vec<Vec<u8>>> {
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;
    let r = patch_render(repo, opts);
    let mut specs = match paths.is_empty() {
        true => None,
        false => Some(super::log::PathspecMatcher::new(repo, paths)?),
    };
    jobs.iter()
        .map(|(id, parent)| {
            commit_patch_with(repo, &mut cache, checks, &r, *id, *parent, opts, specs.as_mut(), follow, None)
        })
        .collect()
}

/// The patch bodies for a batch of commits, one per job, in the caller's order.
///
/// Every entry is an independent tree-to-tree diff over immutable objects, so the
/// batch is embarrassingly parallel — and git renders `log -p` on a single core
/// no matter how many are idle, because its diff machinery has no threading at
/// all. Workers pull from a shared cursor rather than taking a fixed slice, since
/// one commit that rewrites a large file costs more than a hundred that touch a
/// line each; a static split would leave every worker but that one idle.
///
/// Neither `gix::Repository` nor the blob platform is `Sync`, so a worker owns a
/// clone of each. The clone shares the underlying object store, so it costs a
/// handle rather than a re-open.
pub(crate) fn commit_patches(
    repo: &gix::Repository,
    jobs: &[(ObjectId, Option<ObjectId>)],
    opts: &PatchOpts,
    paths: &[String],
    follow: bool,
) -> Result<Vec<Vec<u8>>> {
    // Four commits per worker: below that the handle clones cost more than the
    // split saves, and a short `log -p -n 3` should not spawn anything.
    let workers = crate::threads::count(jobs.len(), 4);
    // The pathspec set is parsed once per worker, never per commit.
    let matcher = |repo: &gix::Repository| -> Result<Option<super::log::PathspecMatcher>> {
        if paths.is_empty() {
            return Ok(None);
        }
        Ok(Some(super::log::PathspecMatcher::new(repo, paths)?))
    };

    if workers <= 1 {
        return commit_patches_with(repo, &mut AttrChecks::new(repo), jobs, opts, paths, follow);
    }

    let cursor = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, (Vec<u8>, Vec<crate::unpack_sparse::Lookup>))> = Vec::with_capacity(jobs.len());
    let mut failure: Option<anyhow::Error> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let proto = repo.clone();
            let cursor = &cursor;
            let matcher = &matcher;
            handles.push(scope.spawn(move || -> Result<Vec<(usize, (Vec<u8>, Vec<crate::unpack_sparse::Lookup>))>> {
                let repo = proto;
                let mut cache = repo.diff_resource_cache_for_tree_diff()?;
                let r = patch_render(&repo, opts);
                let mut specs = matcher(&repo)?;
                let mut checks = AttrChecks::new(&repo);
                let mut mine = Vec::new();
                loop {
                    let i = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((id, parent)) = jobs.get(i) else { break };
                    let (patch, lookups) = crate::unpack_sparse::record_lookups(|| {
                        commit_patch_with(&repo, &mut cache, &mut checks, &r, *id, *parent, opts, specs.as_mut(), follow, None)
                    });
                    mine.push((i, (patch?, lookups)));
                }
                Ok(mine)
            }));
        }
        for h in handles {
            match h.join() {
                Ok(Ok(mine)) => done.extend(mine),
                Ok(Err(e)) => {
                    failure.get_or_insert(e);
                }
                // A panicked worker is a bug in the diff pipeline, not a user
                // error; surface it as one rather than silently dropping patches.
                Err(_) => {
                    failure.get_or_insert_with(|| anyhow::anyhow!("diff worker panicked"));
                }
            }
        }
    });
    if let Some(e) = failure {
        return Err(e);
    }

    let mut out: Vec<Vec<u8>> = vec![Vec::new(); jobs.len()];
    done.sort_unstable_by_key(|(i, _)| *i);
    for (i, (patch, lookups)) in done {
        crate::unpack_sparse::replay_lookups(repo, lookups);
        out[i] = patch;
    }
    Ok(out)
}

/// One commit's patch computed ahead of its record: what git would have printed to stderr while it
/// read the commit's objects, and the patch, or how `log_tree_diff()` ended for it.
pub(crate) struct Ahead {
    /// The attribute lookups the patch made, whose `.gitattributes` reads report when the record is
    /// due.
    pub(crate) lookups: Vec<crate::unpack_sparse::Lookup>,
    pub(crate) errors: Vec<String>,
    pub(crate) patch: Result<Vec<u8>>,
    /// What the commit's `diffcore_rename()` left for `diff_warn_rename_limit()`.
    pub(crate) rename_warn: diffcore_rename::Warnings,
}

impl Ahead {
    /// Work `f` that runs ahead of git's order, its `die()` and `error()` lines held for the record.
    pub(crate) fn run(f: impl FnOnce() -> Result<Vec<u8>>) -> Ahead {
        let ((patch, errors), lookups) = crate::unpack_sparse::record_lookups(|| {
            gix::odb::store::capture_errors(|| gix::odb::store::defer_die(f))
        });
        Ahead {
            lookups,
            errors,
            patch: patch.unwrap_or_else(|message| Err(crate::fatal::die(message))),
            rename_warn: Default::default(),
        }
    }

    /// The slot of a commit with no patch to compute.
    pub(crate) fn empty() -> Ahead {
        Ahead { lookups: Vec::new(), errors: Vec::new(), patch: Ok(Vec::new()), rename_warn: Default::default() }
    }
}

/// [`commit_patches`] for commits whose records have not been written yet. git reads a commit's
/// trees and blobs only once `log_tree_commit()` reaches it, so a read that dies leaves every
/// earlier record printed and nothing after it (log-tree.c:1176-1222). Each job's `die()` and
/// `error()` lines are therefore held in its [`Ahead`], for the caller to raise when the record is
/// due; and once a job has failed, nothing after it is computed, since git never gets there.
pub(crate) fn commit_patches_ahead(
    repo: &gix::Repository,
    jobs: &[(ObjectId, Option<ObjectId>)],
    opts: &PatchOpts,
    paths: &[String],
) -> Result<Vec<Ahead>> {
    let workers = crate::threads::count(jobs.len(), 4).max(1);
    let cursor = std::sync::atomic::AtomicUsize::new(0);
    // The first job that failed: the record git dies at.
    let failed_at = std::sync::atomic::AtomicUsize::new(usize::MAX);
    let mut done: Vec<(usize, Ahead)> = Vec::with_capacity(jobs.len());
    let mut failure: Option<anyhow::Error> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let proto = repo.clone();
            let (cursor, failed_at) = (&cursor, &failed_at);
            handles.push(scope.spawn(move || -> Result<Vec<(usize, Ahead)>> {
                use std::sync::atomic::Ordering::Relaxed;
                let repo = proto;
                let mut cache = repo.diff_resource_cache_for_tree_diff()?;
                let r = patch_render(&repo, opts);
                let mut specs = match paths.is_empty() {
                    true => None,
                    false => Some(super::log::PathspecMatcher::new(&repo, paths)?),
                };
                let mut checks = AttrChecks::new(&repo);
                let mut mine = Vec::new();
                loop {
                    let i = cursor.fetch_add(1, Relaxed);
                    let Some((id, parent)) = jobs.get(i) else { break };
                    if i > failed_at.load(Relaxed) {
                        break;
                    }
                    let mut warn = diffcore_rename::Warnings::default();
                    let mut ahead = Ahead::run(|| {
                        let warn = Some(&mut warn);
                        commit_patch_with(&repo, &mut cache, &mut checks, &r, *id, *parent, opts, specs.as_mut(), false, warn)
                    });
                    ahead.rename_warn = warn;
                    if ahead.patch.is_err() {
                        failed_at.fetch_min(i, Relaxed);
                    }
                    mine.push((i, ahead));
                }
                Ok(mine)
            }));
        }
        for h in handles {
            match h.join() {
                Ok(Ok(mine)) => done.extend(mine),
                Ok(Err(e)) => {
                    failure.get_or_insert(e);
                }
                Err(_) => {
                    failure.get_or_insert_with(|| anyhow::anyhow!("diff worker panicked"));
                }
            }
        }
    });
    if let Some(e) = failure {
        return Err(e);
    }
    let mut out: Vec<Ahead> = (0..jobs.len()).map(|_| Ahead::empty()).collect();
    for (i, ahead) in done {
        out[i] = ahead;
    }
    Ok(out)
}

/// The file pairs one commit's diff resolves to: the tree-to-tree change list with
/// the pathspec limit and `diffcore_rename()` already applied. Shared by the patch
/// renderer and by `--dirstat`, which needs the same queue but different per-pair
/// work.
fn commit_deltas(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    drivers: &mut DriverCache<'_>,
    commit_id: ObjectId,
    parent: Option<ObjectId>,
    opts: &PatchOpts,
    specs: Option<&mut super::log::PathspecMatcher>,
    // `--follow`: the limit names the file *at this commit*, and the rename that
    // brought it there is the very thing to show — so the tree diff is taken whole,
    // rename detection runs on it, and only then is the pair whose destination
    // matches kept. Limiting the tree diff first would hide the deletion side and
    // leave the rename rendered as an addition.
    follow: bool,
    // Whether `--relative`'s prefix is stripped from the reported names as well as
    // used to narrow the queue. See the block at the end of this function.
    strip: bool,
    // Where `diffcore_rename()`'s `needed_rename_limit` and `degraded_cc_to_c` go, for
    // the caller's `diff_warn_rename_limit()` (diff.c:7524-7528).
    warn: Option<&mut diffcore_rename::Warnings>,
) -> Result<Vec<Delta>> {
    // `diff_tree_oid()`'s two trees, read as `fill_tree_descriptor()` reads them (tree-walk.c:85-99).
    let new_tree = super::log::diff_tree_side(repo, commit_id)?;
    let old_tree = match parent {
        // A commit id in every caller but one: `--diff-merges=remerge` hands the
        // re-merged *tree* here, which is what `diff_tree_oid()` is given in
        // `do_remerge_diff()` (log-tree.c:1076). Peeling accepts both and is the same
        // step for a commit.
        Some(pid) => Some(super::log::diff_tree_side(repo, pid)?),
        None => None,
    };
    // `-R` swaps every pair as the queue is built (`diff_change()`,
    // `diff_addremove()`), which is the queue of the swapped trees.
    let (old_tree, new_tree) = match opts.reverse {
        false => (old_tree, Some(new_tree)),
        true => (Some(new_tree), old_tree),
    };

    let changes = repo.diff_tree_to_tree(
        old_tree.as_ref(),
        new_tree.as_ref(),
        Some(gix::diff::Options::default()),
    )?;
    let mut deltas: Vec<Delta> = Vec::new();
    for change in changes {
        collect_tree_change(change, &mut deltas)?;
    }
    if opts.submodules.is_some() {
        let mut kept = Vec::with_capacity(deltas.len());
        for delta in deltas {
            if !(SubmoduleIgnore::queued_as_gitlink(&delta) && opts.drops_gitlink(repo, &delta.path)?) {
                kept.push(delta);
            }
        }
        deltas = kept;
    }
    // `diff_flush()` order: paths ascending. Tree diffs never produce unmerged
    // deltas, so the secondary key is inert here but kept for parity with `diff()`.
    // `-- <pathspec>`: git limits the patch to the paths it was asked about, the
    // same list that decided which commits are shown.
    let mut specs = specs;
    let mut follow = follow;
    if let Some(s) = specs.as_mut() {
        // `diff_tree_oid()` only reaches `try_to_follow_renames()` when
        // `diff_might_be_rename()` finds a creation in the *limited* queue
        // (tree-diff.c); otherwise the limited queue is the answer, so a followed
        // path that is modified or deleted (`-R` turns the creation into one) is
        // never paired with anything.
        if follow && !deltas.iter().any(|d| d.old.is_none() && s.matches(&d.path)) {
            follow = false;
        }
        if !follow {
            deltas.retain(|delta| s.matches(&delta.path));
        }
    }
    deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));

    // `diffcore_std()`: `git log`/`git show` are porcelains, so rename detection is on
    // unless `diff.renames` turns it off — a `git mv` commit is one `R` section, not a
    // deletion plus an addition.
    let mut ro = diffcore_rename::Options {
        detect_rename: opts.renames.unwrap_or_else(|| {
            diffcore_rename::config_rename(
                repo.config_snapshot()
                    .string("diff.renames")
                    .as_deref()
                    .map(|v| v.as_bstr()),
            )
        }),
        rename_score: opts.rename_score,
        find_copies_harder: opts.find_copies_harder,
        break_opt: opts.break_opt,
        rename_empty: opts.rename_empty,
        // `-l<n>`, else `diff.renameLimit` (diff.c:5317-5318).
        rename_limit: match opts.rename_limit < 0 {
            true => repo
                .config_snapshot()
                .integer("diff.renameLimit")
                .unwrap_or(diffcore_rename::DEFAULT_RENAME_LIMIT),
            false => opts.rename_limit,
        },
        hash_kind: repo.object_hash(),
        ..Default::default()
    };
    // `diff_setup_done()` (diff.c:5288): `--find-copies-harder` turns copy detection
    // on by itself, whatever `diff.renames` or `--no-renames` asked for.
    if ro.find_copies_harder {
        ro.detect_rename = diffcore_rename::DETECT_COPY;
        // git supplies the unmodified copy sources by having the tree walk emit
        // equal entries as pairs (tree-diff.c:519, 557). Reproduce that here; the
        // pathspec limit is re-applied because those pairs bypassed the retain above,
        // and `diffcore_rename()`'s write-back drops whichever ones stay unclaimed.
        if let Some(old) = old_tree.as_ref() {
            let before = deltas.len();
            add_unmodified_pairs(repo, Some(old.id().detach()), &[], false, &mut deltas)?;
            if !follow {
                if let Some(s) = specs.as_mut() {
                    let added: Vec<Delta> = deltas
                        .split_off(before)
                        .into_iter()
                        .filter(|d| s.matches(&d.path))
                        .collect();
                    deltas.extend(added);
                }
            }
        }
        deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));
    }
    // `-B` runs through the same pass even with no rename detection behind it.
    if ro.detect_rename != 0 || ro.break_opt != -1 {
        let w = run_diffcore_rename(repo, cache, &mut deltas, &ro, false, false)?;
        if let Some(slot) = warn {
            *slot = w;
        }
        deltas.sort_by(|a, b| a.path.cmp(&b.path).then(b.unmerged.cmp(&a.unmerged)));
    }
    // The `--follow` limit, applied once the rename it is following exists as a
    // pair: the destination is the name the file has at this commit.
    if follow {
        if let Some(specs) = specs.as_mut() {
            deltas.retain(|delta| specs.matches(&delta.path));
        }
    }

    // `diffcore_apply_filter()` (diffcore-*.c), which `diffcore_std()` runs after
    // rename detection so a pair is judged by the status it finally carries.
    if let Some(filter) = &opts.diff_filter {
        retain_diff_filter(filter, &mut deltas, |d| (status_char(d), d.score));
    }

    // `userdiff_find_by_path()` runs on `attr_path`, which `run_diff()` captures
    // *before* `strip_prefix()` (diff.c:5036-5038) — so the lookup has to happen
    // while the pairs still carry their repository-relative names.
    // git makes the lookup as it flushes each pair, which is when the caller's renderer makes its.
    crate::unpack_sparse::record_lookups(|| resolve_drivers(drivers, &mut deltas)).0?;

    // `diffcore_order()`, the last step of `diffcore_std()` (diff.c:7519-7520),
    // on the repository-relative names `--relative` has not shortened yet.
    if let Some(order) = &opts.order {
        super::diff_files::order_queue(order, &mut deltas, |d| d.path.as_slice());
    }

    // `--relative[=<path>]` is two separate things in git. The *narrowing* is done
    // by `diff_queue()`'s prefix test (diff.c:7630, 7748) and so applies to every
    // format; the *shortening* is `strip_prefix()` (diff.c:5009), called only from
    // `run_diff`, `run_diffstat`, `run_checkdiff`, `diff_flush_raw` and
    // `flush_one_pair`. `diff_summary()` and `show_dirstat()` never call it, which is
    // why `--relative=src --summary` still prints `src/new/moved.txt` (measured
    // against stock 2.55.0) — hence `strip`.
    if let Some(prefix) = &opts.relative {
        deltas.retain(|d| d.path.starts_with(prefix.as_bytes()));
        for d in deltas.iter_mut().take(if strip { usize::MAX } else { 0 }) {
            d.path = d.path[prefix.len()..].into();
            if let Some(src) = &d.src_path {
                if src.starts_with(prefix.as_bytes()) {
                    d.src_path = Some(src[prefix.len()..].into());
                }
            }
        }
    }

    Ok(deltas)
}

/// One commit's `--dirstat` block: `show_dirstat()` (diff.c) over the same file
/// pairs `-p` would render.
///
/// The per-pair *damage* the default (content) mode weighs is
/// `diffcore_count_changes()`' byte count, which nothing else in a history command
/// computes — the stat formats carry line counts, not bytes — so this walks the
/// pairs itself with `want_dirstat` set rather than reusing the change list
/// `--stat` already cached. `--dirstat-by-file` and `--dirstat=lines` never need it
/// and are answered from the analysis' line tallies, exactly as `git diff` answers
/// them at diff.rs:2492.
pub(crate) fn commit_dirstat(
    repo: &gix::Repository,
    commit_id: ObjectId,
    parent: Option<ObjectId>,
    opts: &PatchOpts,
    specs: Option<&mut super::log::PathspecMatcher>,
    ds: &super::diff_files::DirStat,
    out: &mut Vec<u8>,
) -> Result<()> {
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;
    // `commit_deltas()` resolves a driver for every pair, but git reads an attribute only
    // for the pairs the loop below names, so the lookup itself does not raise a bad
    // `--attr-source`.
    let mut drivers = DriverCache::new(repo)?.without_attr_source_check();
    let deltas = commit_deltas(repo, &mut cache, &mut drivers, commit_id, parent, opts, specs, false, false, None)?;
    let hash_kind = repo.object_hash();
    let want_damage = !ds.by_file && !ds.by_line;
    let mut files: Vec<(BString, u64)> = Vec::with_capacity(deltas.len());
    for delta in &deltas {
        // The attribute lookup a pair makes before git counts it, which dies on a bad
        // `--attr-source`: `--dirstat=lines` runs the diffstat for every pair, the default
        // `changes` count (`diffcore_count_changes()`) only for a pair that exists on both
        // sides with different content, and `--dirstat=files` for none.
        let counts_content = !matches!(status_char(delta), b'A' | b'D') && !delta.dirstat_oid_unchanged();
        if ds.by_line || (!ds.by_file && counts_content) {
            crate::userdiff::check_attr_source(repo)?;
            crate::unpack_sparse::check_attrs(repo, crate::unpack_sparse::Check::Diff, delta.path.as_bstr());
        }
        let an = analyze(
            &mut cache,
            &repo.objects,
            delta,
            opts.ctx,
            opts.ws,
            opts.indent_heuristic,
            hash_kind,
            None,
            // The hunks themselves are never emitted here, but the line tallies
            // `--dirstat=lines` weighs come from the same pass.
            false,
            opts.algorithm,
            None,
            want_damage,
            false,
            opts.func_context,
            &IgnoreOpts {
                text: opts.text,
                blank_lines: opts.blank_lines,
                lines: opts.ignore_lines.clone(),
                inter_hunk_ctx: opts.inter_hunk_ctx,
                irreversible_delete: opts.irreversible_delete,
                loaded: false,
            },
        )?;
        let damage = if !ds.by_line && delta.dirstat_oid_unchanged() {
            // `show_dirstat()` (diff.c:3390-3399): an oid-identical pair is charged
            // zero damage before the `dirstat_by_file` branch is reached.
            0
        } else if ds.by_file {
            1
        } else if ds.by_line {
            // For a binary pair `added`/`deleted` are the two sizes, which
            // `show_dirstat_by_line()` charges in 64-byte units.
            let lines = u64::from(an.added) + u64::from(an.deleted);
            if an.binary {
                lines.div_ceil(64)
            } else {
                lines
            }
        } else if an.damage == 0 {
            // `show_dirstat()` charges a pair that changed at all a single unit, so
            // a mode-only change still shows up.
            1
        } else {
            an.damage
        };
        files.push((delta.path.clone(), damage));
    }
    super::diff_files::render_dirstat(out, files, ds);
    Ok(())
}

/// One commit's patch, reusing a caller-owned blob platform and render settings.
fn commit_patch_with(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    checks: &mut AttrChecks<'_>,
    r: &Render,
    commit_id: ObjectId,
    parent: Option<ObjectId>,
    opts: &PatchOpts,
    specs: Option<&mut super::log::PathspecMatcher>,
    // `--follow`: the limit names the file *at this commit*, and the rename that
    // brought it there is the very thing to show — so the tree diff is taken whole,
    // rename detection runs on it, and only then is the pair whose destination
    // matches kept. Limiting the tree diff first would hide the deletion side and
    // leave the rename rendered as an addition.
    follow: bool,
    warn: Option<&mut diffcore_rename::Warnings>,
) -> Result<Vec<u8>> {
    let drivers = checks.drivers()?;
    let mut deltas = commit_deltas(repo, cache, drivers, commit_id, parent, opts, specs, follow, true, warn)?;
    let lookups = crate::unpack_sparse::HeldLookups::new(repo);
    // `fill_textconv()` lives in `builtin_diff()`, so only the patch renderer starts
    // a converter — `commit_dirstat()` shares `commit_deltas` and must not. A
    // tree-to-tree diff has no worktree side, so no filespec is ever read by path.
    if opts.allow_textconv {
        apply_textconv(repo, drivers, &mut deltas, None)?;
    }
    let deltas = deltas;
    let hash_kind = repo.object_hash();
    // `external_diff()` plus the per-path `diff.<name>.command` override, both inert
    // until `--ext-diff` raises `flags.allow_external`.
    let (ext_program, ext_drivers) = commit_ext_setup(repo, opts, &deltas)?;
    let ext = ext_drivers.as_ref().map(|d| ext_context(d, ext_program.clone()));
    // `o->found_changes`, as this patch leaves it.
    let mut found_changes = false;
    if let Some(ctx) = &ext {
        ctx.counter.set(opts.ext_path_counter.load(std::sync::atomic::Ordering::Relaxed));
    }
    let ext_naming = super::diff_pairs::IndexNaming {
        base_abbrev: r.abbrev,
        full_index: r.full_index,
        abbrev_explicit: None,
    };
    let null_id = hash_kind.null();
    let mut out: Vec<u8> = Vec::new();
    // The patch is assembled uncolored and re-emitted through the same
    // `fn_out_consume()` chain `git diff` uses, so `--word-diff`, `--color-moved`
    // and `--ws-error-highlight` behave identically in a history command.
    let ws_rule = diff_color::whitespace_rule_cfg(repo);
    let paint_opts = diff_color::PaintOptions {
        ws_error_highlight: opts.ws_error_highlight,
        indicators: opts.indicators,
        line_prefix: opts.line_prefix.clone(),
        ..Default::default()
    };
    let mut plain: Vec<u8> = Vec::new();
    let mut files: Vec<diff_color::FilePaint> = Vec::new();
    // As above: one compiled regex per distinct driver pattern, for the whole commit.
    let mut word_res: std::collections::HashMap<String, std::sync::Arc<diff_color::WordRegex>> =
        std::collections::HashMap::new();
    let want_driver_words = opts.extra.wants_driver_word_regex();
    for queued in &deltas {
        // `run_diff()` (diff.c:5021-5040) renders a type change as a deletion followed by
        // a creation, unless a configured program takes the pair whole; every other pair
        // is one section.
        let halves = ext_program.is_none().then(|| split_type_change(queued)).flatten();
        let steps: Vec<&Delta> = match &halves {
            Some((del, add)) => vec![del, add],
            None => vec![queued],
        };
        for delta in steps {
            // `run_diff_cmd()` (diff.c:4969) runs the driver and returns, upstream of
            // every `builtin_diff()` branch below. Its stdout is spliced in verbatim:
            // git hands the child its own output descriptor, so those bytes are never
            // re-coloured.
            let pgm = match (&ext, delta.unmerged) {
                (Some(ctx), false) => external_for_pair(delta, ctx.env.as_ref()),
                _ => None,
            };
            if let (Some(ctx), Some(pgm)) = (ext.as_ref(), pgm) {
                out.extend_from_slice(&diff_color::colorize_patch_ex(
                    &plain,
                    &opts.colors,
                    &paint_opts,
                    &files,
                    diff_color::FilePaint::new(ws_rule),
                    &opts.extra,
                ));
                plain.clear();
                files.clear();
                // A tree diff reads no side from a worktree, so the queue's own ids
                // are already `diff_fill_oid_info()`'s answer.
                let old_id = delta.old.map_or(null_id, |(id, _)| id);
                let new_id = match delta.new {
                    NewSide::Blob(id, _) => id,
                    _ => null_id,
                };
                let run = super::diff_pairs::run_external_diff(
                    &pgm,
                    repo,
                    ctx,
                    &ext_pair(delta, old_id, new_id, null_id),
                    &ext_naming,
                    deltas.len(),
                    true,
                )
                .map_err(crate::fatal::die)?;
                opts.ext_path_counter.store(ctx.counter.get(), std::sync::atomic::Ordering::Relaxed);
                found_changes |= run.found_changes;
                out.extend_from_slice(&run.stdout);
                if let Some(msg) = run.died {
                    // Everything the child printed before failing has already gone
                    // out in git; this buffer is the caller's, so it travels with the
                    // error rather than being dropped.
                    return Err(died_in_flush(crate::fatal::die(msg), out));
                }
                continue;
            }
            // `builtin_diff()`'s submodule branches (diff.c:3870) sit downstream of
            // `run_diff()`'s type-change split, so each half is tested on its own —
            // the same placement `git diff` uses at line 2424 above. Under the default
            // `short` format a gitlink pair falls through to `render_patch`, which
            // diffs the synthetic `Subproject commit <oid>` blobs.
            //
            // These bytes are emitted already painted, from the same palette the rest
            // of the patch is re-emitted with. Measured against stock 2.55.0,
            // `git log -p --color=always` paints the patch body exactly as `git diff`
            // does — `log_tree_commit()` hands the diff machinery the run's
            // `o->use_color` — so `opts.colors` is what applies, not a disabled table.
            if opts.submodule_format != SubmoduleFormat::Short
                && !delta.unmerged
                && delta.is_submodule_pair()
            {
                // A submodule line is written already painted, so the patch built so
                // far has to be flushed through the colorizer first to keep the
                // order — the same drain `diff()` performs at diff.rs:2489.
                out.extend_from_slice(&diff_color::colorize_patch_ex(
                    &plain,
                    &opts.colors,
                    &paint_opts,
                    &files,
                    diff_color::FilePaint::new(ws_rule),
                    &opts.extra,
                ));
                plain.clear();
                files.clear();
                let at = out.len();
                render_submodule(
                    &mut out,
                    repo,
                    delta,
                    opts.submodule_format,
                    crate::abbrev::configured_abbrev(repo, hash_kind.len_in_hex()),
                    &opts.colors,
                    r,
                );
                // `show_submodule_diff_summary()` and friends write through
                // `diff_emit_submodule_*()`, i.e. `emit_diff_symbol()`, so each
                // line opens with `diff_line_prefix()` like the patch around it.
                let lines = out.split_off(at);
                out.extend_from_slice(&apply_line_prefix(lines, &opts.line_prefix));
                found_changes = true;
                continue;
            }
            // A worktree side never arises for a tree diff, so `workdir` is `None`. The pair is
            // read inside `diff_flush()`, so a read that dies here dies with the header and the
            // pairs before this one already written (diff.c:6980-6990, :4596-4598).
            let an = gix::odb::store::catch_die(|| checks.refused_threshold(delta, opts, r).and_then(|()| analyze(
                cache,
                &repo.objects,
                delta,
                opts.ctx,
                opts.ws,
                opts.indent_heuristic,
                hash_kind,
                None,
                true,
                opts.algorithm,
                None,
                false,
                r.binary,
                opts.func_context,
                &IgnoreOpts {
                    text: opts.text,
                    blank_lines: opts.blank_lines,
                    lines: opts.ignore_lines.clone(),
                    inter_hunk_ctx: opts.inter_hunk_ctx,
                    irreversible_delete: opts.irreversible_delete,
                    loaded: r.binary,
                },
            )))
            .unwrap_or_else(|message| Err(crate::fatal::die(message)));
            let an = match an {
                Ok(an) => an,
                Err(e) => {
                    // Under `--color-moved` the pairs are held in `o->emitted_symbols` until
                    // the last one is done (diff.c:7088-7120), so nothing of the patch is out.
                    let held = opts.colors.enabled()
                        && opts.extra.color_moved.is_some_and(|m| m != diff_color::ColorMoved::No);
                    if !held {
                        out.extend_from_slice(&diff_color::colorize_patch_ex(
                            &plain,
                            &opts.colors,
                            &paint_opts,
                            &files,
                            diff_color::FilePaint::new(ws_rule),
                            &opts.extra,
                        ));
                    } else {
                        out.clear();
                    }
                    return Err(died_in_flush(e, out));
                }
            };
            let rule = text_arm_ws_rule(checks.ws_rules(), delta, &an, r);
            let before = plain.len();
            render_patch(&mut plain, repo, delta, &an, r)?;
            let file_ws_rule = match rule {
                Ok(rule) => rule.unwrap_or(ws_rule),
                Err(msg) => {
                    // The `die()` leaves the pairs before this one out, and of this one
                    // only its header; a held `--color-moved` patch is not out at all.
                    let kept = header_before_ws_rule(delta, &plain[before..]);
                    plain.truncate(before + kept);
                    if kept != 0 {
                        files.push(diff_color::FilePaint::new(ws_rule));
                    }
                    let held = opts.colors.enabled()
                        && opts.extra.color_moved.is_some_and(|m| m != diff_color::ColorMoved::No);
                    if !held {
                        out.extend_from_slice(&diff_color::colorize_patch_ex(
                            &plain,
                            &opts.colors,
                            &paint_opts,
                            &files,
                            diff_color::FilePaint::new(ws_rule),
                            &opts.extra,
                        ));
                    } else {
                        out.clear();
                    }
                    return Err(died_in_flush(crate::fatal::die(msg), out));
                }
            };
            if plain.len() != before {
                found_changes = true;
                files.push(diff_color::FilePaint {
                    ws_rule: file_ws_rule,
                    blank_at_eof: an.blank_at_eof,
                    word_regex: driver_word_regex(
                        &mut word_res,
                        delta.drivers.one.as_deref(),
                        delta.drivers.two.as_deref(),
                        want_driver_words,
                    )
                    .map_err(crate::fatal::die)?,
                });
            }
        }
    }
    // `diff_flush_patch_all_file_pairs()`: the whole commit's patch is decomposed
    // and re-emitted in one pass, which is what lets `--color-moved` see a block
    // that moved between two files of the same commit.
    out.extend_from_slice(&diff_color::colorize_patch_ex(
        &plain,
        &opts.colors,
        &paint_opts,
        &files,
        diff_color::FilePaint::new(ws_rule),
        &opts.extra,
    ));
    lookups.replace(|held| {
        let pairs: Vec<_> = deltas.iter().filter_map(Delta::flush_pair).collect();
        super::filespec::flush_lookups(repo, false, &pairs, &[super::filespec::Pass::Patch], &held)
    });
    if found_changes && opts.exit_with_status {
        if let Ok(mut set) = opts.reported.lock() {
            set.insert((commit_id, parent));
        }
    }
    Ok(out)
}

/// The external program configured for a history command's patch, and, when a pair of `deltas` may
/// reach one, the attribute lookups its temporary files need.
fn commit_ext_setup<'repo>(
    repo: &'repo gix::Repository,
    opts: &PatchOpts,
    deltas: &[Delta],
) -> Result<(Option<super::diff_pairs::ExternalDiff>, Option<std::cell::RefCell<super::cat_file::Textconv<'repo>>>)> {
    if !opts.allow_external {
        return Ok((None, None));
    }
    let program = external_diff_program(repo)?;
    let wanted = program.is_some()
        || deltas.iter().any(|d| d.drivers.one.as_ref().is_some_and(|x| x.settings.external.is_some()));
    let drivers = match wanted {
        true => Some(std::cell::RefCell::new(super::cat_file::Textconv::new(repo)?)),
        false => None,
    };
    Ok((program, drivers))
}

/// What [`commit_pairs_reported`] found before a program died, if one did.
pub(crate) struct Reported {
    /// The repository-relative names of the pairs that report a change.
    pub(crate) paths: std::collections::HashSet<Vec<u8>>,
    pub(crate) died: Option<anyhow::Error>,
}

/// `diff_flush_patch_quietly()` (diff.c:6545-6558) over one commit's queue, which is how the raw,
/// name and check formats choose their pairs and how `-s` learns its exit status under
/// `diff_from_contents` (diff.c:7180-7197, 7243-7253). A pair an external program renders is the
/// program's to judge; `reports` answers for the others.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_pairs_reported(
    repo: &gix::Repository,
    checks: &mut AttrChecks<'_>,
    commit_id: ObjectId,
    parent: Option<ObjectId>,
    opts: &PatchOpts,
    paths: &[String],
    follow: bool,
    // `-s` stops at the first change.
    first_only: bool,
    // `o->found_changes` ahead of this pass, which stops `-s` after one pair.
    found: bool,
    reports: &dyn Fn(&[u8]) -> bool,
) -> Result<Reported> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;
    let mut specs = match paths.is_empty() {
        true => None,
        false => Some(super::log::PathspecMatcher::new(repo, paths)?),
    };
    let deltas =
        commit_deltas(repo, &mut cache, checks.drivers()?, commit_id, parent, opts, specs.as_mut(), follow, true, None)?;
    let (program, drivers) = commit_ext_setup(repo, opts, &deltas)?;
    let ext = drivers.as_ref().map(|d| ext_context(d, program.clone()));
    if let Some(ctx) = &ext {
        ctx.counter.set(opts.ext_path_counter.load(Relaxed));
    }
    let r = patch_render(repo, opts);
    let naming =
        super::diff_pairs::IndexNaming { base_abbrev: r.abbrev, full_index: r.full_index, abbrev_explicit: None };
    let null_id = repo.object_hash().null();
    let prefix = opts.relative.as_deref().unwrap_or("");
    let mut reported = Reported { paths: std::collections::HashSet::new(), died: None };
    for queued in &deltas {
        let path = [prefix.as_bytes(), queued.path.as_slice()].concat();
        let halves = program.is_none().then(|| split_type_change(queued)).flatten();
        let steps: Vec<&Delta> = match &halves {
            Some((del, add)) => vec![del, add],
            None => vec![queued],
        };
        let mut changed = false;
        for delta in steps {
            let Some((ctx, pgm)) =
                ext.as_ref().and_then(|ctx| Some((ctx, external_for_pair(delta, ctx.env.as_ref())?)))
            else {
                changed |= reports(&path);
                continue;
            };
            let old_id = delta.old.map_or(null_id, |(id, _)| id);
            let new_id = match delta.new {
                NewSide::Blob(id, _) => id,
                _ => null_id,
            };
            let pair = ext_pair(delta, old_id, new_id, null_id);
            let run = super::diff_pairs::run_external_diff(&pgm, repo, ctx, &pair, &naming, deltas.len(), false)
                .map_err(crate::fatal::die)?;
            opts.ext_path_counter.store(ctx.counter.get(), Relaxed);
            if let Some(message) = run.died {
                reported.died = Some(crate::fatal::die(message));
                return Ok(reported);
            }
            changed |= run.found_changes;
        }
        if changed {
            reported.paths.insert(path);
        }
        if first_only && (found || changed) {
            break;
        }
    }
    Ok(reported)
}

/// `git log -L` / `git show -L`'s per-commit patch: `line_log_queue_pairs()`'
/// filepairs rendered by the same pipeline as `-p`, with each file's hunks clipped
/// to the ranges tracked at this commit (`builtin_diff`'s `line_ranges`).
///
/// The patch is painted as `-p`'s is, each pair by the rule `whitespace_rule()` answers for
/// it through `checks` — the command's one `whitespace` check, held across the walk. A
/// lookup that dies is a [`DiedInFlush`] carrying the pairs ahead of it and, for a pair
/// whose header must show, that header.
pub(crate) fn line_range_patch(
    repo: &gix::Repository,
    checks: &mut AttrChecks<'_>,
    pairs: &[(super::line_log::Pair, Vec<super::line_log::Range>)],
    ctx: u32,
    patch: &PatchOpts,
) -> Result<Vec<u8>> {
    let opts = PatchOpts {
        ctx,
        ws: patch.ws,
        colors: patch.colors.clone(),
        ws_error_highlight: patch.ws_error_highlight,
        ..Default::default()
    };
    let r = patch_render(repo, &opts);
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;
    let hash_kind = repo.object_hash();
    let ws_rule = diff_color::whitespace_rule_cfg(repo);
    let paint_opts = diff_color::PaintOptions {
        ws_error_highlight: opts.ws_error_highlight,
        indicators: opts.indicators,
        ..Default::default()
    };
    let paint = |plain: &[u8], files: &[diff_color::FilePaint]| {
        diff_color::colorize_patch_ex(plain, &opts.colors, &paint_opts, files, diff_color::FilePaint::new(ws_rule), &opts.extra)
    };
    let mut out: Vec<u8> = Vec::new();
    let mut files: Vec<diff_color::FilePaint> = Vec::new();
    for (pair, ranges) in pairs {
        let new = match pair.new {
            Some((id, kind)) => NewSide::Blob(id, kind),
            None => NewSide::Absent,
        };
        let mut delta = Delta::plain(pair.path.clone(), pair.old, new);
        if pair.renamed() {
            // The two sides name different files, so the header reads
            // `a/<old> b/<new>` — but NOT as a rename. `line_log_queue_pairs()`
            // hands `diff_flush()` a `diff_filepair_dup()`, which copies only the
            // two filespecs; the score and the `R` status stay zeroed, so
            // `fill_metainfo()` emits no `similarity index` block and
            // `diff_resolve_rename_copy()` re-derives a plain `M`.
            delta.src_path = Some(pair.old_path.clone());
        }
        let an = analyze(
            &mut cache,
            &repo.objects,
            &delta,
            ctx,
            // `dump_diff_hacky_one()` renders through `rev->diffopt`, so a
            // whitespace rule reaches the `-L` patch the way it reaches every
            // other one — and a commit whose only change is whitespace then has
            // no hunk left to print, which is what stock does with `git log -L
            // <range>:<file> -w` (verified against git 2.55.0: the commit's
            // header still prints, its patch does not).
            opts.ws,
            true,
            hash_kind,
            None,
            true,
            None,
            Some(ranges),
            false,
            r.binary,
            false,
            // `fill_line_ends()` (line-log.c:247-256) loaded both sides while it tracked them.
            &IgnoreOpts { loaded: true, ..IgnoreOpts::default() },
        )?;
        let rule = text_arm_ws_rule(checks.ws_rules(), &delta, &an, &r);
        let before = out.len();
        render_patch(&mut out, repo, &delta, &an, &r)?;
        let file_ws_rule = match rule {
            Ok(rule) => rule.unwrap_or(ws_rule),
            Err(msg) => {
                // The `die()` leaves the pairs before this one out, and of this one only
                // its header (diff.c:3999-4004).
                let kept = header_before_ws_rule(&delta, &out[before..]);
                out.truncate(before + kept);
                if kept != 0 {
                    files.push(diff_color::FilePaint::new(ws_rule));
                }
                return Err(died_in_flush(crate::fatal::die(msg), paint(&out, &files)));
            }
        };
        if out.len() != before {
            files.push(diff_color::FilePaint { ws_rule: file_ws_rule, blank_at_eof: an.blank_at_eof, word_regex: None });
        }
    }
    Ok(paint(&out, &files))
}

fn toggle_exec(k: EntryKind) -> EntryKind {
    match k {
        EntryKind::Blob => EntryKind::BlobExecutable,
        EntryKind::BlobExecutable => EntryKind::Blob,
        other => other,
    }
}

/// The current directory as a repository-relative prefix with a trailing slash —
/// git's `prefix`, which is what a valueless `--relative` narrows to. Empty at
/// the top level, and empty when the cwd cannot be placed inside the worktree.
/// `path_inside_repo()` (setup.c:162), which is `prefix_path_gently()` reduced to
/// "did it return non-NULL":
///
/// ```c
/// int path_inside_repo(struct repository *repo, const char *prefix, const char *path)
/// {
///         int len = prefix ? strlen(prefix) : 0;
///         char *r = prefix_path_gently(repo, prefix, len, NULL, path);
///         if (r) { free(r); return 1; }
///         return 0;
/// }
/// ```
///
/// A *relative* path is resolved against the prefix and pushed through
/// `normalize_path_copy_len()`, which fails — and so answers "outside" — exactly
/// when a `..` component pops past the start. An *absolute* one is compared
/// against the worktree by `abspath_part_inside_repo()`, which works on real paths:
/// on macOS a worktree reached through `$TMPDIR` is `/var/…` while its real path is
/// `/private/var/…`, so a plain string compare would call an inside path an outside
/// one.
///
/// The file need not exist. `git diff` names paths that do not, and git's own
/// normalization is textual, so an unresolvable leaf falls back to resolving its
/// directory.
fn path_inside_repo(repo: &gix::Repository, prefix: &str, path: &str) -> bool {
    let real = |p: &std::path::Path| -> std::path::PathBuf {
        p.canonicalize().unwrap_or_else(|_| match (p.parent(), p.file_name()) {
            (Some(dir), Some(name)) => {
                dir.canonicalize().map(|d| d.join(name)).unwrap_or_else(|_| p.to_path_buf())
            }
            _ => p.to_path_buf(),
        })
    };
    if path.starts_with('/') {
        let Some(root) = repo.workdir() else { return false };
        let (path, root) = (real(std::path::Path::new(path)), real(root));
        return path.starts_with(&root);
    }
    // `normalize_path_copy_len()` over `prefix + path`: a `.` component disappears,
    // a `..` pops the one before it, and repeated slashes collapse. It reports the
    // escape by failing, which is a `..` left with nothing in front of it.
    let mut out: Vec<&str> = Vec::new();
    for component in format!("{prefix}{path}").split('/') {
        match component {
            "" | "." => {}
            ".." => {
                if out.pop().is_none() {
                    return false;
                }
            }
            c => out.push(c),
        }
    }
    true
}

pub(crate) fn cwd_prefix(repo: &gix::Repository) -> String {
    let (Some(workdir), Ok(cwd)) = (repo.workdir(), std::env::current_dir()) else {
        return String::new();
    };
    let (Ok(workdir), Ok(cwd)) = (workdir.canonicalize(), cwd.canonicalize()) else {
        return String::new();
    };
    match cwd.strip_prefix(&workdir) {
        Ok(rel) if rel.as_os_str().is_empty() => String::new(),
        Ok(rel) => format!("{}/", rel.to_string_lossy()),
        Err(_) => String::new(),
    }
}

// ---------------------------------------------------------------------------
// blob analysis
// ---------------------------------------------------------------------------

/// Analyze every delta, across the thread pool when the change set is large
/// enough to pay for it.
///
/// This is the one path that a cache cannot serve: `git diff` against the
/// WORKING TREE reads files whose contents are not content-addressed, so there is
/// no stable key to memoize on. What it does have is independence — each delta
/// reads its own pair of sides and diffs them with no reference to the others —
/// and git leaves that on the table, diffing every file on one core.
///
/// Each worker clones the repository handle and builds its own blob platform;
/// neither type is `Sync`, and the platform additionally carries per-diff scratch
/// state that must not be shared. The caller's `cache` is used as-is on the
/// sequential path so a small diff allocates nothing extra.
#[allow(clippy::too_many_arguments)]
/// The pair `diff_fill_oid_info()` (diff.c:4969-4985) cannot fill: a worktree side,
/// which has no valid id, goes through `index_path()`, and a regular file it cannot
/// `open()` is `error_errno("open(\"%s\")")` (object-file.c:996-999) followed by the
/// caller's `die("cannot hash %s")`.
pub(crate) struct Unhashable {
    /// The pair's position in the queue `diff_flush()` walks.
    pub(crate) index: usize,
    /// `one->path`, the repository-relative name `index_path()` opened.
    path: BString,
    cause: Unfillable,
}

/// What ends a command at an [`Unhashable`] pair.
enum Unfillable {
    /// `open()` of the worktree side failed.
    Open(std::io::Error),
    /// `core.bigFileThreshold` does not parse, in the words of the `die()`.
    Threshold(String),
}

impl Unhashable {
    /// The `error:` line, then the fatal error that ends the command with 128.
    pub(crate) fn die(self) -> anyhow::Error {
        match self.cause {
            Unfillable::Open(err) => {
                eprintln!("error: open(\"{}\"): {}", self.path, crate::external::strerror(&err));
                crate::fatal::die(format!("cannot hash {}", self.path))
            }
            Unfillable::Threshold(message) => crate::fatal::die(message),
        }
    }

    /// The earlier of `open` and the first pair of `pairs` whose flush asks for a
    /// `core.bigFileThreshold` that does not parse ([`super::filespec::first_threshold_refusal`]).
    pub(crate) fn or_threshold<'a>(
        open: Option<Self>,
        repo: &gix::Repository,
        pairs: impl Iterator<Item = Option<(super::filespec::Side<'a>, super::filespec::Side<'a>, super::filespec::Flush)>>,
    ) -> Result<Option<Self>> {
        let ahead = open.as_ref().map_or(usize::MAX, |u| u.index);
        Ok(match super::filespec::first_threshold_refusal(repo, pairs.take(ahead))? {
            Some((index, message)) => Some(Unhashable { index, path: BString::default(), cause: Unfillable::Threshold(message) }),
            None => open,
        })
    }
}

/// `index_path()`'s `S_IFREG` arm for the worktree side at `path`: `None` when the
/// file is not a regular file `lstat()` finds (the symlink and gitlink arms are not
/// reached through here) or when it opens.
pub(crate) fn unhashable_worktree_file(
    workdir: &std::path::Path,
    index: usize,
    path: &BString,
) -> Option<Unhashable> {
    let full = workdir.join(gix::path::from_bstr(path.as_bstr()));
    let meta = std::fs::symlink_metadata(&full).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let err = std::fs::File::open(&full).err()?;
    Some(Unhashable { index, path: path.clone(), cause: Unfillable::Open(err) })
}

/// The first queued pair whose worktree side [`unhashable_worktree_file`] rejects.
/// `run_diff()` and `run_diffstat()` return for an unmerged pair before they fill
/// anything (diff.c:5022-5026, :5071-5077).
fn first_unhashable(workdir: Option<&std::path::Path>, deltas: &[Delta]) -> Option<Unhashable> {
    let workdir = workdir?;
    deltas.iter().enumerate().find_map(|(i, d)| {
        if d.unmerged {
            return None;
        }
        let blob = |k: EntryKind| matches!(k, EntryKind::Blob | EntryKind::BlobExecutable);
        let old = match d.old {
            Some((_, k)) if d.old_worktree && blob(k) => unhashable_worktree_file(workdir, i, d.old_path()),
            _ => None,
        };
        old.or_else(|| match d.new {
            NewSide::Worktree(k) if blob(k) => unhashable_worktree_file(workdir, i, &d.path),
            _ => None,
        })
    })
}

/// A pair [`skip_stat_unmatch`] already read ([`Delta::populated`]) holds its data, so
/// `diff_populate_filespec()` returns before `convert_to_git()` (diff.c:4498-4499) and
/// the analysis must not print its round-trip warning a second time. Returns the
/// setting to put back once the pair is analyzed.
fn hold_populated(
    cache: &mut gix::diff::blob::Platform,
    d: &Delta,
) -> gix::filter::plumbing::pipeline::CrlfRoundTripCheck {
    let options = cache.filter.worktree_filter.options_mut();
    let check = options.crlf_roundtrip_check;
    if d.populated {
        options.crlf_roundtrip_check = gix::filter::plumbing::pipeline::CrlfRoundTripCheck::Skip;
    }
    check
}

fn analyze_all(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    deltas: &[Delta],
    ctx: u32,
    ws: Whitespace,
    indent_heuristic: bool,
    hash_kind: gix::hash::Kind,
    workdir: Option<&std::path::Path>,
    want_patch: bool,
    algorithm: Option<gix::diff::blob::Algorithm>,
    worktree_mode: bool,
    // `-R`: the worktree root belongs to the pre-image side, as it does on the
    // caller's platform.
    reverse: bool,
    // Whether `--dirstat` will need each pair's content damage.
    want_dirstat: bool,
    // Whether `--binary` will need each binary pair's two images.
    want_binary: bool,
    // `-W`: emit hunks grown to enclosing-function boundaries.
    func_context: bool,
    // See [`analyze`].
    ignore: &IgnoreOpts,
) -> Result<Vec<Analysis>> {
    // Two files per worker. A handle clone plus a fresh blob platform is real
    // setup, but analyzing one file means reading and diffing both its sides —
    // enough work that even the five-file diff of a few commits' worth of change
    // measures faster split than sequential.
    let workers = crate::threads::count(deltas.len(), 2);
    if workers <= 1 {
        return deltas
            .iter()
            .map(|d| {
                let check = hold_populated(cache, d);
                let an = analyze(
                    cache,
                    &repo.objects,
                    d,
                    ctx,
                    ws,
                    indent_heuristic,
                    hash_kind,
                    workdir,
                    want_patch,
                    algorithm,
                    None,
                    want_dirstat,
                    want_binary,
                    func_context,
                    ignore,
                );
                cache.filter.worktree_filter.options_mut().crlf_roundtrip_check = check;
                an
            })
            .collect();
    }

    let cursor = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, Analysis)> = Vec::with_capacity(deltas.len());
    let mut failure: Option<anyhow::Error> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let proto = repo.clone();
            let cursor = &cursor;
            handles.push(scope.spawn(move || -> Result<Vec<(usize, Analysis)>> {
                let repo = proto;
                // The worker's platform must resolve the same sides the caller's
                // does: a worktree diff reads its "new" side off disk through
                // `WorktreeRoots`, and a tree pair reads both sides from the odb.
                let mut cache = match (worktree_mode, workdir) {
                    (true, Some(root)) => repo.diff_resource_cache(
                        Mode::ToGit,
                        if reverse {
                            WorktreeRoots { old_root: Some(root.to_owned()), new_root: None }
                        } else {
                            WorktreeRoots { old_root: None, new_root: Some(root.to_owned()) }
                        },
                    )?,
                    _ => repo.diff_resource_cache_for_tree_diff()?,
                };
                super::convert_to_git::demote_roundtrip_die(cache.filter.worktree_filter.options_mut());
                let mut mine = Vec::new();
                loop {
                    let i = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(delta) = deltas.get(i) else { break };
                    let check = hold_populated(&mut cache, delta);
                    let an = analyze(
                        &mut cache,
                        &repo.objects,
                        delta,
                        ctx,
                        ws,
                        indent_heuristic,
                        hash_kind,
                        workdir,
                        want_patch,
                        algorithm,
                        None,
                        want_dirstat,
                        want_binary,
                        func_context,
                        ignore,
                    );
                    cache.filter.worktree_filter.options_mut().crlf_roundtrip_check = check;
                    let an = an?;
                    mine.push((i, an));
                }
                Ok(mine)
            }));
        }
        for h in handles {
            match h.join() {
                Ok(Ok(mine)) => done.extend(mine),
                Ok(Err(e)) => {
                    failure.get_or_insert(e);
                }
                Err(_) => {
                    failure.get_or_insert_with(|| anyhow::anyhow!("diff worker panicked"));
                }
            }
        }
    });
    if let Some(e) = failure {
        return Err(e);
    }

    done.sort_by_key(|(i, _)| *i);
    Ok(done.into_iter().map(|(_, a)| a).collect())
}

/// Hand the blob platform git's *invalid filespec*: the side of a pair that does not
/// exist.
///
/// `diff_populate_filespec()` (diff.c:4062) returns immediately for a filespec whose
/// `oid_valid` and `is_stdin` are both clear and whose mode is zero — an absent side
/// never reaches the worktree, whichever side of the pair it is on. The blob platform
/// has no such state: it decides between "read this path off disk" and "resolve this id
/// in the odb" purely by whether a [`WorktreeRoots`] entry covers the side
/// (`gix-diff/src/blob/pipeline.rs:271`), and a null id only *looks* absent under a root
/// because the file is normally gone. When something else has taken the name — a
/// directory, most commonly, after `rm f && mkdir f` — the read fails and the whole diff
/// dies, where stock renders an ordinary deletion patch at 0.
///
/// So the root is lifted for the one call. With `roots.by_kind(kind)` `None`, the
/// pipeline's `id.is_null()` arm (`pipeline.rs:399`) reports no data at all, which is
/// exactly the empty filespec. The lift also moves the platform's cache key from the
/// path to the (null) id, so an absent side shares one entry instead of shadowing the
/// worktree entry for that path.
/// A blob side handed to the platform, which reads it: one the object database does not produce
/// is `diff_populate_filespec()`'s `die("unable to read %s")` (diff.c:4596-4598).
///
/// That read asks with `contentp` and no `typep`, so a packed entry that does not unpack succeeds
/// with `s->data` `NULL` (packfile.c:1323-1327), which xdiff reads as no lines: the side is handed
/// to the platform as the empty filespec, and the answer is whether it came back `NULL`.
///
/// `diff_filespec_is_binary()` populates with `check_binary`, so the size alone is read first, and
/// its failure is the die (diff.c:4580-4598).
fn read_side(
    cache: &mut gix::diff::blob::Platform,
    (id, mode): (ObjectId, EntryKind),
    rela_path: &gix::bstr::BStr,
    kind: ResourceKind,
    objects: &gix::OdbHandle,
    null: ObjectId,
) -> Result<bool> {
    use gix::diff::blob::{pipeline::convert_to_diffable, platform::set_resource};
    // A worktree side (only `-R` puts one first) has no id and is read by path.
    if id.is_null() {
        cache.set_resource(id, mode, rela_path, kind, objects)?;
        return Ok(false);
    }
    super::filespec::read_size(objects, id)?;
    let (res, null_content) = gix::odb::store::find::read_content_without_type(|| {
        cache.set_resource(id, mode, rela_path, kind, objects)
    });
    if null_content.is_some() {
        set_absent_resource(cache, kind, mode, rela_path, objects, null)?;
        return Ok(true);
    }
    match res {
        Err(set_resource::Error::ConvertToDiffable(convert_to_diffable::Error::FindObject(_))) => {
            Err(crate::fatal::die(format!("unable to read {id}")))
        }
        res => Ok(res.map(|()| false)?),
    }
}

/// A read that died inside `diff_flush()`, after `log_tree_diff_flush()` had run `show_log()` and
/// written the separator (log-tree.c:939-967): the record's header is out, and so is what the flush
/// wrote for the pairs ahead of the one it died on, which is `written`. Attached as context to the
/// error, which stays the `die()` it was.
#[derive(Debug)]
pub(crate) struct DiedInFlush {
    message: String,
    pub(crate) written: Vec<u8>,
}

impl std::fmt::Display for DiedInFlush {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Mark `e` as raised inside `diff_flush()`, after `written`.
pub(crate) fn died_in_flush(e: anyhow::Error, written: Vec<u8>) -> anyhow::Error {
    if e.downcast_ref::<DiedInFlush>().is_some() {
        return e;
    }
    let message = e.to_string();
    e.context(DiedInFlush { message, written })
}

fn set_absent_resource(
    cache: &mut gix::diff::blob::Platform,
    kind: ResourceKind,
    mode: EntryKind,
    rela_path: &gix::bstr::BStr,
    objects: &gix::OdbHandle,
    null: ObjectId,
) -> Result<()> {
    let root = match kind {
        ResourceKind::OldOrSource => cache.filter.roots.old_root.take(),
        ResourceKind::NewOrDestination => cache.filter.roots.new_root.take(),
    };
    let res = cache.set_resource(null, mode, rela_path, kind, objects);
    match kind {
        ResourceKind::OldOrSource => cache.filter.roots.old_root = root,
        ResourceKind::NewOrDestination => cache.filter.roots.new_root = root,
    }
    res?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn analyze(
    cache: &mut gix::diff::blob::Platform,
    objects: &gix::OdbHandle,
    delta: &Delta,
    ctx: u32,
    ws: Whitespace,
    // `XDF_INDENT_HEURISTIC`: run the slider post-processing pass.
    indent_heuristic: bool,
    hash_kind: gix::hash::Kind,
    workdir: Option<&std::path::Path>,
    want_patch: bool,
    algo_override: Option<gix::diff::blob::Algorithm>,
    // `builtin_diff`'s `line_ranges`: under `-L`, the tracked 0-based ranges the
    // emitted hunks are clipped to.
    line_ranges: Option<&[super::line_log::Range]>,
    // Whether `--dirstat` needs each pair's content damage, which is a second pass
    // over both images that nothing else asks for.
    want_dirstat: bool,
    // Whether `--binary` needs a binary pair's two images, which the blob pipeline
    // withholds and nothing else asks for.
    want_binary: bool,
    // `-W`: hunks grown to enclosing-function boundaries.
    func_context: bool,
    // The `xpp`/`xecfg` knobs that decide which changes survive into the hunk stream
    // at all: `--ignore-blank-lines`, `-I<re>`, `--inter-hunk-context=<n>` and `-a`.
    ignore: &IgnoreOpts,
) -> Result<Analysis> {
    let null = hash_kind.null();
    // `builtin_diff()` installs `xecfg.find_func` from the pair's driver before it
    // runs xdiff, so every hunk of this pair reads its heading off the same pattern.
    let funcname = delta.drivers.funcname();
    if delta.unmerged {
        return Ok(Analysis {
            old_id: null,
            new_id: null,
            added: 0,
            deleted: 0,
            binary: false,
            hunks: None,
            blank_at_eof: (0, 0),
            damage: 0,
            images: None,
        });
    }

    // Submodule (gitlink) pairs cannot be read through the blob pipeline. git
    // renders them as a synthetic one-line `Subproject commit <oid>` blob per side,
    // so a modification counts as one insertion and one deletion.
    let old_commit = match delta.old {
        Some((id, EntryKind::Commit)) => Some(id),
        _ => None,
    };
    let new_commit = match &delta.new {
        NewSide::Blob(id, EntryKind::Commit) => Some(*id),
        // A worktree gitlink names the commit the submodule has checked out.
        NewSide::Worktree(EntryKind::Commit) => delta.new_commit,
        _ => None,
    };
    let old_is_gitlink = matches!(delta.old, Some((_, EntryKind::Commit)));
    let new_is_gitlink = matches!(delta.new_kind(), Some(EntryKind::Commit));
    // A pair with a gitlink on *one* side and a blob on the other. `run_diff()`
    // (diff.c:5052) splits it for the patch formats, but `builtin_diffstat()`
    // (diff.c:3900) is handed it whole and fills both sides with `fill_mmfile()` —
    // so the blob contributes its own lines while the gitlink contributes the
    // one-line image `diff_populate_filespec()` (diff.c:4110) synthesises for it.
    // Measured against git 2.55.0: a 3-line file replaced by a checked-out submodule
    // is `1  3  f` in `--numstat` and ` f | 4 +---` in `--stat`.
    let mixed_gitlink =
        delta.old.is_some() && delta.new_kind().is_some() && old_is_gitlink != new_is_gitlink;
    if (old_is_gitlink || new_is_gitlink) && !mixed_gitlink {
        return analyze_gitlink(
            old_commit,
            new_commit,
            delta.old_dirty_submodule,
            delta.dirty_submodule,
            null,
            ctx,
            want_patch,
            algo_override,
        );
    }

    let path = delta.path.as_bstr();
    // The pre-image is looked up under its own name, which for a rename/copy is the
    // source path (git passes `p->one->path` for that side).
    let old_side_path = delta.old_path().as_bstr();
    let old_kind = delta.old.map(|(_, k)| k).unwrap_or(EntryKind::Blob);
    // The gitlink half of a mixed pair has no blob to hand the platform, so both
    // images are filled the way `fill_mmfile()` does and diffed directly.
    if mixed_gitlink {
        let before = filespec_image(objects, workdir, delta, true)?;
        let after = filespec_image(objects, workdir, delta, false)?;
        return analyze_images(
            Some(before),
            Some(after),
            delta.old.map_or(null, |(id, _)| id),
            match &delta.new {
                NewSide::Blob(id, _) => *id,
                NewSide::Worktree(EntryKind::Commit) => delta.new_commit.unwrap_or(null),
                _ => null,
            },
            false,
            ctx,
            want_patch,
            algo_override,
        );
    }

    // The platform reads `.gitattributes` into a stack of its own, for the `diff`
    // attribute and the conversion attributes. git asks for those through the
    // checks `userdiff_find_by_path()` and `convert_attrs()` own, whose stacks the
    // driver lookup and the worktree filters already hold here, so the platform's
    // parse is one git never makes and reports nothing (attr.c:910-913).
    let limit = cache.filter.options.large_file_threshold_bytes;
    let read = gix::attrs::search::without_parse_reports(|| -> Result<(bool, bool)> {
        // Whether each side's read came back `NULL`.
        let (mut old_null, mut new_null) = (false, false);
        // A side whose data is loaded, or whose `is_binary` is settled, is not weighed by its
        // size (diff.c:3698-3706).
        cache.filter.options.large_file_threshold_bytes = if ignore.loaded || delta.judged.0 { 0 } else { limit };
        match delta.old {
            Some((id, k)) => old_null = read_side(cache, (id, k), old_side_path, ResourceKind::OldOrSource, objects, null)?,
            // An addition's pre-image is git's invalid filespec — `diff_populate_filespec()`
            // returns an empty one without touching the worktree. See [`set_absent_resource`].
            None => set_absent_resource(cache, ResourceKind::OldOrSource, old_kind, old_side_path, objects, null)?,
        };
        cache.filter.options.large_file_threshold_bytes = if ignore.loaded || delta.judged.1 { 0 } else { limit };
        match &delta.new {
            NewSide::Blob(id, k) => {
                new_null = read_side(cache, (*id, *k), path, ResourceKind::NewOrDestination, objects, null)?;
            }
            NewSide::Worktree(k) => {
                // With `new_root` set on the cache, a null id reads from the worktree by path.
                cache.set_resource(null, *k, path, ResourceKind::NewOrDestination, objects)?;
            }
            // A deletion's post-image is git's invalid filespec: no content, and never a
            // worktree read. See [`set_absent_resource`].
            NewSide::Absent => {
                set_absent_resource(cache, ResourceKind::NewOrDestination, old_kind, path, objects, null)?;
            }
        };
        Ok((old_null, new_null))
    });
    cache.filter.options.large_file_threshold_bytes = limit;
    let (old_null, new_null) = read?;
    // A `NULL` side facing another `NULL` side or an invalid one is two empty buffers to xdiff,
    // which the platform cannot be handed as two absent resources; `fill_mmfile()` populates each
    // `NULL` side once more first, the two ids differing (diff.c:681-695, 4190-4235).
    let old_id = delta.old.map_or(null, |(id, _)| id);
    let new_id = match &delta.new {
        NewSide::Blob(id, _) => *id,
        _ => null,
    };
    let null_sides: Vec<ObjectId> = [(old_null, old_id), (new_null, new_id)]
        .into_iter()
        .filter_map(|(is_null, id)| is_null.then_some(id))
        .collect();
    let old_empty = old_null || delta.old.is_none();
    let new_empty = new_null || matches!(delta.new, NewSide::Absent);
    if !null_sides.is_empty() && old_empty && new_empty {
        if old_id != new_id {
            for id in &null_sides {
                super::filespec::read_content(objects, *id)?;
            }
        }
        return analyze_images(Some(Vec::new()), Some(Vec::new()), old_id, new_id, false, ctx, want_patch, algo_override);
    }

    // The platform's configured `diff.algorithm`, read before `prepare_diff()` takes
    // its borrow. Only the textconv path below needs it: everywhere else the
    // algorithm arrives with the operation.
    let platform_algorithm = cache.options.algorithm.unwrap_or_default();
    let prep = cache.prepare_diff()?;

    // `diff_populate_filespec()` hashes a filespec that has no id of its own, which
    // is how the `index` line of a reversed worktree diff still names both sides.
    let old_id: ObjectId = match (delta.old, delta.old_worktree) {
        (None, _) => null,
        (Some((id, _)), false) => id,
        (Some(_), true) => {
            if !prep.old.id.is_null() {
                prep.old.id.to_owned()
            } else if let Some(buf) = prep.old.data.as_slice() {
                gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, buf)?
            } else {
                let base = workdir.ok_or_else(|| anyhow::anyhow!("missing work tree"))?;
                let full = base.join(gix::path::from_bstr(old_side_path));
                let bytes = std::fs::read(&full)?;
                gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, &bytes)?
            }
        }
    };

    let new_id: ObjectId = match &delta.new {
        NewSide::Absent => null,
        NewSide::Blob(id, _) => *id,
        NewSide::Worktree(_) => {
            if !prep.new.id.is_null() {
                prep.new.id.to_owned()
            } else if let Some(buf) = prep.new.data.as_slice() {
                gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, buf)?
            } else {
                // Binary worktree content: hash the raw file (filters not applied).
                let base = workdir.ok_or_else(|| anyhow::anyhow!("missing work tree"))?;
                let full = base.join(gix::path::from_bstr(path));
                let bytes = std::fs::read(&full)?;
                gix::objs::compute_hash(hash_kind, gix::objs::Kind::Blob, &bytes)?
            }
        }
    };

    // `builtin_diff()` (diff.c:3965) drops the binary test for a side that went
    // through a converter, so a pair with textconv always takes the textual path.
    let operation = match delta.textconv {
        Some(_) => Operation::InternalDiff {
            algorithm: platform_algorithm,
        },
        None => prep.operation,
    };
    match operation {
        Operation::SourceOrDestinationIsBinary => {
            // The blob pipeline withholds the data for a binary pair, so both images
            // are read back here — and only if `--dirstat`, `--binary` or `-a` is
            // going to use them, since for a binary pair that is the whole file on
            // both sides.
            let images = if want_dirstat || want_binary || ignore.text {
                let old_bytes = match (delta.old, delta.old_worktree) {
                    (None, _) => Vec::new(),
                    (Some(_), true) => workdir
                        .map(|base| std::fs::read(base.join(gix::path::from_bstr(old_side_path))))
                        .transpose()?
                        .unwrap_or_default(),
                    (Some((id, _)), false) => read_blob(objects, id)?,
                };
                let new_bytes = match &delta.new {
                    NewSide::Blob(id, _) => read_blob(objects, *id)?,
                    NewSide::Worktree(_) => workdir
                        .map(|base| std::fs::read(base.join(gix::path::from_bstr(path))))
                        .transpose()?
                        .unwrap_or_default(),
                    NewSide::Absent => Vec::new(),
                };
                Some((old_bytes, new_bytes))
            } else {
                None
            };
            Ok(Analysis {
                old_id,
                new_id,
                // `diffstat_consume()` never sees a binary pair; `show_stats()` reads
                // the two *sizes* out of the filespecs instead and prints them as
                // `Bin <old> -> <new> bytes`, so that is what these two carry here.
                // Every consumer that counts lines skips a pair with `binary` set.
                added: blob_size_new(objects, delta, workdir, path)?,
                deleted: blob_size_old(objects, delta, workdir)?,
                binary: true,
                // `-a`/`--text` (`o->flags.text`) drops out of `builtin_diff()`'s
                // binary test, so the pair gets an ordinary textual patch while
                // `binary` above keeps `builtin_diffstat()` — which never reads the
                // flag — reporting `Bin <a> -> <b> bytes`.
                hunks: match (ignore.text && want_patch, &images) {
                    (true, Some((old_bytes, new_bytes))) => text_hunks(
                        old_bytes,
                        new_bytes,
                        ctx,
                        ws,
                        indent_heuristic,
                        algo_override.unwrap_or(gix::diff::blob::Algorithm::Myers),
                        func_context,
                        ignore,
                        funcname,
                    )?
                    .1,
                    _ => None,
                },
                blank_at_eof: (0, 0),
                // `show_dirstat()` weighs a binary pair like any other, on the raw
                // bytes with `hash_chars()` in its 64-byte-chunk mode.
                damage: match (want_dirstat, &images) {
                    (true, Some((old_bytes, new_bytes))) => {
                        byte_damage(old_bytes, new_bytes, delta.old.is_some(), delta.new_valid(), true)
                    }
                    _ => 0,
                },
                images: want_binary.then_some(images).flatten(),
            })
        }
        // Unreachable: `prepare_diff()` only chooses this operation when
        // `Options::skip_internal_diff_if_external_is_configured` is set, and
        // `gix::diff::resource_cache()` (src/ported/gix/src/diff.rs:236) hardcodes it
        // to `false` for every platform this command builds. A `diff.<driver>.command`
        // is therefore ignored here rather than run — see the module header.
        Operation::ExternalCommand { .. } => {
            bail!("external diff drivers are not supported for {path:?}")
        }
        Operation::InternalDiff { algorithm } => {
            // `builtin_diffstat()`'s `fill_mmfile()` populates a `NULL` side once more when the
            // two ids may differ (diff.c:4190-4235); `diff_filespec_is_binary()` read it first.
            if old_id != new_id {
                for id in &null_sides {
                    super::filespec::read_content(objects, *id)?;
                }
            }
            // `--minimal`/`--histogram`/`--diff-algorithm=` override the default.
            let algorithm = algo_override.unwrap_or(algorithm);
            let raw_old = prep.old.data.as_slice().unwrap_or_default();
            let raw_new = prep.new.data.as_slice().unwrap_or_default();
            // `builtin_diff()` (diff.c:4027-4028) hands xdiff the *converted* images,
            // while `builtin_diffstat()` (diff.c:4189) never calls `fill_textconv()`
            // at all and `show_dirstat()` weighs `diff_populate_filespec()`'s raw
            // bytes — so a `-p --stat` run over a textconv'd path prints a patch of
            // the converted text beside a stat of the original.
            let (old_data, new_data) = match &delta.textconv {
                Some((o, n)) => (o.as_slice(), n.as_slice()),
                None => (raw_old, raw_new),
            };
            // `check_blank_at_eof()` runs on the whole images, before xdiff, so the
            // emit layer can tell an added blank line at EOF from an ordinary one.
            let blank_at_eof = diff_color::check_blank_at_eof(old_data, new_data);

            // `builtin_diff()`: a `-B` rewrite that stayed a modification never runs
            // xdiff at all. `emit_rewrite_diff()` replaces the whole file instead —
            // one hunk deleting every old line and adding every new one — and
            // `diffstat` counts the same way (`count_lines()` on each side).
            if delta.complete_rewrite() {
                let deleted = count_lines(raw_old);
                let added = count_lines(raw_new);
                let hunks = want_patch
                    .then(|| emit_rewrite_diff(old_data, new_data, ignore.irreversible_delete));
                return Ok(Analysis {
                    old_id,
                    new_id,
                    added,
                    deleted,
                    binary: false,
                    hunks,
                    blank_at_eof,
                    damage: if want_dirstat {
                        byte_damage(raw_old, raw_new, delta.old.is_some(), delta.new_valid(), false)
                    } else {
                        0
                    },
                    images: None,
                });
            }
            let ((added, deleted), hunks) = match line_ranges {
                // `-L`: xdiff runs with the context inflated to the widest tracked
                // span so every change inside one range lands in a single hunk, and
                // the sink clips back to the range bounds. `-L` is a history option
                // and never arrives beside `-I` or `--inter-hunk-context`.
                Some(rs) => {
                    let before: Vec<&[u8]> = byte_lines(old_data);
                    let after: Vec<&[u8]> = byte_lines(new_data);
                    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
                    input.update_before(before.iter().map(|l| normalize_line(l, ws)));
                    input.update_after(after.iter().map(|l| normalize_line(l, ws)));
                    let diff = super::diff_pairs::compute_compacted(
                        algorithm,
                        &input,
                        &before,
                        &after,
                        indent_heuristic,
                    );
                    let counts = (diff.count_additions(), diff.count_removals());
                    let hunks = if want_patch && (counts.0 != 0 || counts.1 != 0) {
                        let ctx = super::line_log::RangeSink::context(rs, ctx);
                        let sink = super::line_log::RangeSink::new(&before, &after, rs);
                        Some(
                            UnifiedDiff::new(&diff, &input, sink, ContextSize::symmetrical(ctx))
                                .consume()?,
                        )
                    } else {
                        None
                    };
                    (counts, hunks)
                }
                None => text_hunks(
                    old_data,
                    new_data,
                    ctx,
                    ws,
                    indent_heuristic,
                    algorithm,
                    func_context,
                    ignore,
                    funcname,
                )
                .map(|(counts, hunks)| (counts, hunks.filter(|_| want_patch)))?,
            };
            // `builtin_diffstat()` diffs the unconverted filespecs, so the numbers
            // `--stat`/`--numstat` print are the raw ones even when the patch beside
            // them is of the converted text.
            let (added, deleted) = match &delta.textconv {
                Some(_) => {
                    text_hunks(
                        raw_old,
                        raw_new,
                        ctx,
                        ws,
                        indent_heuristic,
                        algorithm,
                        func_context,
                        ignore,
                        funcname,
                    )?
                    .0
                }
                None => (added, deleted),
            };
            Ok(Analysis {
                old_id,
                new_id,
                added,
                deleted,
                binary: false,
                hunks,
                blank_at_eof,
                damage: if want_dirstat {
                    byte_damage(raw_old, raw_new, delta.old.is_some(), delta.new_valid(), false)
                } else {
                    0
                },
                images: None,
            })
        }
    }
}

impl PatchOpts {
    /// `flags.diff_from_contents`: an option that hides changed lines (diff.c:5261-5265), or an
    /// exit status an external program has a say in (diff.c:5338-5339).
    pub(crate) fn from_contents(&self) -> bool {
        self.hides_lines() || self.asks_program()
    }

    /// The half of `diff_from_contents` that `-w` and its kin and `-I` raise.
    pub(crate) fn hides_lines(&self) -> bool {
        self.ws != Whitespace::Keep || !self.ignore_lines.is_empty()
    }

    /// The half of `diff_from_contents` that `--exit-code` beside `--ext-diff` raises: "External
    /// diffs could declare non-identical contents equal".
    pub(crate) fn asks_program(&self) -> bool {
        self.allow_external && self.exit_with_status
    }

    /// Whether `diff_flush_patch_quietly()` can reach an external program: it runs for every pair
    /// under `diff_from_contents`, whichever option raised it.
    pub(crate) fn program_judges(&self) -> bool {
        self.allow_external && self.from_contents()
    }

    /// Whether the line counts of a pair decide if it reports a change.
    pub(crate) fn counts_report(&self) -> bool {
        self.hides_lines() || self.asks_program() && self.blank_lines
    }

    /// Whether rendering the patch of `commit` against `parent` raised `o->found_changes`.
    pub(crate) fn patch_reported(&self, commit: ObjectId, parent: Option<ObjectId>) -> bool {
        self.reported.lock().is_ok_and(|set| set.contains(&(commit, parent)))
    }

    /// Whether the queue never holds the pair at `path`, which has a gitlink on every side it has.
    pub(crate) fn drops_gitlink(&self, repo: &gix::Repository, path: &[u8]) -> Result<bool> {
        self.submodules.as_ref().map_or(Ok(false), |s| s.drops_gitlink(repo, path.as_bstr()))
    }

    /// Whether [`PatchOpts::changed_lines`] is the plain Myers count of the two blobs.
    pub(crate) fn plain_counts(&self) -> bool {
        !self.hides_lines()
            && !self.blank_lines
            && self.ctx != 0
            && matches!(self.algorithm, None | Some(gix::diff::blob::Algorithm::Myers))
    }

    /// The added and deleted lines `builtin_diffstat()` counts: every `xdl_diff()` option but
    /// `-W` (diff.c:4215-4232).
    pub(crate) fn changed_lines(&self, old: &[u8], new: &[u8]) -> Result<(usize, usize)> {
        if self.plain_counts() {
            return super::filespec::count_changed_lines(old, new);
        }
        let ignore = IgnoreOpts {
            blank_lines: self.blank_lines,
            lines: self.ignore_lines.clone(),
            inter_hunk_ctx: self.inter_hunk_ctx,
            ..Default::default()
        };
        let algorithm = self.algorithm.unwrap_or(gix::diff::blob::Algorithm::Myers);
        let ((added, deleted), _) =
            text_hunks(old, new, self.ctx, self.ws, self.indent_heuristic, algorithm, false, &ignore, None)?;
        Ok((added as usize, deleted as usize))
    }
}

/// `xdl_diff()` over two whole images: intern both sides under the active whitespace
/// rules, run the chosen algorithm, and turn the change script into unified-diff text.
/// Returns `((additions, removals), hunks)`, with the counts read off the *emitted*
/// records — which is what `diffstat_consume()` counts, and the only way
/// `--ignore-blank-lines` and `-I` can reach `--stat`/`--numstat` as they do in git.
///
/// Two emitters answer to this, both producing the same bytes for a plain diff:
///
/// * gitoxide's unified writer through [`PatchSink`], the default.
/// * the in-tree `xdl_emit_diff` port in [`super::diff_pairs::emit_unified`], the same
///   emitter `git diff-pairs` runs, whenever the hunk *geometry* depends on something
///   the gitoxide writer cannot express: `-W`'s growth to function boundaries,
///   `--inter-hunk-context`'s merging of neighbours, or an `ignore` bit that
///   `xdl_get_hunk()` has to weigh against the distance to a real change.
#[allow(clippy::too_many_arguments)]
fn text_hunks(
    old_data: &[u8],
    new_data: &[u8],
    ctx: u32,
    ws: Whitespace,
    indent_heuristic: bool,
    algorithm: gix::diff::blob::Algorithm,
    func_context: bool,
    ignore: &IgnoreOpts,
    // `xecfg->find_func`: the path's userdiff driver funcname pattern, if any.
    funcname: Option<&crate::userdiff::FuncName>,
) -> Result<((u32, u32), Option<Vec<u8>>)> {
    let before: Vec<&[u8]> = byte_lines(old_data);
    let after: Vec<&[u8]> = byte_lines(new_data);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize_line(l, ws)));
    input.update_after(after.iter().map(|l| normalize_line(l, ws)));
    // `xdi_diff()` (xdiff-interface.c:141-142) trims a diff without context.
    if ctx == 0 && !func_context {
        input.trim_common_tail(old_data, new_data);
    }

    // `xdl_change_compact()` measures `xdf->recs[i]->ptr`, the *original* record, not
    // the whitespace-normalized token the comparison used.
    let diff =
        super::diff_pairs::compute_compacted(algorithm, &input, &before, &after, indent_heuristic);

    if !func_context && ignore.inter_hunk_ctx == 0 && !ignore.marks_changes() {
        let added = diff.count_additions();
        let deleted = diff.count_removals();
        if added == 0 && deleted == 0 {
            return Ok(((0, 0), None));
        }
        let sink = PatchSink {
            buf: Vec::new(),
            before: &before,
            after: &after,
            funcname,
            // No hunk has been emitted yet, so nothing bounds the first search.
            func_prev: -1,
            func_text: Vec::new(),
        };
        let buf = UnifiedDiff::new(&diff, &input, sink, ContextSize::symmetrical(ctx)).consume()?;
        return Ok(((added, deleted), Some(buf)));
    }

    // The change script in `xdchange_t` shape, carrying the `ignore` bit
    // `xdl_mark_ignorable_lines()` (`--ignore-blank-lines`) and
    // `xdl_mark_ignorable_regex()` (`-I<re>`) set on a change whose every pre- and
    // post-image record is ignorable. The blank-line pass runs first and the regex
    // pass opens with `if (xch->ignore) continue;` — "Do not override
    // --ignore-blank-lines" (xdiff/xdiffi.c:1070-1074) — so the two verdicts are an
    // or, not a last-writer-wins. The same rule [`super::diff_pairs`] applies.
    let changes: Vec<super::diff_pairs::Change> = diff
        .hunks()
        .map(|h| {
            let (i1, chg1) = (h.before.start as usize, h.before.len());
            let (i2, chg2) = (h.after.start as usize, h.after.len());
            let all = |pred: &dyn Fn(&[u8]) -> bool| {
                before[i1..i1 + chg1].iter().all(|l| pred(l))
                    && after[i2..i2 + chg2].iter().all(|l| pred(l))
            };
            let ignored = (ignore.blank_lines && all(&|l| is_blank_record(l, ws)))
                || (!ignore.lines.is_empty()
                    && all(&|l| ignore.lines.iter().any(|p| p.is_match(l))));
            super::diff_pairs::Change { i1, chg1, i2, chg2, ignore: ignored }
        })
        .collect();
    let (added, deleted, buf) = super::diff_pairs::emit_unified(
        &before,
        &after,
        &changes,
        &super::diff_pairs::EmitGeometry {
            ctx: ctx as usize,
            inter_hunk_ctx: ignore.inter_hunk_ctx,
            func_context,
            funcname,
        },
    );
    Ok(((added, deleted), (!buf.is_empty()).then_some(buf)))
}

/// `xdl_blankline()`: with no whitespace option in force a record is blank only when
/// it is empty or a bare terminator; once any `XDF_WHITESPACE_FLAGS` bit is set, any
/// record made entirely of whitespace counts.
pub(crate) fn is_blank_record(line: &[u8], ws: Whitespace) -> bool {
    if ws == Whitespace::Keep {
        return line.len() <= 1;
    }
    line.iter().all(|b| super::remote_fd::is_git_space(*b))
}

/// `diff_populate_filespec(..., CHECK_SIZE_ONLY)` for the pre-image: the blob's
/// size without reading it, which is all `show_stats()` wants for a binary pair.
fn blob_size_old(
    objects: &gix::OdbHandle,
    delta: &Delta,
    workdir: Option<&std::path::Path>,
) -> Result<u32> {
    use gix::objs::FindHeader;
    let Some((id, _)) = delta.old else { return Ok(0) };
    // A worktree-backed pre-image (`-R`) has no object to ask; its size is the
    // file's, exactly as [`blob_size_new`] reads it for the other side.
    if delta.old_worktree {
        let Some(base) = workdir else { return Ok(0) };
        let full = base.join(gix::path::from_bstr(delta.old_path().as_bstr()));
        return Ok(std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0) as u32);
    }
    Ok(objects.try_header(&id).ok().flatten().map(|h| h.size).unwrap_or(0) as u32)
}

/// The post-image half of the same, reading a worktree side's size off disk.
fn blob_size_new(
    objects: &gix::OdbHandle,
    delta: &Delta,
    workdir: Option<&std::path::Path>,
    path: &gix::bstr::BStr,
) -> Result<u32> {
    use gix::objs::FindHeader;
    match &delta.new {
        NewSide::Absent => Ok(0),
        NewSide::Blob(id, _) => Ok(objects.try_header(id).ok().flatten().map(|h| h.size).unwrap_or(0) as u32),
        NewSide::Worktree(_) => {
            let Some(base) = workdir else { return Ok(0) };
            let full = base.join(gix::path::from_bstr(path));
            Ok(std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0) as u32)
        }
    }
}

/// One side of a pair as `diffcore_pickaxe()` sees it: the bytes
/// `diff_populate_filespec()` would fill in, or `None` for `!DIFF_FILE_VALID`.
///
/// This is read before the blob platform runs, because `diffcore_pickaxe()` is part
/// of `diffcore_std()` and drops pairs the emitters would otherwise have analysed.
/// A gitlink contributes its recorded commit id, which is the one-line
/// `Subproject commit <oid>` blob git synthesises for it.
fn pickaxe_side(
    objects: &gix::OdbHandle,
    workdir: Option<&std::path::Path>,
    d: &Delta,
    source: bool,
) -> Result<Option<Vec<u8>>> {
    if d.unmerged {
        return Ok(None);
    }
    if source {
        let Some((id, kind)) = d.old else { return Ok(None) };
        if kind == EntryKind::Commit {
            return Ok(Some(id.to_string().into_bytes()));
        }
        // A worktree pre-image (only `-R` produces one) has no recorded blob; it is
        // read by path, exactly as the post-image below is.
        if d.old_worktree {
            return Ok(read_worktree_bytes(workdir, d.old_path()));
        }
        return Ok(Some(read_blob(objects, id)?));
    }
    match &d.new {
        NewSide::Absent => Ok(None),
        NewSide::Blob(id, EntryKind::Commit) => Ok(Some(id.to_string().into_bytes())),
        NewSide::Blob(id, _) => Ok(Some(read_blob(objects, *id)?)),
        NewSide::Worktree(EntryKind::Commit) => {
            Ok(d.new_commit.map(|id| id.to_string().into_bytes()))
        }
        NewSide::Worktree(_) => Ok(read_worktree_bytes(workdir, &d.path)),
    }
}

/// One side of a pair as `pickaxe_match()` (diffcore-pickaxe.c:130) hands it to the
/// search function.
struct PickaxeSide {
    /// `fill_textconv()`'s image, or the raw blob when no converter applies. `None`
    /// is a side that does not exist, which `has_changes()` counts as zero
    /// occurrences and `diff_grep()` treats as a whole-file add or delete.
    side: Option<Vec<u8>>,
    /// Whether `textconv_one`/`textconv_two` came back non-NULL, which is what the
    /// `-G` binary guard reads rather than "did the bytes change".
    converted: bool,
}

/// `get_textconv()` + `fill_textconv()` for one side of a pickaxe pair
/// (diffcore-pickaxe.c:148-170).
///
/// `get_textconv()` (diff.c:3762) answers NULL for a side that does not exist, so a
/// missing side is handed through as it is; a converter that could not be run is
/// `run_textconv()`'s NULL return, which `fill_textconv()` turns into
/// `die(_("unable to read files to diff"))` — the same fatal the patch pass raises,
/// only earlier, because the filter runs before anything is rendered.
fn pickaxe_textconv(
    conv: &mut super::cat_file::Textconv<'_>,
    allow: bool,
    path: &BString,
    raw: Option<Vec<u8>>,
) -> Result<PickaxeSide> {
    let Some(raw) = raw else {
        return Ok(PickaxeSide { side: None, converted: false });
    };
    if !allow {
        return Ok(PickaxeSide { side: Some(raw), converted: false });
    }
    match conv.convert(path.as_bstr(), &raw)? {
        super::cat_file::Converted::Text(t) => Ok(PickaxeSide { side: Some(t), converted: true }),
        super::cat_file::Converted::NoDriver => {
            Ok(PickaxeSide { side: Some(raw), converted: false })
        }
        super::cat_file::Converted::Failed => {
            Err(crate::fatal::die("unable to read files to diff"))
        }
    }
}

/// `!textconv_<side> && diff_filespec_is_binary(o->repo, p-><side>)`, the half of the
/// `-G` guard that applies to one side (diffcore-pickaxe.c:166-167).
///
/// A side with no data at all is not binary; the rest is
/// [`super::cat_file::Textconv::filespec_is_binary`].
fn pickaxe_binary_side(
    conv: &mut super::cat_file::Textconv<'_>,
    path: &BString,
    side: &PickaxeSide,
    judged: bool,
) -> Result<bool> {
    if side.converted {
        return Ok(false);
    }
    let Some(data) = side.side.as_deref() else {
        return Ok(false);
    };
    conv.filespec_is_binary(path.as_bstr(), data, judged)
}

/// The bytes of a worktree path, with a symlink contributing its target — which is
/// what git stores as the blob and therefore what the pickaxe searches.
fn read_worktree_bytes(workdir: Option<&std::path::Path>, path: &BString) -> Option<Vec<u8>> {
    let full = workdir?.join(gix::path::from_bstr(path.as_bstr()));
    let meta = std::fs::symlink_metadata(&full).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(&full).ok()?;
        return Some(gix::path::into_bstr(target).into_owned().into());
    }
    std::fs::read(&full).ok()
}

/// Read a blob's bytes straight from the object database, for the one case the
/// blob pipeline declines to hand them over: a pair it classified as binary.
fn read_blob(objects: &gix::OdbHandle, id: ObjectId) -> Result<Vec<u8>> {
    use gix::prelude::FindExt;
    let mut buf = Vec::new();
    objects.find_blob(&id, &mut buf)?;
    Ok(buf.clone())
}

/// `show_dirstat()`'s content-mode damage for one pair (diff.c:3033-3068): the
/// bytes of the pre-image that did not survive, plus the bytes the post-image
/// gained. A pair with only one side is charged that side's whole size, which is
/// how a pure addition or deletion is weighed against a modification.
///
/// `diffcore_count_changes()` is the same chunk-hashing counter rename detection
/// scores with, so `--dirstat` and `-M` agree about how much a file moved.
fn byte_damage(old_data: &[u8], new_data: &[u8], old_valid: bool, new_valid: bool, binary: bool) -> u64 {
    match (old_valid, new_valid) {
        (true, true) => {
            let (copied, added) =
                super::diff_files::count_changes_sides(old_data, !binary, new_data, !binary);
            (old_data.len() as u64).saturating_sub(copied) + added
        }
        (true, false) => old_data.len() as u64,
        (false, true) => new_data.len() as u64,
        (false, false) => 0,
    }
}

/// `diff_filespec_is_binary()`: a NUL byte in the first 8000 bytes, which is the
/// only test `--no-index` has to go on for a path with no attributes behind it.
pub(crate) fn looks_binary(buf: &[u8]) -> bool {
    buf.get(..8000).unwrap_or(buf).contains(&0)
}

/// The hunk body of one `--no-index` pair, produced by the same `xdl_emit_diff`
/// port the tracked patch path uses so the two cannot drift apart.
pub(crate) fn no_index_body(
    old_data: &[u8],
    new_data: &[u8],
    geom: &super::diff_pairs::EmitGeometry<'_>,
    ws: Whitespace,
    binary: bool,
    algorithm: gix::diff::blob::Algorithm,
    indent_heuristic: bool,
    ignore_blank_lines: bool,
    ignore_lines: &[super::diff_pickaxe::Needle],
) -> (u32, u32, Vec<u8>) {
    if binary {
        return (0, 0, Vec::new());
    }
    let before: Vec<&[u8]> = byte_lines(old_data);
    let after: Vec<&[u8]> = byte_lines(new_data);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize_line(l, ws)));
    input.update_after(after.iter().map(|l| normalize_line(l, ws)));
    // `xdi_diff()` (xdiff-interface.c:141-142) trims a diff without context.
    if geom.ctx == 0 && !geom.func_context {
        input.trim_common_tail(old_data, new_data);
    }
    let diff = super::diff_pairs::compute_compacted(algorithm, &input, &before, &after, indent_heuristic);
    let changes: Vec<super::diff_pairs::Change> = diff
        .hunks()
        .map(|h| {
            // `xdl_mark_ignorable_lines()` (`--ignore-blank-lines`) and
            // `xdl_mark_ignorable_regex()` (`-I<re>`): a change group whose every
            // removed and added record is ignorable is marked, which keeps
            // `xdl_get_hunk()` from opening a hunk for it. The regex pass skips a
            // change the blank pass already marked (xdiff/xdiffi.c:1070-1074), so
            // the two verdicts are an or, as in the tracked path.
            let all = |pred: &dyn Fn(&[u8]) -> bool| {
                h.before.clone().all(|i| pred(before[i as usize]))
                    && h.after.clone().all(|i| pred(after[i as usize]))
            };
            let ignore = (ignore_blank_lines && all(&|l| is_blank_record(l, ws)))
                || (!ignore_lines.is_empty()
                    && all(&|l| ignore_lines.iter().any(|p| p.is_match(l))));
            super::diff_pairs::Change {
                i1: h.before.start as usize,
                chg1: h.before.len(),
                i2: h.after.start as usize,
                chg2: h.after.len(),
                ignore,
            }
        })
        .collect();
    super::diff_pairs::emit_unified(&before, &after, &changes, geom)
}

/// `--stat` for `--no-index` rows, which have two names rather than one. Each row
/// becomes the synthetic rename pair `show_stats()` would have been handed, so the
/// column widths and the `{a => b}/c` name compaction are the tracked ones.
pub(crate) fn render_rows_stat(
    out: &mut Vec<u8>,
    rows: &[(BString, BString, u32, u32, bool)],
    colors: &diff_color::DiffColors,
) {
    render_rows_stat_ex(out, rows, colors, &StatWidths::default(), false);
}

/// [`render_rows_stat`] with the geometry `--stat=<w>` / `--stat-width` /
/// `--stat-name-width` / `--stat-graph-width` / `--stat-count` selected, and with
/// `--compact-summary`'s annotation switch.
///
/// `diff --no-index` is still `builtin/diff.c`, so it too has run
/// `init_diffstat_widths()` and scales to the terminal; the four geometry flags
/// are on the `add_diff_options()` table it shares with `git diff`.
pub(crate) fn render_rows_stat_ex(
    out: &mut Vec<u8>,
    rows: &[(BString, BString, u32, u32, bool)],
    colors: &diff_color::DiffColors,
    widths: &StatWidths,
    compact: bool,
) {
    let (deltas, analyses) = synthetic_rows(rows);
    diffstat::show_stats(
        out,
        &stat_rows(&diffstat_pairs(&deltas, &analyses), compact),
        widths,
        colors,
    );
}

/// `--numstat` for the same rows.
pub(crate) fn render_rows_numstat(out: &mut Vec<u8>, rows: &[(BString, BString, u32, u32, bool)], z: bool) {
    let (deltas, analyses) = synthetic_rows(rows);
    render_numstat(out, &diffstat_pairs(&deltas, &analyses), z);
}

/// The `(Delta, Analysis)` pair a `--no-index` row stands for: a rename when the
/// two names differ, an ordinary modification when they do not.
fn synthetic_rows(rows: &[(BString, BString, u32, u32, bool)]) -> (Vec<Delta>, Vec<Analysis>) {
    let null = gix::hash::Kind::Sha1.null();
    let mut deltas = Vec::with_capacity(rows.len());
    let mut analyses = Vec::with_capacity(rows.len());
    for (a, b, added, deleted, binary) in rows {
        let mut d = Delta::plain(b.clone(), Some((null, EntryKind::Blob)), NewSide::Blob(null, EntryKind::Blob));
        if a != b {
            d.src_path = Some(a.clone());
            d.status = b'R';
        }
        deltas.push(d);
        analyses.push(Analysis {
            old_id: null,
            new_id: null,
            added: *added,
            deleted: *deleted,
            binary: *binary,
            hunks: None,
            blank_at_eof: (0, 0),
            damage: 0,
            images: None,
        });
    }
    (deltas, analyses)
}

/// `count_lines()`: lines in a buffer, counting an unterminated final line.
fn count_lines(data: &[u8]) -> u32 {
    if data.is_empty() {
        return 0;
    }
    let mut count = data.iter().filter(|&&b| b == b'\n').count() as u32;
    if data[data.len() - 1] != b'\n' {
        count += 1; // no trailing newline
    }
    count
}

/// `add_line_count()`: the range half of a rewrite's `@@` line.
fn rewrite_line_count(count: u32) -> String {
    match count {
        0 => "0,0".to_string(),
        1 => "1".to_string(),
        n => format!("1,{n}"),
    }
}

/// `emit_rewrite_diff()`: a `-B` rewrite's body — a single hunk spanning both whole
/// files, every old line removed and every new line added, with no context.
fn emit_rewrite_diff(old_data: &[u8], new_data: &[u8], irreversible_delete: bool) -> Vec<u8> {
    let lc_a = count_lines(old_data);
    let lc_b = count_lines(new_data);
    let mut out = Vec::new();
    push_str(&mut out, "@@ -");
    // ```c
    // if (!o->irreversible_delete)
    //         add_line_count(&out, lc_a);
    // else
    //         strbuf_addstr(&out, "?,?");
    // ```
    // (diff.c:1939-1943.) `-D` refuses to say how many lines it is throwing away.
    if irreversible_delete {
        push_str(&mut out, "?,?");
    } else {
        push_str(&mut out, &rewrite_line_count(lc_a));
    }
    push_str(&mut out, " +");
    push_str(&mut out, &rewrite_line_count(lc_b));
    push_str(&mut out, " @@\n");
    if lc_a != 0 && !irreversible_delete {
        emit_rewrite_lines(&mut out, b'-', old_data);
    }
    if lc_b != 0 {
        emit_rewrite_lines(&mut out, b'+', new_data);
    }
    out
}

/// `emit_rewrite_lines()`: every line of `data` prefixed by `prefix`, with git's
/// incomplete-last-line marker when the buffer does not end in a newline.
fn emit_rewrite_lines(out: &mut Vec<u8>, prefix: u8, data: &[u8]) {
    let mut rest = data;
    let mut ended_with_newline = false;
    while !rest.is_empty() {
        let (line, tail) = match rest.iter().position(|&b| b == b'\n') {
            Some(i) => {
                ended_with_newline = true;
                (&rest[..=i], &rest[i + 1..])
            }
            None => {
                ended_with_newline = false;
                (rest, &rest[rest.len()..])
            }
        };
        out.push(prefix);
        out.extend_from_slice(line);
        if !ended_with_newline {
            out.push(b'\n');
        }
        rest = tail;
    }
    if !ended_with_newline {
        push_str(out, "\\ No newline at end of file\n");
    }
}

/// Diff a submodule (gitlink) pair as git's `show_submodule_summary`-free short
/// format does: one `Subproject commit <full-oid>` line per present side. The new
/// object id on the `index` line is the new commit id (or null when removed).
///
/// `dirty` is `two->dirty_submodule`: `diff_populate_gitlink()` (diff.c:4475) glues
/// `-dirty` onto the post-image line whenever any of its bits is set, so a submodule
/// with local damage differs from its own recorded commit.
fn analyze_gitlink(
    old_commit: Option<ObjectId>,
    new_commit: Option<ObjectId>,
    old_dirty: u8,
    dirty: u8,
    null: ObjectId,
    ctx: u32,
    want_patch: bool,
    algo_override: Option<gix::diff::blob::Algorithm>,
) -> Result<Analysis> {
    analyze_images(
        old_commit.map(|id| subproject_image(id, old_dirty != 0)),
        new_commit.map(|id| subproject_image(id, dirty != 0)),
        old_commit.unwrap_or(null),
        new_commit.unwrap_or(null),
        // The `-dirty` marker moves the patch but not the stat formats: measured
        // against git 2.55.0 on a submodule whose worktree is damaged at the commit
        // the index already records, `git diff` prints the `-Subproject commit <oid>`
        // / `+Subproject commit <oid>-dirty` hunk while `git diff --numstat` prints
        // `0\t0\tsub` and `--shortstat` prints `1 file changed, 0 insertions(+),
        // 0 deletions(-)`. So the counts come from the two commit ids alone.
        (dirty | old_dirty) != 0 && old_commit == new_commit,
        ctx,
        want_patch,
        algo_override,
    )
}

/// `diff_populate_gitlink()` (diff.c:4475): the one-line image git gives a gitlink
/// filespec, with `-dirty` glued on whenever any `dirty_submodule` bit is set.
fn subproject_image(id: ObjectId, dirty: bool) -> Vec<u8> {
    let mut v = b"Subproject commit ".to_vec();
    v.extend_from_slice(id.to_hex().to_string().as_bytes());
    if dirty {
        v.extend_from_slice(b"-dirty");
    }
    v.push(b'\n');
    v
}

/// `diff_populate_filespec()` (diff.c:4062) for one side of a pair whose *other* side
/// is a gitlink: a gitlink contributes [`subproject_image`], anything else its own
/// bytes — the blob out of the object database, or the worktree file.
fn filespec_image(
    objects: &gix::OdbHandle,
    workdir: Option<&std::path::Path>,
    delta: &Delta,
    source: bool,
) -> Result<Vec<u8>> {
    let (commit, dirty) = if source {
        let id = match delta.old {
            Some((id, EntryKind::Commit)) => Some(id),
            _ => None,
        };
        (id, delta.old_dirty_submodule)
    } else {
        let id = match &delta.new {
            NewSide::Blob(id, EntryKind::Commit) => Some(*id),
            NewSide::Worktree(EntryKind::Commit) => delta.new_commit,
            _ => None,
        };
        (id, delta.dirty_submodule)
    };
    match commit {
        Some(id) => Ok(subproject_image(id, dirty != 0)),
        None => Ok(pickaxe_side(objects, workdir, delta, source)?.unwrap_or_default()),
    }
}

/// The whole-pair analysis of two images that never went through the blob platform:
/// the gitlink pairs above, and the mixed blob/gitlink pair `builtin_diffstat()` is
/// handed whole. `None` is git's invalid filespec — the side does not exist.
///
/// `zero_counts` forces the stat formats to zero for a pair whose two sides carry the
/// same object id, which is only the `-dirty` case above.
#[allow(clippy::too_many_arguments)]
fn analyze_images(
    before_bytes: Option<Vec<u8>>,
    after_bytes: Option<Vec<u8>>,
    old_id: ObjectId,
    new_id: ObjectId,
    zero_counts: bool,
    ctx: u32,
    want_patch: bool,
    algo_override: Option<gix::diff::blob::Algorithm>,
) -> Result<Analysis> {
    let old_data = before_bytes.as_deref().unwrap_or_default();
    let new_data = after_bytes.as_deref().unwrap_or_default();
    let before: Vec<&[u8]> = byte_lines(old_data);
    let after: Vec<&[u8]> = byte_lines(new_data);

    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| l.to_vec()));
    input.update_after(after.iter().map(|l| l.to_vec()));
    let algorithm = algo_override.unwrap_or(gix::diff::blob::Algorithm::Myers);
    let diff = diff_with_slider_heuristics(algorithm, &input);
    let (added, deleted) = if zero_counts {
        (0, 0)
    } else {
        (diff.count_additions(), diff.count_removals())
    };
    let hunks = if want_patch && (diff.count_additions() != 0 || diff.count_removals() != 0) {
        let sink = PatchSink {
            buf: Vec::new(),
            before: &before,
            after: &after,
            // Both images here are the synthetic `Subproject commit <oid>` line
            // `diff_populate_filespec()` writes for a gitlink, which no funcname
            // pattern is meant to read.
            funcname: None,
            // No hunk has been emitted yet, so nothing bounds the first search.
            func_prev: -1,
            func_text: Vec::new(),
        };
        Some(UnifiedDiff::new(&diff, &input, sink, ContextSize::symmetrical(ctx)).consume()?)
    } else {
        None
    };
    Ok(Analysis {
        old_id,
        new_id,
        added,
        deleted,
        binary: false,
        hunks,
        // A synthetic `Subproject commit <oid>` blob never ends in a blank line.
        blank_at_eof: (0, 0),
        images: None,
        // The same images `builtin_diff()` hands the rest of the diff machinery, so a
        // submodule bump is damage like any other content change.
        damage: byte_damage(
            old_data,
            new_data,
            before_bytes.is_some(),
            after_bytes.is_some(),
            false,
        ),
    })
}

/// Split `data` into lines the way `imara_diff::sources::byte_lines` does: the
/// terminator stays attached, and a final line without one is still a line.
pub(crate) fn byte_lines(data: &[u8]) -> Vec<&[u8]> {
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
pub(crate) fn normalize_line(line: &[u8], ws: Whitespace) -> Vec<u8> {
    // `XDL_ISSPACE()` is git's own `isspace()` (xdiff/xmacros.h:31): space, tab, CR and LF.
    let is_space = super::remote_fd::is_git_space;
    match ws {
        Whitespace::Keep => line.to_vec(),
        Whitespace::IgnoreAll => line.iter().copied().filter(|b| !is_space(*b)).collect(),
        Whitespace::IgnoreAtEol => {
            let end = line.iter().rposition(|b| !is_space(*b)).map_or(0, |i| i + 1);
            line[..end].to_vec()
        }
        // `XDF_IGNORE_CR_AT_EOL`: exactly one CR, and only where it sits against a
        // real line terminator. `ends_with_optional_cr()` (xdiff/xutils.c:159-171)
        // computes `complete = s && l[s-1] == '\n'` and only then accepts a CR in
        // front of it -- "do not ignore CR at the end of an incomplete line". So a
        // final line that gained a CR but no newline still differs, and stripping a
        // bare trailing CR here made `diff --quiet --ignore-cr-at-eol` report 0
        // where git reports 1.
        //
        // The terminator itself never counts: `xdl_recmatch()` accepts `a` against `a\n`,
        // and `xdl_hash_record_with_whitespace()` stops ahead of the newline.
        Whitespace::IgnoreCrAtEol => match line.strip_suffix(b"\n") {
            Some(body) => body.strip_suffix(b"\r").unwrap_or(body).to_vec(),
            None => line.to_vec(),
        },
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
// rendering
// ---------------------------------------------------------------------------

fn mode_octal(k: Option<EntryKind>) -> String {
    match k {
        None => "000000".to_string(),
        Some(k) => mode_str(k).to_string(),
    }
}

fn mode_str(k: EntryKind) -> &'static str {
    std::str::from_utf8(k.as_octal_str()).unwrap_or("100644")
}

/// `--raw` and `--name-status` (`diff_flush_raw()`).
fn render_raw(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    delta: &Delta,
    fmt: u32,
    r: &Render,
    filled: Option<&Analysis>,
) {
    let status = status_char(delta);
    if fmt & F_NAME_STATUS == 0 {
        // `diff_flush_raw()` renders each side through `diff_aligned_abbrev()`
        // (diff.c:6421) → `diff_abbrev_oid()` (diff.c:4842) →
        // `repo_find_unique_abbrev()`. `--abbrev=<n>` is therefore a *floor*, not a
        // width: an id that shares its first `n` hex characters with another object
        // in the database is widened until it does not. The all-zero name is not in
        // the database, so it has nothing to widen against and stays `n` wide.
        // …and then through `diff_aligned_abbrev()`'s own dot padding, which
        // `GIT_PRINT_SHA1_ELLIPSIS=yes` turns on for the raw format alone.
        let abbrev = |id: &ObjectId| crate::abbrev::aligned_abbrev(repo, id, r.raw_abbrev);
        let null = abbrev(&r.hash_kind.null());
        // `diff_fill_oid_info()` (diff.c:4014) hashes a filespec that has no id of
        // its own with `index_path()`, leaving the real object name behind in
        // `p->one->oid`/`p->two->oid`. Only `run_diff()` calls it, so the raw format
        // sees a filled id exactly when `diff_from_contents` made it render each pair
        // through the patch machinery first — which is why `git diff -w --raw` prints
        // a worktree side's real name and plain `git diff --raw` prints all-zero.
        let hashed = |side: fn(&Analysis) -> ObjectId| {
            filled
                .map(side)
                .filter(|id| !id.is_null())
                .map(|id| abbrev(&id))
        };
        let old_hash = match (delta.old, delta.old_worktree) {
            (None, _) => null.clone(),
            (Some((id, _)), false) => abbrev(&id),
            // A worktree pre-image has no id of its own, which git reports as
            // all-zero — unless the side kept a printable one (`hash_filespec()`, or
            // a submodule sitting where the index says).
            (Some(_), true) => match delta.old_raw_id {
                Some(id) => abbrev(&id),
                None => hashed(|an| an.old_id).unwrap_or_else(|| null.clone()),
            },
        };
        // Worktree content has no object id yet, which git reports as all-zero —
        // unless rename detection already hashed it (`hash_filespec()`).
        let new_hash = match (&delta.new, delta.unmerged) {
            (NewSide::Blob(id, _), false) => abbrev(&id),
            (NewSide::Worktree(k), false) => match delta.new_id {
                Some(id) => abbrev(&id),
                // A gitlink never goes through the blob platform, so the analysis
                // has no hash of the worktree to offer for one.
                None if *k == EntryKind::Commit => null,
                None => hashed(|an| an.new_id).unwrap_or(null),
            },
            // `diff_unmerge()`'s pair is never filled by `diff_fill_oid_info()`, but
            // as a rename destination `hash_filespec()` gave its worktree side an id.
            (NewSide::Worktree(_), true) => delta.new_id.map_or(null, |id| abbrev(&id)),
            _ => null,
        };
        push_str(out, ":");
        push_str(out, &mode_octal(delta.old.map(|(_, k)| k)));
        push_str(out, " ");
        push_str(out, &mode_octal(delta.new_kind()));
        push_str(out, " ");
        push_str(out, &old_hash);
        push_str(out, " ");
        push_str(out, &new_hash);
        push_str(out, " ");
    }
    out.push(status);
    // `diff_flush_raw()`: a scored pair prints its similarity as three digits right
    // after the status letter (`R100`, `C085`, `M090` for a `-B` rewrite).
    if delta.score != 0 {
        push_str(out, &format!("{:03}", diffcore_rename::similarity_index(delta.score)));
    }
    // `-z`: the field / record separators become NUL and paths are not C-quoted.
    out.push(if r.z { 0 } else { b'\t' });
    // A rename/copy prints both names, source first, separated like any other field.
    if matches!(status, b'R' | b'C') {
        out.extend_from_slice(&name_field(delta.old_path(), r.z));
        out.push(if r.z { 0 } else { b'\t' });
        out.extend_from_slice(&name_field(&delta.path, r.z));
    } else {
        // ```c
        //         name_a = p->one->mode ? p->one->path : p->two->path;
        // ```
        //
        // (diff.c:5859) — the pre-image's name whenever it has one, which differs
        // from the post-image's only for a `git diff <blob> <blob>` pair.
        let name = match delta.old {
            Some(_) => delta.old_path(),
            None => &delta.path,
        };
        out.extend_from_slice(&name_field(name, r.z));
    }
    out.push(if r.z { 0 } else { b'\n' });
}

/// A path as a `--raw`/`--name-*` field: raw bytes under `-z`, otherwise C-quoted.
fn name_field(path: &BString, z: bool) -> Vec<u8> {
    if z {
        path.as_slice().to_vec()
    } else {
        quoted_name(path)
    }
}

/// `--summary` (`show_summary()` / `diff_summary_line()`): creation, deletion and
/// mode-change lines, one per delta in queue order.
fn render_summary(out: &mut Vec<u8>, deltas: &[Delta]) {
    for d in deltas {
        // `diff_summary()` switches on `p->status` (diff.c:6784), and an unmerged
        // pair's `U` lands in the default arm below — where a pair that took a rename
        // source carries that score.
        // `show_rename_copy()`: `<verb> <pprint'd names> (<n>%)`, then the mode change
        // line without a name.
        if d.renamed() {
            push_str(out, if d.status == b'C' { " copy " } else { " rename " });
            out.extend_from_slice(&pprint_rename(d.full_old_path(), d.full_path()));
            push_str(
                out,
                &format!(" ({}%)\n", diffcore_rename::similarity_index(d.score)),
            );
            summary_mode_change(out, d, false);
            continue;
        }
        match (d.old, d.new_kind()) {
            (None, Some(nk)) if !d.unmerged => {
                push_str(out, " create mode ");
                push_str(out, mode_str(nk));
                out.push(b' ');
                out.extend_from_slice(&quoted_name(d.full_path()));
                out.push(b'\n');
            }
            (Some((_, ok)), None) if !d.unmerged => {
                push_str(out, " delete mode ");
                push_str(out, mode_str(ok));
                out.push(b' ');
                out.extend_from_slice(&quoted_name(d.full_path()));
                out.push(b'\n');
            }
            _ => {
                // `diff_summary()`'s default arm: a `-B` rewrite prints its own line
                // and suppresses the name on the mode-change line that follows.
                if d.score != 0 {
                    push_str(out, " rewrite ");
                    out.extend_from_slice(&quoted_name(d.full_path()));
                    push_str(
                        out,
                        &format!(" ({}%)\n", diffcore_rename::similarity_index(d.score)),
                    );
                }
                summary_mode_change(out, d, d.score == 0);
            }
        }
    }
}

/// `show_mode_change()`: the ` mode change <old> => <new>` line, with the path only
/// when `show_name` (a plain modification; rename/copy/rewrite omit it).
fn summary_mode_change(out: &mut Vec<u8>, d: &Delta, show_name: bool) {
    let (Some((_, ok)), Some(nk)) = (d.old, d.new_kind()) else {
        return;
    };
    if ok == nk {
        return;
    }
    push_str(out, " mode change ");
    push_str(out, mode_str(ok));
    push_str(out, " => ");
    push_str(out, mode_str(nk));
    if show_name {
        out.push(b' ');
        out.extend_from_slice(&quoted_name(d.full_path()));
    }
    out.push(b'\n');
}

pub(crate) use super::diff_pairs::pprint_rename;

/// `--name-status` letter for a delta. `diff_resolve_rename_copy()` has already
/// decided it whenever the diffcore rename pass ran; otherwise derive it here.
fn status_char(d: &Delta) -> u8 {
    if d.unmerged {
        return b'U';
    }
    if d.status != 0 {
        return d.status;
    }
    match (&d.old, &d.new) {
        (None, _) => b'A',
        (_, NewSide::Absent) => b'D',
        // `diff_resolve_rename_copy()` (diff.c:6680) tests `DIFF_PAIR_TYPE_CHANGED`
        // ahead of every rename and modification verdict, and that macro
        // (diffcore.h:142-143) compares only the `S_IFMT` halves of the two modes.
        // A regular file replaced by a symlink or a gitlink — or the reverse — is
        // therefore `T`, while `100644` becoming `100755` stays `M`.
        _ => {
            let class = |k: EntryKind| match k {
                EntryKind::Blob | EntryKind::BlobExecutable => 0o100_000,
                EntryKind::Link => 0o120_000,
                EntryKind::Commit => 0o160_000,
                EntryKind::Tree => 0o040_000,
            };
            match (d.old, d.new_kind()) {
                (Some((_, ok)), Some(nk)) if class(ok) != class(nk) => b'T',
                _ => b'M',
            }
        }
    }
}

/// The pairs the diffstat formats actually see.
///
/// `builtin_diffstat()` (diff.c:3882) throws an entry away again right after running
/// xdiff when the pair is a plain modification, both sides are present with the same
/// mode, and the comparison produced no changed line — "omit diffstats of modified
/// files where nothing changed", which is what a whitespace-ignoring option leaves
/// behind. With the entry gone, `--stat`, `--numstat` and `--shortstat` print nothing
/// at all rather than a `| 0` row plus a `1 file changed` summary.
///
/// The drop sits inside `builtin_diffstat()`'s `may_differ` arm, so it never applies
/// when the two ids are equal: a dirty submodule (same commit on both sides) keeps
/// its `0\t0\t<path>` row, and so does a pure mode change.
fn diffstat_pairs<'a>(deltas: &'a [Delta], analyses: &'a [Analysis]) -> Vec<(&'a Delta, &'a Analysis)> {
    deltas
        .iter()
        .zip(analyses)
        .filter(|(d, an)| {
            if d.unmerged || an.binary || d.complete_rewrite() {
                return true;
            }
            let (Some((_, old_kind)), Some(new_kind)) = (d.old, d.new_kind()) else {
                return true;
            };
            // `!(one->oid_valid && two->oid_valid && oideq(&one->oid, &two->oid))`
            // (diff.c:4189-4190): a side with no id of its own (worktree content) can
            // always differ, even when hashing it would give the other side's id —
            // the stat-dirty pair `diff.autoRefreshIndex=false` keeps in the queue.
            // [`Delta::new_id`] / [`Delta::old_raw_id`] are the ids such a side does
            // carry: a gitlink still at its recorded commit, a hashed rename candidate.
            let worktree_side = (d.old_worktree && d.old_raw_id.is_none())
                || (matches!(d.new, NewSide::Worktree(_)) && d.new_id.is_none());
            let may_differ = worktree_side || an.old_id != an.new_id;
            let dropped = may_differ
                && status_char(d) == b'M'
                && an.added == 0
                && an.deleted == 0
                && old_kind == new_kind;
            !dropped
        })
        .collect()
}

/// `--numstat` (`show_numstat()`).
///
/// A rename/copy prints the `pprint_rename`d name in the newline-terminated form and
/// the two raw names, each NUL-terminated and preceded by an extra NUL, under `-z`.
fn render_numstat(out: &mut Vec<u8>, pairs: &[(&Delta, &Analysis)], z: bool) {
    for (d, an) in pairs.iter().copied() {
        // An unmerged row keeps the full `p->one->path` (diff.c:5071-5075); it has one name.
        let path = if d.unmerged { d.full_old_path() } else { &d.path };
        let two_names = !d.unmerged && d.two_names();
        if an.binary {
            push_str(out, "-\t-\t");
        } else {
            push_str(out, &format!("{}\t{}\t", an.added, an.deleted));
        }
        if z {
            if two_names {
                out.push(0);
                out.extend_from_slice(d.old_path());
                out.push(0);
            }
            out.extend_from_slice(path);
            out.push(0);
        } else {
            if two_names {
                out.extend_from_slice(&pprint_rename(d.old_path(), path));
            } else {
                out.extend_from_slice(&quoted_name(path));
            }
            out.push(b'\n');
        }
    }
}

/// The rows [`super::diffstat::show_stats`] renders, built from the pairs that
/// survived `compute_diffstat()`.
fn stat_rows(pairs: &[(&Delta, &Analysis)], compact: bool) -> Vec<diffstat::StatFile> {
    pairs
        .iter()
        .copied()
        .map(|(d, an)| diffstat::StatFile {
            print_name: stat_display_name(d, compact),
            added: u64::from(an.added),
            deleted: u64::from(an.deleted),
            binary: an.binary,
            is_unmerged: d.unmerged,
        })
        .collect()
}

/// Whether `flag` is one of the four `--stat-*` geometry options.
///
/// Each is an `OPT_CALLBACK_F` with a required argument (diff.c:6100-6111), so
/// parse-options accepts both the glued `--opt=<n>` and the separated `--opt <n>`
/// spelling; only the glued one used to be recognised here.
pub(crate) fn is_stat_width_flag(flag: &str) -> bool {
    matches!(flag, "--stat-width" | "--stat-name-width" | "--stat-graph-width" | "--stat-count")
}

/// The `StatWidths` slot a `--stat-*` flag writes.
pub(crate) fn stat_width_slot_of<'a>(sw: &'a mut StatWidths, flag: &str) -> Option<&'a mut i64> {
    match flag {
        "--stat-width" => Some(&mut sw.width),
        "--stat-name-width" => Some(&mut sw.name_width),
        "--stat-graph-width" => Some(&mut sw.graph_width),
        "--stat-count" => Some(&mut sw.count),
        _ => None,
    }
}



/// `get_compact_summary()`: the parenthesized annotation `--compact-summary`
/// appends to a diffstat name. Mirrors `diff.c`'s status/mode ladder, in order:
/// creation (`new`/`new +x`/`new +l`), deletion (`gone`), then the symlink and
/// executable-bit mode transitions. Returns `None` when no annotation applies
/// (a content-only modification) so the name is printed bare.
fn compact_comment(d: &Delta) -> Option<&'static str> {
    // git computes the annotation from `p->one`/`p->two`; an unmerged pair has no
    // usable filespec modes here, so it carries no comment.
    if d.unmerged {
        return None;
    }
    compact_comment_for_kinds(d.old.map(|(_, k)| k), d.new_kind())
}

/// The same annotation from the two sides' entry kinds alone, which is all
/// `fill_print_name()` reads. Shared with the history commands, whose change
/// records carry raw mode words rather than a [`Delta`].
pub(crate) fn compact_comment_for_modes(old: Option<u32>, new: Option<u32>) -> Option<&'static str> {
    compact_comment_for_kinds(old.map(kind_of_mode), new.map(kind_of_mode))
}

/// `S_ISLNK`/`S_IXUSR` on a raw mode word, in the terms the comment is phrased in.
fn kind_of_mode(mode: u32) -> EntryKind {
    match mode & 0o170000 {
        0o120000 => EntryKind::Link,
        0o160000 => EntryKind::Commit,
        _ if mode & 0o111 != 0 => EntryKind::BlobExecutable,
        _ => EntryKind::Blob,
    }
}

fn compact_comment_for_kinds(
    old: Option<EntryKind>,
    new: Option<EntryKind>,
) -> Option<&'static str> {
    // DIFF_STATUS_ADDED.
    if old.is_none() {
        return Some(match new {
            Some(EntryKind::Link) => "new +l",
            Some(EntryKind::BlobExecutable) => "new +x",
            _ => "new",
        });
    }
    // DIFF_STATUS_DELETED.
    if new.is_none() {
        return Some("gone");
    }
    let (ok, nk) = (old.expect("old present"), new.expect("new present"));
    let old_link = ok == EntryKind::Link;
    let new_link = nk == EntryKind::Link;
    if old_link && !new_link {
        Some("mode -l")
    } else if !old_link && new_link {
        Some("mode +l")
    } else if ok == EntryKind::Blob && nk == EntryKind::BlobExecutable {
        Some("mode +x")
    } else if ok == EntryKind::BlobExecutable && nk == EntryKind::Blob {
        Some("mode -x")
    } else {
        None
    }
}

/// The diffstat display name: the C-quoted path, plus the `--compact-summary`
/// annotation ` (<comment>)` when one applies (`fill_print_name()`).
fn stat_display_name(d: &Delta, compact: bool) -> Vec<u8> {
    // `run_diffstat()` hands an unmerged pair to `builtin_diffstat()` before
    // `strip_prefix()` (diff.c:5071-5075), and `get_compact_summary()` finds no
    // status or mode change on its two empty filespecs.
    if d.unmerged {
        return quoted_name(d.full_old_path());
    }
    // `fill_print_name()`: a pair with two names shows the compressed `pfx{a => b}sfx`
    // form. `diffstat_add()` decides that from the paths, not from the status — see
    // [`Delta::two_names`].
    let mut name = if d.two_names() {
        pprint_rename(d.old_path(), &d.path)
    } else {
        quoted_name(&d.path)
    };
    if compact {
        if let Some(c) = compact_comment(d) {
            name.push(b' ');
            name.push(b'(');
            name.extend_from_slice(c.as_bytes());
            name.push(b')');
        }
    }
    name
}


/// `builtin_diff()`'s two submodule branches (diff.c:3870): under `--submodule=log`
/// the pair renders as `show_submodule_diff_summary()`, and under `--submodule=diff`
/// as the shared header followed by the submodule's own diff.
///
/// The bytes are written already painted — git emits them through
/// `diff_emit_submodule_*()`, which never passes them to `fn_out_consume()`.
fn render_submodule(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    delta: &Delta,
    format: SubmoduleFormat,
    abbrev: usize,
    colors: &diff_color::DiffColors,
    r: &Render,
) {
    let null = r.hash_kind.null();
    // `p->one->oid` / `p->two->oid`: the null id stands for the side that is absent.
    let one = delta.old.map(|(id, _)| id).unwrap_or(null);
    let two = match delta.new {
        NewSide::Blob(id, _) => id,
        NewSide::Worktree(_) => delta.new_commit.unwrap_or(null),
        NewSide::Absent => null,
    };
    let path = delta.old_path();
    if format == SubmoduleFormat::Log {
        super::diff_pairs::show_submodule_diff_summary(
            out,
            repo,
            path,
            &one,
            &two,
            delta.dirty_submodule,
            abbrev,
            colors,
        );
        return;
    }
    submodule_inline_section(
        out,
        repo,
        path,
        &one,
        &two,
        delta.dirty_submodule,
        abbrev,
        colors,
        &r.src_prefix,
        &r.dst_prefix,
        r.hash_kind,
    );
}

/// `show_submodule_inline_diff()` (submodule.c:640) whole: the shared
/// `Submodule <path> <a>..<b>` header, then the submodule's own diff beneath it.
///
/// Split out from [`render_submodule`] so [`super::diff_pairs`] — and through it
/// `diff-tree`, `log -p` and `show` — reaches the same implementation instead of
/// growing a second one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn submodule_inline_section(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    path: &BString,
    one: &ObjectId,
    two: &ObjectId,
    dirty: u8,
    abbrev: usize,
    colors: &diff_color::DiffColors,
    src_prefix: &[u8],
    dst_prefix: &[u8],
    hash_kind: gix::hash::Kind,
) {
    let hdr = super::diff_pairs::show_submodule_header(out, repo, path, one, two, dirty, abbrev);
    // "We need a valid left and right commit to display a difference."
    if !(hdr.left.is_some() || one.is_null()) || !(hdr.right.is_some() || two.is_null()) {
        return;
    }
    match submodule_inline_diff(
        repo, path, &hdr, one, two, dirty, colors, src_prefix, dst_prefix, hash_kind,
    ) {
        Some(text) => out.extend_from_slice(&text),
        // `diff_emit_submodule_error()`: the child could not be started, or it
        // failed once it had.
        None => out.extend_from_slice(b"(diff failed)\n"),
    }
}

/// `show_submodule_inline_diff()`'s child process (submodule.c:654): a whole second
/// `diff --submodule=diff` run *inside* the submodule, with the gitlink path glued
/// onto both prefixes so every file it names is reachable from the superproject.
/// git spawns `git`; this spawns the running binary, which answers the same options.
#[allow(clippy::too_many_arguments)]
fn submodule_inline_diff(
    repo: &gix::Repository,
    path: &BString,
    hdr: &super::diff_pairs::SubmoduleHeader,
    one: &ObjectId,
    two: &ObjectId,
    dirty: u8,
    colors: &diff_color::DiffColors,
    src_prefix: &[u8],
    dst_prefix: &[u8],
    hash_kind: gix::hash::Kind,
) -> Option<Vec<u8>> {
    let empty_tree = gix::ObjectId::empty_tree(hash_kind);
    let old_oid = if hdr.left.is_some() { *one } else { empty_tree };
    let new_oid = if hdr.right.is_some() { *two } else { empty_tree };

    let workdir = repo.workdir()?;
    let dir = workdir.join(gix::path::from_bstr(path.as_bstr()).as_ref());
    let exe = crate::hosted::git_exe().ok()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("diff").arg("--submodule=diff");
    cmd.arg(format!(
        "--color={}",
        if colors.enabled() { "always" } else { "never" }
    ));
    // `-R` swaps which prefix each side is given; every other option keeps them.
    let (src, dst) = (src_prefix, dst_prefix);
    let prefix = |lead: &str, base: &[u8]| -> std::ffi::OsString {
        let mut v = lead.as_bytes().to_vec();
        v.extend_from_slice(base);
        v.extend_from_slice(path);
        v.push(b'/');
        gix::path::from_byte_slice(&v).as_os_str().to_owned()
    };
    cmd.arg(prefix("--src-prefix=", src));
    cmd.arg(prefix("--dst-prefix=", dst));
    cmd.arg(old_oid.to_hex().to_string());
    // "If the submodule has modified content, we will diff against the work tree" —
    // so the second revision is left off and the child compares against its own
    // worktree instead.
    if dirty & super::diff_pairs::DIRTY_SUBMODULE_MODIFIED == 0 {
        cmd.arg(new_oid.to_hex().to_string());
    }
    if !dir.is_dir() {
        // `prepare_submodule_repo_env()`'s fallback to an absorbed git dir.
        let sub = hdr.sub.as_ref()?;
        cmd.current_dir(sub.git_dir());
        cmd.env("GIT_DIR", ".").env("GIT_WORK_TREE", ".");
    } else {
        cmd.current_dir(&dir);
        // `prepare_submodule_repo_env()`: the superproject's repository variables
        // must not leak into the child.
        cmd.env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .env_remove("GIT_PREFIX")
            .env_remove("GIT_COMMON_DIR");
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(out.stdout)
}

/// `diff_flush_patch_quietly()` (diff.c:6566): render the pair with the output
/// thrown away and report only whether it had anything to say. `scratch` is the
/// caller's reusable buffer — nothing in it is ever printed.
///
/// A submodule pair reports a change without rendering: `builtin_diff()`'s two
/// submodule branches set `o->found_changes` before writing a single byte.
#[allow(clippy::too_many_arguments)]
fn pair_reports_change(
    scratch: &mut Vec<u8>,
    repo: &gix::Repository,
    delta: &Delta,
    an: &Analysis,
    r: &Render,
    submodule_format: SubmoduleFormat,
) -> Result<bool> {
    if !delta.unmerged && submodule_format != SubmoduleFormat::Short && delta.is_submodule_pair() {
        return Ok(true);
    }
    scratch.clear();
    render_patch(scratch, repo, delta, an, r)?;
    Ok(!scratch.is_empty())
}

/// Render one delta as a `git diff` file section into `out`.
fn render_patch(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    delta: &Delta,
    an: &Analysis,
    r: &Render,
) -> Result<()> {
    if delta.unmerged {
        render_unmerged(out, delta);
        return Ok(());
    }

    // The `index` line honors `--abbrev` / `--full-index`. `fill_metainfo()` also
    // widens it to the full name under `--binary`, but only for a pair that really
    // is binary — text pairs in the same run keep the normal abbreviation.
    let hlen = if r.full_index || (r.binary && an.binary) {
        r.hash_kind.len_in_hex()
    } else {
        r.abbrev
    };
    // `fill_metainfo()` (diff.c:4929-4930) renders both sides with
    // `diff_abbrev_oid()`, so the `index` line widens past `--abbrev=<n>` on a
    // colliding prefix exactly as `--raw` does.
    let abbrev = |id: &ObjectId| crate::abbrev::unique_abbrev(repo, id, hlen);
    let null_hash = abbrev(&r.hash_kind.null());
    let old_hash = if delta.old.is_some() {
        abbrev(&an.old_id)
    } else {
        null_hash.clone()
    };
    let new_hash = if matches!(delta.new, NewSide::Absent) {
        null_hash.clone()
    } else {
        abbrev(&an.new_id)
    };
    let content_differs = old_hash != new_hash;
    let new_kind = delta.new_kind();

    // `builtin_diff()` builds the header into a strbuf and hands it to
    // `fn_out_consume()` (diff.c:2364), which emits it only when the first hunk line
    // goes out. `must_show_header` is what forces it out early: `fill_metainfo()`
    // (diff.c:4491) sets it for a copy, a rename and a `-B` rewrite, and
    // `builtin_diff()` itself for a creation (diff.c:3613), a deletion (diff.c:3620)
    // and a mode change (diff.c:3627). A plain modification whose comparison found
    // nothing — the usual result of `-w`/`-b` on a whitespace-only edit — therefore
    // prints no `diff --git` line at all.
    let must_show = must_show_header(delta)
        || an.hunks.is_some()
        // The binary arm prints `Binary files ... differ` and its header with it,
        // but only once the two sides are known to differ (diff.c:3672).
        || (an.binary && content_differs);
    if !must_show {
        return Ok(());
    }

    push_str(out, "diff --git ");
    out.extend_from_slice(&quote_two(&r.src_prefix, delta.old_path(), &r.dst_prefix, &delta.path));
    out.push(b'\n');

    // File-creation / deletion / mode-change lines.
    match (delta.old, new_kind) {
        (None, Some(nk)) => {
            push_str(out, "new file mode ");
            push_str(out, mode_str(nk));
            out.push(b'\n');
        }
        (Some((_, ok)), None) => {
            push_str(out, "deleted file mode ");
            push_str(out, mode_str(ok));
            out.push(b'\n');
        }
        (Some((_, ok)), Some(nk)) if ok != nk => {
            push_str(out, "old mode ");
            push_str(out, mode_str(ok));
            push_str(out, "\nnew mode ");
            push_str(out, mode_str(nk));
            out.push(b'\n');
        }
        _ => {}
    }

    // `fill_metainfo()`: the rename/copy or dissimilarity header, emitted between the
    // mode lines and the `index` line.
    if delta.renamed() {
        let verb = if delta.status == b'C' { "copy" } else { "rename" };
        push_str(
            out,
            &format!(
                "similarity index {}%\n{verb} from ",
                diffcore_rename::similarity_index(delta.score)
            ),
        );
        out.extend_from_slice(&quoted_name(delta.old_path()));
        push_str(out, &format!("\n{verb} to "));
        out.extend_from_slice(&quoted_name(&delta.path));
        out.push(b'\n');
    } else if delta.complete_rewrite() {
        push_str(
            out,
            &format!(
                "dissimilarity index {}%\n",
                diffcore_rename::similarity_index(delta.score)
            ),
        );
    }

    // The `index <old>..<new>[ <mode>]` line only appears when content differs.
    if content_differs {
        push_str(out, "index ");
        push_str(out, &old_hash);
        push_str(out, "..");
        push_str(out, &new_hash);
        // Trailing mode only for an unchanged-mode modification (not add/delete/mode-change).
        if let (Some((_, ok)), Some(nk)) = (delta.old, new_kind) {
            if ok == nk {
                out.push(b' ');
                push_str(out, mode_str(nk));
            }
        }
        out.push(b'\n');
    }

    let old_label = if delta.old.is_some() {
        quote_one(&r.src_prefix, delta.old_path())
    } else {
        b"/dev/null".to_vec()
    };
    let new_label = if matches!(delta.new, NewSide::Absent) {
        b"/dev/null".to_vec()
    } else {
        quote_one(&r.dst_prefix, &delta.path)
    };

    // `builtin_diff()` (diff.c:3596):
    //
    // ```c
    // if (o->flags.irreversible_delete && lbl[1][0] == '/') {
    //         emit_diff_symbol(o, DIFF_SYMBOL_HEADER, header.buf, header.len, 0);
    //         ...
    //         goto free_ab_and_return;
    // }
    // ```
    //
    // The test is on the *label*, so it is a deletion — the post-image is
    // `/dev/null` — and the jump lands past the binary arm as well as past the hunks.
    if r.irreversible_delete && matches!(delta.new, NewSide::Absent) {
        return Ok(());
    }

    if an.binary && !r.text {
        match (r.binary, &an.images) {
            // Equal sides end at the header (diff.c:3950-3956, :3971-3977).
            _ if !content_differs => {}
            // `emit_binary_diff()`: no `---`/`+++` pair, just the payload.
            (true, Some((one, two))) => super::binary_patch::emit(
                out,
                one,
                two,
                super::binary_patch::loose_compression_level(repo),
            ),
            _ => {
                push_str(out, "Binary files ");
                out.extend_from_slice(&old_label);
                push_str(out, " and ");
                out.extend_from_slice(&new_label);
                push_str(out, " differ\n");
            }
        }
    } else if let Some(hunks) = &an.hunks {
        emit_file_line(out, b"--- ", &old_label);
        emit_file_line(out, b"+++ ", &new_label);
        write_hunks(out, hunks, r.indicators);
    }
    Ok(())
}

/// Write a rendered hunk body, substituting each line's leading marker with the
/// configured `--output-indicator-*` character.
///
/// `emit_line_ws_markup()` (diff.c:1369) reads `o->output_indicators[sign_index]`
/// at the moment a line is written, so the substitution belongs here rather than in
/// the hunk builder: `--check`, `-S`/`-G` and the stat formats all walk the same
/// stored hunk text and need git's canonical markers. `@@` headers and
/// `\ No newline at end of file` start with bytes no indicator slot owns and are
/// copied through. The default triple is a straight copy.
fn write_hunks(out: &mut Vec<u8>, hunks: &[u8], indicators: (u8, u8, u8)) {
    let (ind_new, ind_old, ind_ctx) = indicators;
    if (ind_new, ind_old, ind_ctx) == (b'+', b'-', b' ') {
        out.extend_from_slice(hunks);
        return;
    }
    for line in hunks.split_inclusive(|&b| b == b'\n') {
        match line.first() {
            Some(b' ') => push_indicator(out, ind_ctx),
            Some(b'-') => push_indicator(out, ind_old),
            Some(b'+') => push_indicator(out, ind_new),
            _ => {
                out.extend_from_slice(line);
                continue;
            }
        }
        out.extend_from_slice(&line[1..]);
    }
}

/// `emit_line_0()` writes the sign only when it is non-zero, which is how
/// `--output-indicator-new=` (an empty value) drops the marker entirely —
/// `diff_opt_char()` (diff.c:5602) stores `arg[0]`, and for an empty argument that
/// is the NUL terminator.
fn push_indicator(out: &mut Vec<u8>, sign: u8) {
    if sign != 0 {
        out.push(sign);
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

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

/// `diff.suppressBlankEmpty`: git's `fn_out_consume()` rewrites any single emitted
/// line that is exactly `" \n"` — an empty *context* line — to `"\n"` before it is
/// written (its check is `len == 2 && line[0] == ' ' && line[1] == '\n'`). Blank
/// added/removed lines (`"+\n"`/`"-\n"`) and a context line whose content is one
/// space (`"  \n"`, 3 bytes) never match, so a line-oriented pass that drops the
/// leading space of every standalone `" \n"` line reproduces it byte-for-byte.
pub(crate) fn suppress_blank_empty(out: Vec<u8>, on: bool) -> Vec<u8> {
    if !on || out.is_empty() {
        return out;
    }
    let mut res = Vec::with_capacity(out.len());
    let mut line_start = 0;
    for i in 0..out.len() {
        if out[i] == b'\n' {
            let line = &out[line_start..=i];
            if line == b" \n" {
                res.push(b'\n');
            } else {
                res.extend_from_slice(line);
            }
            line_start = i + 1;
        }
    }
    // A trailing line without a terminator cannot be `" \n"`; copy it verbatim.
    res.extend_from_slice(&out[line_start..]);
    res
}

/// `--line-prefix`: git's `emit_line_0()` writes `diff_line_prefix(o)` before every
/// emitted line, so prepending `prefix` at the buffer start and after each interior
/// newline reproduces it byte-for-byte for the newline-terminated formats (patch,
/// stat, summary, raw/name without `-z`). An empty buffer stays empty (git emits
/// nothing at all on a clean tree), and a trailing newline is not followed by a
/// dangling prefixed empty line.
pub(crate) fn apply_line_prefix(out: Vec<u8>, prefix: &[u8]) -> Vec<u8> {
    apply_line_prefix_except(out, prefix, &[])
}

/// [`apply_line_prefix`], leaving the half-open byte ranges in `verbatim` untouched.
///
/// An external diff driver writes to git's own output descriptor, so `emit_line()`
/// never sees its bytes and `diff_line_prefix()` never reaches them. This port
/// captures that output through a pipe and splices it into the same buffer as
/// everything else, so the spans it occupies have to be marked and skipped here.
/// `verbatim` is in ascending order and does not overlap.
pub(crate) fn apply_line_prefix_except(
    out: Vec<u8>,
    prefix: &[u8],
    verbatim: &[(usize, usize)],
) -> Vec<u8> {
    if prefix.is_empty() || out.is_empty() {
        return out;
    }
    let mut res = Vec::with_capacity(out.len() + prefix.len() * 2);
    let mut at_line_start = true;
    let mut spans = verbatim.iter().peekable();
    for (i, &b) in out.iter().enumerate() {
        while spans.peek().is_some_and(|(_, end)| *end <= i) {
            spans.next();
        }
        let inside = spans.peek().is_some_and(|(start, end)| i >= *start && i < *end);
        if at_line_start && !inside {
            res.extend_from_slice(prefix);
        }
        res.push(b);
        // A span always ends on a record boundary, so the byte after it starts a line.
        at_line_start = b == b'\n';
    }
    res
}

// ---------------------------------------------------------------------------
// path quoting (quote.c)
// ---------------------------------------------------------------------------

pub(super) use crate::quote::quoted_name;

/// `name_a += (*name_a == '/')` (diff.c:1899-1900 in `builtin_diff()`, and again at
/// diff.c:3899-3900 where the `diff --git` pair is built): exactly one leading
/// slash comes off the name before the `a/` / `b/` prefix goes on. An index path
/// never starts with `/`, so this only bites when the name came from the file
/// system — but git applies it to every name it prefixes, and so does this.
fn strip_one_leading_slash(path: &BString) -> &[u8] {
    let bytes = path.as_slice();
    match bytes.first() {
        Some(b'/') => &bytes[1..],
        _ => bytes,
    }
}

/// `quote_two_c_style()` for a single prefixed name (the `---`/`+++` lines).
fn quote_one(prefix: &[u8], path: &BString) -> Vec<u8> {
    crate::quote::quote_two_c_style(prefix, strip_one_leading_slash(path))
}

/// The `diff --git <a> <b>` name pair.
fn quote_two(pa: &[u8], a: &BString, pb: &[u8], b: &BString) -> Vec<u8> {
    let mut out = quote_one(pa, a);
    out.push(b' ');
    out.extend_from_slice(&quote_one(pb, b));
    out
}

// ---------------------------------------------------------------------------
// combined ("--cc") diff for unmerged worktree paths
// ---------------------------------------------------------------------------

/// `opt->xdl_opts` as `combine_diff()` hands it to xdiff and to `coalesce_lines()`
/// (combine-diff.c:442, :471-473).
#[derive(Clone, Copy)]
pub(crate) struct CombinedXdl {
    pub(crate) ws: Whitespace,
    pub(crate) algorithm: gix::diff::blob::Algorithm,
    pub(crate) indent_heuristic: bool,
    pub(crate) blank_lines: bool,
}

impl Default for CombinedXdl {
    fn default() -> Self {
        CombinedXdl {
            ws: Whitespace::Keep,
            algorithm: gix::diff::blob::Algorithm::Myers,
            indent_heuristic: true,
            blank_lines: false,
        }
    }
}

/// `match_string_spaces()` (combine-diff.c:139-177).
fn match_string_spaces(one: &[u8], two: &[u8], ws: Whitespace) -> bool {
    use super::remote_fd::is_git_space;
    let trim = |line: &[u8]| line.iter().rposition(|b| !is_git_space(*b)).map_or(0, |i| i + 1);
    let (mut a, mut b) = match ws {
        Whitespace::Keep => (one.len(), two.len()),
        _ => (trim(one), trim(two)),
    };
    if !matches!(ws, Whitespace::IgnoreAll | Whitespace::IgnoreChange) {
        return one[..a] == two[..b];
    }
    while a > 0 && b > 0 {
        a -= 1;
        b -= 1;
        if is_git_space(one[a]) || is_git_space(two[b]) {
            if ws == Whitespace::IgnoreChange && !(is_git_space(one[a]) && is_git_space(two[b])) {
                return false;
            }
            while a > 0 && is_git_space(one[a]) {
                a -= 1;
            }
            while b > 0 && is_git_space(two[b]) {
                b -= 1;
            }
        }
        if one[a] != two[b] {
            return false;
        }
    }
    if ws == Whitespace::IgnoreAll {
        a = trim(&one[..a]);
        b = trim(&two[..b]);
    }
    a == 0 && b == 0
}

/// One line that a parent had but the merge result does not.
struct LostLine {
    line: Vec<u8>,
    /// Bit `n` set means parent `n` lost this line.
    parent_map: u64,
}

/// One line of the merge result, plus everything the parents lost in front of it.
/// Mirrors `struct sline` in `combine-diff.c`.
#[derive(Default)]
pub(crate) struct SLine {
    /// The line content without its terminator. Empty for the two trailer slots.
    bol: Vec<u8>,
    lost: Vec<LostLine>,
    /// Lines lost by the parent currently being processed, before coalescing.
    plost: Vec<Vec<u8>>,
    /// Bits `0..num_parent` mark parents that lack this line; bit `num_parent`
    /// is `mark` and bit `num_parent + 1` is `no_pre_delete`.
    flag: u64,
    /// Per-parent line number this sline starts at, filled by `combine_diff()`.
    p_lno: Vec<u32>,
}

/// The two stages, `:2:` and `:3:`, an unmerged worktree path is diffed against
/// (diff-lib.c:211-215).
const NUM_PARENT: usize = 2;

/// Build the combined-diff `sline` table for any number of parents: the merge
/// result plus, for each parent, the lines that parent lost — coalesced and
/// numbered exactly as `show_patch_diff()`'s parent loop, `combine_diff()` and
/// `make_hunks()` do (combine-diff.c:1184-1204). Returns the table and the result
/// line count. Shared by the unmerged-worktree (`--cc`) and multi-revision paths.
pub(crate) fn build_combined_sline(
    result: &[u8],
    // Each parent's blob id and bytes.
    parents: &[(ObjectId, &[u8])],
    ctx: u32,
    dense: bool,
    xdl: CombinedXdl,
) -> (Vec<SLine>, usize) {
    // Result lines, terminators stripped; a trailing incomplete line still counts.
    let mut cnt = result.iter().filter(|b| **b == b'\n').count();
    if !result.is_empty() && *result.last().expect("non-empty") != b'\n' {
        cnt += 1;
    }
    let m = Marks::new(parents.len());
    let mut sline: Vec<SLine> = (0..cnt + 2)
        .map(|_| SLine {
            p_lno: vec![0; parents.len()],
            ..SLine::default()
        })
        .collect();
    for (i, line) in byte_lines(result).into_iter().enumerate() {
        let end = line.len() - usize::from(line.last() == Some(&b'\n'));
        sline[i].bol = line[..end].to_vec();
    }

    let result_lines = byte_lines(result);
    for (n, side) in parents.iter().enumerate() {
        // A parent whose blob an earlier parent already had takes that parent's
        // result through `reuse_combine_diff()` (combine-diff.c:1186-1193, 878-903)
        // instead of a diff of its own.
        if let Some(j) = parents[..n].iter().position(|p| p.0 == side.0) {
            reuse_combine_diff(&mut sline, cnt, n, j);
            continue;
        }
        let nmask = 1u64 << n;
        let before = byte_lines(side.1);
        let mut input: InternedInput<Vec<u8>> = InternedInput::default();
        input.update_before(before.iter().map(|l| normalize_line(l, xdl.ws)));
        input.update_after(result_lines.iter().map(|l| normalize_line(l, xdl.ws)));
        // `xecfg` is cleared (combine-diff.c:443), so `xdi_diff()` trims.
        input.trim_common_tail(side.1, result);
        let diff = super::diff_pairs::compute_compacted_anchored(
            xdl.algorithm,
            &input,
            &before,
            &result_lines,
            xdl.indent_heuristic,
            &[],
        );

        for hunk in diff.hunks() {
            // Without context `xdl_get_hunk()` (xdiff/xemit.c:46-98) drops every change
            // `xdl_mark_ignorable_lines()` marked.
            if xdl.blank_lines
                && before[hunk.before.start as usize..hunk.before.end as usize]
                    .iter()
                    .chain(&result_lines[hunk.after.start as usize..hunk.after.end as usize])
                    .all(|l| is_blank_record(l, xdl.ws))
            {
                continue;
            }
            // Removals hang off the result line that follows them, which for both
            // an empty and a non-empty "after" range is `after.start`.
            let bucket = hunk.after.start as usize;
            for i in hunk.before.clone() {
                let line = before[i as usize];
                let end = line.len() - usize::from(line.last() == Some(&b'\n'));
                sline[bucket].plost.push(line[..end].to_vec());
            }
            for i in hunk.after.clone() {
                sline[i as usize].flag |= nmask;
            }
        }

        // Assign per-parent line numbers, coalescing this parent's lost lines in.
        let mut p_lno: u32 = 1;
        // `lno` is compared against `cnt` and the range is narrower than `sline`;
        // faithful port of combine-diff.c, not a plain slice iteration.
        #[allow(clippy::needless_range_loop)]
        for lno in 0..=cnt {
            sline[lno].p_lno[n] = p_lno;
            let fresh = std::mem::take(&mut sline[lno].plost);
            coalesce_lines(&mut sline[lno].lost, fresh, n, xdl.ws);
            for ll in &sline[lno].lost {
                if ll.parent_map & nmask != 0 {
                    p_lno += 1;
                }
            }
            if lno < cnt && sline[lno].flag & nmask == 0 {
                p_lno += 1;
            }
        }
        sline[cnt + 1].p_lno[n] = p_lno;
    }

    make_hunks(m, &mut sline, cnt, ctx, dense);
    (sline, cnt)
}

/// `reuse_combine_diff()` (combine-diff.c:878-903): parent `i` holds the same blob
/// as parent `j`, already examined, so every line parent `j` lacks or lost parent
/// `i` lacks or lost too, at the same per-parent line numbers.
fn reuse_combine_diff(sline: &mut [SLine], cnt: usize, i: usize, j: usize) {
    let (imask, jmask) = (1u64 << i, 1u64 << j);
    for sl in sline.iter_mut().take(cnt + 1) {
        sl.p_lno[i] = sl.p_lno[j];
        for ll in sl.lost.iter_mut() {
            if ll.parent_map & jmask != 0 {
                ll.parent_map |= imask;
            }
        }
        if sl.flag & jmask != 0 {
            sl.flag |= imask;
        }
    }
    // "the overall size of the file (sline[cnt])".
    sline[cnt + 1].p_lno[i] = sline[cnt + 1].p_lno[j];
}

/// `true` if any result line survived dense filtering, i.e. the combined diff has
/// at least one hunk to emit for this path.
fn sline_has_marks(m: Marks, sline: &[SLine], cnt: usize) -> bool {
    sline.iter().take(cnt + 1).any(|s| s.flag & m.mark != 0)
}

/// The file path a tree-to-tree change touches, or `None` for a directory-level
/// (tree) change — gitoxide reports those too, and the combined diff only cares
/// about blob leaves.
fn change_blob_location(change: &gix::object::tree::diff::ChangeDetached) -> Option<BString> {
    use gix::object::tree::diff::ChangeDetached;
    match change {
        ChangeDetached::Addition { location, entry_mode, .. }
        | ChangeDetached::Deletion { location, entry_mode, .. } => {
            (!entry_mode.is_tree()).then(|| location.clone())
        }
        ChangeDetached::Modification {
            location,
            entry_mode,
            previous_entry_mode,
            ..
        } => (!entry_mode.is_tree() || !previous_entry_mode.is_tree()).then(|| location.clone()),
        // Rewrites are disabled on the options we pass, so this never fires.
        ChangeDetached::Rewrite { .. } => None,
    }
}

/// The blob at `path` in `tree`: its entry mode, its id and its bytes. A path the
/// tree does not hold as a blob reads as `None` / the null oid / no content, which
/// is exactly what `diff_tree_paths()` records for an absent side (tree-diff.c:247).
fn tree_blob(
    repo: &gix::Repository,
    tree: &gix::Tree<'_>,
    path: &BString,
) -> Result<(Option<EntryKind>, ObjectId, Vec<u8>)> {
    match tree_entry(tree, path)? {
        Some((_, EntryKind::Commit)) => {
            bail!("submodule/gitlink change at {path:?} is not supported")
        }
        // A directory at this path contributes no blob content of its own.
        Some((_, EntryKind::Tree)) => Ok((None, repo.object_hash().null(), Vec::new())),
        Some((id, kind)) => Ok((Some(kind), id, blob_bytes(repo, id)?)),
        None => Ok((None, repo.object_hash().null(), Vec::new())),
    }
}

/// One entry of a combined diff's path set: the result side plus, for each parent,
/// the side that parent contributes. Mirrors `struct combine_diff_path`
/// (combine-diff.h) as `diff_tree_paths()` fills it in.
pub(crate) struct CombinedPath {
    path: BString,
    /// `elem->mode` as the path was built, which `show_raw_diff()` prints
    /// (combine-diff.c:1253). `None` when the result tree does not hold the path,
    /// which git records as mode `000000` and the null object id.
    kind: Option<EntryKind>,
    /// `elem->mode` once `show_patch_diff()` has read the result (combine-diff.c:
    /// 1041-1117), which its header and `mode_differs` test use. A worktree result
    /// takes its `lstat()` mode there rather than `ce_mode_from_stat()`'s, so under
    /// `core.fileMode=false` the two differ. Equal to `kind` for a tree result.
    patch_kind: Option<EntryKind>,
    /// `result_deleted` (combine-diff.c:1111-1116): the worktree result
    /// `lstat()` could not find. Never set for a tree result.
    result_deleted: bool,
    /// The result was read from a regular worktree file that is not a fake
    /// symlink, so `show_patch_diff()` runs it through `convert_to_git()` before
    /// diffing (combine-diff.c:1097-1107). Never set for a tree result.
    convert_result: bool,
    /// What the path's driver says `is_binary` is (combine-diff.c:1129-1132): `Some(false)` under a
    /// textconv program, else its `binary`; `None` leaves it to the content. Set by
    /// [`convert_combined_results`].
    binary: Option<bool>,
    id: ObjectId,
    bytes: Vec<u8>,
    parents: Vec<CombinedSide>,
}

/// One parent's side of a [`CombinedPath`].
struct CombinedSide {
    kind: Option<EntryKind>,
    id: ObjectId,
    bytes: Vec<u8>,
    /// `p->parent[i].status` (tree-diff.c:237): `D` when the result dropped the
    /// path, `M` when this parent held it too, `A` when only the result holds it.
    status: u8,
    /// `p->parent[i].path` (combine-diff.c:61-64, :98-100): the name this parent
    /// knew the content by, recorded only when `--combined-all-paths` is on and the
    /// pair was a rename or copy (`filename_changed()`); `None` reads as the
    /// result path.
    path: Option<BString>,
}

/// `find_paths_generic()`'s view of the diff options (combine-diff.c:1378-1420):
/// what each parent's `diff_tree_oid(parent_i, result)` and `diffcore_std()` run
/// with. A combined diff takes this scan exactly when `need_generic_pathscan`
/// holds (combine-diff.c:1542-1548); see [`PatchOpts::generic_scan`].
#[derive(Clone)]
pub(crate) struct GenericScan {
    /// `flags.reverse_diff`: `diff_change()`/`diff_addremove()` swap every pair
    /// as it is queued (diff.c:7605-7607, 7647-7652), so `intersect_paths()`
    /// records parent `i`'s tree as the result and the result as each parent.
    pub(crate) reverse: bool,
    /// `diffcore_break()`, `diffcore_rename()` and `diffcore_merge_broken()`
    /// (diff.c:7489-7495).
    pub(crate) rename: diffcore_rename::Options,
    /// `--diff-filter`: `diffcore_apply_filter()` (diff.c:7506).
    pub(crate) filter: Option<Vec<u8>>,
    /// The paths `diffcore_pickaxe()` (diff.c:7497-7498) left in every parent's
    /// queue, which the caller's own pickaxe works out; `None` without a pickaxe.
    pub(crate) keep: Option<Vec<Vec<u8>>>,
    /// `diffcore_pickaxe()` run on each parent's queue here, for a caller that has
    /// no pickaxe of its own over trees (`diff-tree`).
    pub(super) pickaxe: Option<std::rc::Rc<GenericPickaxe>>,
}

/// `-S`/`-G`/`--find-object` as `diffcore_pickaxe()` (diffcore-pickaxe.c:184-214)
/// applies them to one queue, without textconv (`diff-tree` does not allow it).
pub(super) struct GenericPickaxe {
    pub(super) kind: super::diff_pickaxe::Kind,
    /// `DIFF_PICKAXE_ALL`: any hit keeps the whole queue, none clears it.
    pub(super) all: bool,
    /// `--text`: `-G` reads a binary side too (diffcore-pickaxe.c:163-167).
    pub(super) text: bool,
}

/// `pickaxe_match()` (diffcore-pickaxe.c:129-182) on one pair of tree sides.
fn generic_pickaxe_match(
    repo: &gix::Repository,
    px: &GenericPickaxe,
    one: &diffcore_rename::FileSpec,
    two: &diffcore_rename::FileSpec,
) -> Result<bool> {
    use super::diff_pickaxe::Kind;
    if !one.valid() && !two.valid() {
        return Ok(false);
    }
    if let Kind::ObjFind(ids) = &px.kind {
        let id = |s: &diffcore_rename::FileSpec| s.valid().then_some(s.oid);
        return Ok(super::diff_pickaxe::objfind_hit(ids, id(one), id(two)));
    }
    if generic_unmodified(one, two) {
        return Ok(false);
    }
    let read = |s: &diffcore_rename::FileSpec| -> Result<Option<Vec<u8>>> {
        match gix::objs::tree::EntryMode::try_from(s.mode) {
            Ok(mode) if s.valid() => Ok(Some(grab_blob(repo, mode.kind(), s.oid)?)),
            _ => Ok(None),
        }
    };
    let (a, b) = (read(one)?, read(two)?);
    let binary = |side: &Option<Vec<u8>>| side.as_deref().is_some_and(looks_binary);
    if matches!(px.kind, Kind::Grep(_)) && !px.text && (binary(&a) || binary(&b)) {
        return Ok(false);
    }
    Ok(px.kind.content_hit(a.as_deref(), b.as_deref()))
}

/// One pair of a parent's queue as `intersect_paths()` reads it
/// (combine-diff.c:52-64): `two` is the combined path's own side, `one` the
/// parent's.
pub(crate) struct GenericPair {
    pub(crate) path: BString,
    pub(crate) one_path: BString,
    pub(crate) one: (Option<EntryKind>, ObjectId),
    pub(crate) two: (Option<EntryKind>, ObjectId),
    pub(crate) status: u8,
}

impl GenericPair {
    /// `filename_changed()` (combine-diff.c:33-36): a rename or a copy, whose
    /// `one` side carries the parent's own name.
    pub(crate) fn renamed(&self) -> bool {
        matches!(self.status, b'R' | b'C')
    }
}

/// `diff_unmodified_pair()` (diff.c:6484-6514) for two tree sides.
fn generic_unmodified(one: &diffcore_rename::FileSpec, two: &diffcore_rename::FileSpec) -> bool {
    one.valid() == two.valid() && one.mode == two.mode && one.path == two.path && one.oid == two.oid
}

/// `diff_tree_oid(parent, result, "", opt)` then `diffcore_std(opt)`
/// (combine-diff.c:1403-1404) for one parent: the recursive tree walk, limited by
/// the pathspec, with `--find-copies-harder`'s unmodified entries
/// (tree-diff.c:517-532), then break, rename and merge-broken detection
/// (diff.c:7489-7495), `diff_resolve_rename_copy()` (:7503-7505) and
/// `diffcore_apply_filter()` (:7506). The pickaxe is the caller's
/// ([`GenericScan::keep`]).
fn generic_parent_queue(
    repo: &gix::Repository,
    parent_tree: &gix::Tree<'_>,
    result_tree: &gix::Tree<'_>,
    specs: Option<&super::log::PathspecMatcher>,
    scan: &GenericScan,
) -> Result<Vec<GenericPair>> {
    use gix::object::tree::diff::ChangeDetached;
    let (old_tree, new_tree) = match scan.reverse {
        false => (parent_tree, result_tree),
        true => (result_tree, parent_tree),
    };
    let null = repo.object_hash().null();
    let admit = |path: &BString| specs.is_none_or(|s| s.matches(path));
    let mut q = diffcore_rename::Queue::default();
    let queue = |q: &mut diffcore_rename::Queue, path: &BString, one: Option<(u32, ObjectId)>, two: Option<(u32, ObjectId)>| {
        let spec = |side: Option<(u32, ObjectId)>| match side {
            Some((mode, id)) => diffcore_rename::FileSpec::new(path.clone(), mode, id, true),
            None => diffcore_rename::FileSpec::new(path.clone(), 0, null, false),
        };
        let one = q.add_spec(spec(one));
        let two = q.add_spec(spec(two));
        q.add_pair(one, two);
    };
    let blob = |mode: gix::objs::tree::EntryMode, id: &ObjectId| (!mode.is_tree()).then(|| (u32::from(mode.value()), *id));
    let mut seen: BTreeSet<BString> = BTreeSet::new();
    for change in repo.diff_tree_to_tree(Some(old_tree), Some(new_tree), Some(gix::diff::Options::default()))? {
        // The recursive walk queues blobs and gitlinks; a tree that turned into a
        // file is a deletion of the one and an addition of the other.
        let (path, one, two) = match &change {
            ChangeDetached::Addition { location, entry_mode, id, .. } => (location, None, blob(*entry_mode, id)),
            ChangeDetached::Deletion { location, entry_mode, id, .. } => (location, blob(*entry_mode, id), None),
            ChangeDetached::Modification { location, previous_entry_mode, previous_id, entry_mode, id, .. } => {
                (location, blob(*previous_entry_mode, previous_id), blob(*entry_mode, id))
            }
            ChangeDetached::Rewrite { .. } => continue,
        };
        if (one.is_none() && two.is_none()) || !admit(path) {
            continue;
        }
        seen.insert(path.clone());
        queue(&mut q, path, one, two);
    }
    if scan.rename.find_copies_harder && scan.rename.detect_rename == diffcore_rename::DETECT_COPY {
        let mut recorder = gix::traverse::tree::Recorder::default();
        old_tree.traverse().breadthfirst(&mut recorder)?;
        for entry in recorder.records {
            if entry.mode.is_tree() || seen.contains(&entry.filepath) || !admit(&entry.filepath) {
                continue;
            }
            let side = Some((u32::from(entry.mode.value()), entry.oid));
            queue(&mut q, &entry.filepath, side, side);
        }
    }
    // `ll_diff_tree_paths()` queues in tree order, which the rename pass keeps.
    let order: Vec<diffcore_rename::Pair> = {
        let mut pairs = q.pairs.clone();
        pairs.sort_by(|a, b| q.specs[a.two].path.cmp(&q.specs[b.two].path));
        pairs
    };
    q.pairs = order;
    let mut content = diffcore_rename::OdbContent { repo };
    diffcore_rename::run(&mut q, &scan.rename, &mut content);
    // `diffcore_pickaxe()` (diff.c:7497-7498), whose `pickaxe()` keeps the hits, or
    // under `--pickaxe-all` the whole queue when anything hit (diffcore-pickaxe.c:184-214).
    if let Some(px) = &scan.pickaxe {
        let mut hits = Vec::with_capacity(q.pairs.len());
        for pair in &q.pairs {
            hits.push(generic_pickaxe_match(repo, px, &q.specs[pair.one], &q.specs[pair.two])?);
        }
        match px.all {
            true if hits.iter().any(|&h| h) => {}
            true => q.pairs.clear(),
            false => {
                let mut hit = hits.into_iter();
                q.pairs.retain(|_| hit.next().unwrap_or(false));
            }
        }
    }
    diffcore_rename::resolve_rename_copy(&mut q);

    let kind = |mode: u32| gix::objs::tree::EntryMode::try_from(mode).ok().map(|m| m.kind());
    // `diffcore_apply_filter()` (diff.c:7506) over the whole queue, `*` included.
    let keep = match &scan.filter {
        Some(filter) => diff_filter_keep(filter, &q.pairs.iter().map(|p| (p.status, p.score)).collect::<Vec<_>>()),
        None => vec![true; q.pairs.len()],
    };
    let mut out = Vec::with_capacity(q.pairs.len());
    for (pair, keep) in q.pairs.iter().zip(keep) {
        let (one, two) = (&q.specs[pair.one], &q.specs[pair.two]);
        if !keep {
            continue;
        }
        // `intersect_paths()` passes over `diff_unmodified_pair()` (combine-diff.c:50).
        if generic_unmodified(one, two) {
            continue;
        }
        let side = |s: &diffcore_rename::FileSpec| match s.valid() {
            true => (kind(s.mode), s.oid),
            false => (None, null),
        };
        out.push(GenericPair {
            path: two.path.clone(),
            one_path: one.path.clone(),
            one: side(one),
            two: side(two),
            status: pair.status,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// `find_paths_generic()` (combine-diff.c:1378-1420): every parent's queue in turn,
/// folded by `intersect_paths()` (combine-diff.c:38-106) into the paths all of them
/// name. Each row holds one pair per parent, in parent order; the first pair's
/// `two` side is the combined path's own (`combine_diff_path_new()` from parent
/// 0's pair, combine-diff.c:52-56), and pair `i`'s `one` side is parent `i`'s, so a
/// rename shows the parent's content under its old name.
fn generic_rows(
    repo: &gix::Repository,
    result_tree: &gix::Tree<'_>,
    parent_trees: &[gix::Tree<'_>],
    paths: &[String],
    scan: &GenericScan,
) -> Result<Vec<Vec<GenericPair>>> {
    let specs = match paths.is_empty() {
        true => None,
        false => Some(super::log::PathspecMatcher::new(repo, paths)?),
    };
    let mut rows: Vec<Vec<GenericPair>> = Vec::new();
    for (n, pt) in parent_trees.iter().enumerate() {
        let queue = generic_parent_queue(repo, pt, result_tree, specs.as_ref(), scan)?;
        if n == 0 {
            rows = queue.into_iter().map(|p| vec![p]).collect();
            continue;
        }
        // Both lists are in path order: a row the queue lacks is dropped, a queue
        // entry no row names is skipped (combine-diff.c:75-104).
        let mut queue = queue.into_iter().peekable();
        rows.retain_mut(|sides| {
            let path = sides[0].path.clone();
            while queue.next_if(|q| q.path < path).is_some() {}
            match queue.next_if(|q| q.path == path) {
                Some(p) => {
                    sides.push(p);
                    true
                }
                None => false,
            }
        });
    }
    if let Some(keep) = &scan.keep {
        rows.retain(|sides| keep.iter().any(|k| k.as_slice() == sides[0].path.as_slice()));
    }
    Ok(rows)
}

/// [`generic_rows`] for a merge commit, for a caller that renders the raw records
/// itself (`diff-tree`).
pub(crate) fn merge_generic_rows(
    repo: &gix::Repository,
    commit: ObjectId,
    parents: &[ObjectId],
    paths: &[String],
    scan: &GenericScan,
) -> Result<Vec<Vec<GenericPair>>> {
    let result_tree = repo.find_commit(commit)?.tree()?;
    let mut parent_trees: Vec<gix::Tree<'_>> = Vec::with_capacity(parents.len());
    for p in parents {
        parent_trees.push(repo.find_commit(*p)?.tree()?);
    }
    generic_rows(repo, &result_tree, &parent_trees, paths, scan)
}

/// [`generic_rows`] read into the [`CombinedPath`]s the writers take, with
/// `grab_blob()`'s content for every side (combine-diff.c:304-335).
fn generic_path_set(
    repo: &gix::Repository,
    result_tree: &gix::Tree<'_>,
    parent_trees: &[gix::Tree<'_>],
    paths: &[String],
    scan: &GenericScan,
    combined_all_paths: bool,
) -> Result<Vec<CombinedPath>> {
    let read = |side: Option<EntryKind>, id: ObjectId| match side {
        Some(k) => grab_blob(repo, k, id),
        None => Ok(Vec::new()),
    };
    let rows = generic_rows(repo, result_tree, parent_trees, paths, scan)?;
    let mut out = Vec::with_capacity(rows.len());
    for sides in rows {
        let (kind, id) = sides[0].two;
        let path = sides[0].path.clone();
        let mut parents = Vec::with_capacity(sides.len());
        for s in sides {
            let (p_kind, p_id) = s.one;
            parents.push(CombinedSide {
                kind: p_kind,
                id: p_id,
                bytes: read(p_kind, p_id)?,
                status: s.status,
                path: (combined_all_paths && s.renamed()).then_some(s.one_path),
            });
        }
        out.push(CombinedPath {
            path,
            kind,
            patch_kind: kind,
            result_deleted: false,
            convert_result: false,
            binary: None,
            id,
            bytes: read(kind, id)?,
            parents,
        });
    }
    Ok(out)
}

/// The path set `diff_tree_combined()` builds (combine-diff.c:1549-1567):
/// `find_paths_generic()` when a scan is given, `find_paths_multitree()` otherwise.
fn tree_combined_path_set(
    repo: &gix::Repository,
    result_tree: &gix::Tree<'_>,
    parent_trees: &[gix::Tree<'_>],
    paths: &[String],
    scan: Option<&GenericScan>,
    combined_all_paths: bool,
) -> Result<Vec<CombinedPath>> {
    match scan {
        Some(scan) => generic_path_set(repo, result_tree, parent_trees, paths, scan, combined_all_paths),
        None => combined_path_set(repo, result_tree, parent_trees, paths),
    }
}

/// The paths a combined diff covers: every path whose result-side entry differs
/// from *every* parent's, which is the intersection
/// `D(A,P1) ^ ... ^ D(A,Pn)` that `intersect_paths()` (combine-diff.c:31) folds and
/// `find_paths_multitree()` (combine-diff.c:1430) walks the trees for. A path that
/// matches even one parent is a one-sided change and never appears.
fn combined_path_set(
    repo: &gix::Repository,
    result_tree: &gix::Tree<'_>,
    parent_trees: &[gix::Tree<'_>],
    paths: &[String],
) -> Result<Vec<CombinedPath>> {
    let mut cand: BTreeSet<BString> = BTreeSet::new();
    for pt in parent_trees {
        let changes = repo.diff_tree_to_tree(
            Some(pt),
            Some(result_tree),
            Some(gix::diff::Options::default()),
        )?;
        for change in changes {
            if let Some(loc) = change_blob_location(&change) {
                cand.insert(loc);
            }
        }
    }
    if !paths.is_empty() {
        let specs = super::log::PathspecMatcher::new(repo, paths)?;
        cand.retain(|p| specs.matches(p));
    }

    let mut out = Vec::with_capacity(cand.len());
    for path in cand {
        let (kind, id, bytes) = tree_blob(repo, result_tree, &path)?;
        let mut parents = Vec::with_capacity(parent_trees.len());
        let mut shared_with_a_parent = false;
        for pt in parent_trees {
            let (p_kind, p_id, p_bytes) = tree_blob(repo, pt, &path)?;
            if (p_kind, p_id) == (kind, id) {
                shared_with_a_parent = true;
            }
            parents.push(CombinedSide {
                status: match (p_kind.is_some(), kind.is_some()) {
                    (_, false) => b'D',
                    (true, true) => b'M',
                    (false, true) => b'A',
                },
                kind: p_kind,
                id: p_id,
                bytes: p_bytes,
                path: None,
            });
        }
        if shared_with_a_parent {
            continue;
        }
        out.push(CombinedPath { path, kind, patch_kind: kind, result_deleted: false, convert_result: false, binary: None, id, bytes, parents });
    }
    Ok(out)
}

/// `show_raw_diff()` (combine-diff.c:1228): the `--raw` / `--name-only` /
/// `--name-status` record for one combined path — one colon and one mode per
/// parent, then the result's mode, then one object name per parent and the
/// result's, then one status letter per parent.
///
/// `line_prefix` is printed only on the `--raw` branch (combine-diff.c:1244), so
/// `--line-prefix` with a bare `--name-only`/`--name-status` leaves these records
/// unprefixed.
fn render_combined_raw(
    out: &mut Vec<u8>,
    cp: &CombinedPath,
    fmt: u32,
    r: &Render,
    line_prefix: &[u8],
) {
    render_combined_raw_at(out, cp, fmt, r.raw_abbrev, r.z, line_prefix, false);
}

/// [`render_combined_raw`] with the two `Render` fields it reads passed directly,
/// so the history verbs — which carry their own abbreviation width and `-z` flag
/// rather than a `Render` — can emit the same record.
fn render_combined_raw_at(
    out: &mut Vec<u8>,
    cp: &CombinedPath,
    fmt: u32,
    raw_abbrev: usize,
    z: bool,
    line_prefix: &[u8],
    // `rev->combined_all_paths` (combine-diff.c:1268-1274): the path as each parent
    // knew it, ahead of the result's own: `p->parent[i].path`, set only for a rename
    // or copy (`filename_changed()`), else the result path.
    combined_all_paths: bool,
) {
    if fmt & F_RAW != 0 {
        out.extend_from_slice(line_prefix);
        for _ in &cp.parents {
            out.push(b':');
        }
        for p in &cp.parents {
            push_str(out, &mode_octal(p.kind));
            out.push(b' ');
        }
        push_str(out, &mode_octal(cp.kind));
        // `show_raw_diff()` (combine-diff.c:1257-1259) renders every parent id and
        // the result id through `diff_aligned_abbrev()`, so the combined raw record
        // takes `GIT_PRINT_SHA1_ELLIPSIS`'s dot padding exactly as the two-tree one
        // does.
        let aligned = |id: &ObjectId| {
            crate::abbrev::aligned_ellipsis(
                id.to_hex_with_len(raw_abbrev).to_string(),
                raw_abbrev,
                &id.to_string(),
            )
        };
        for p in &cp.parents {
            out.push(b' ');
            push_str(out, &aligned(&p.id));
        }
        out.push(b' ');
        push_str(out, &aligned(&cp.id));
        out.push(b' ');
    }
    if fmt & (F_RAW | F_NAME_STATUS) != 0 {
        for p in &cp.parents {
            out.push(p.status);
        }
        // `-z` drops the inter-name terminator along with the record terminator.
        out.push(if z { 0 } else { b'\t' });
    }
    if combined_all_paths {
        for p in &cp.parents {
            out.extend_from_slice(&name_field(p.path.as_ref().unwrap_or(&cp.path), z));
            out.push(if z { 0 } else { b'\t' });
        }
    }
    out.extend_from_slice(&name_field(&cp.path, z));
    out.push(if z { 0 } else { b'\n' });
}

/// `diff_tree_combined()`'s raw block (combine-diff.c:1600-1606): one
/// `show_raw_diff()` record per combined path, for `git show`/`git log` on a merge
/// under `-c`/`--cc`. `raw` picks the full `::<modes> <ids> <statuses>` form over
/// the bare `--name-status` one; `abbrev` is the width the caller's `--abbrev`
/// settled on, since the raw columns answer to it.
pub(crate) fn merge_combined_raw(
    repo: &gix::Repository,
    commit: ObjectId,
    parents: &[ObjectId],
    paths: &[String],
    abbrev: usize,
    z: bool,
    raw: bool,
    combined_all_paths: bool,
    scan: Option<&GenericScan>,
) -> Result<Vec<u8>> {
    let result_tree = repo.find_commit(commit)?.tree()?;
    let mut parent_trees: Vec<gix::Tree<'_>> = Vec::with_capacity(parents.len());
    for p in parents {
        parent_trees.push(repo.find_commit(*p)?.tree()?);
    }
    let set = tree_combined_path_set(repo, &result_tree, &parent_trees, paths, scan, combined_all_paths)?;
    let fmt = if raw { F_RAW } else { F_NAME_STATUS };
    let mut out = Vec::new();
    for cp in &set {
        render_combined_raw_at(&mut out, cp, fmt, abbrev, z, b"", combined_all_paths);
    }
    Ok(out)
}

/// `dump_quoted_path()` (combine-diff.c:905): the line prefix, then the head, then
/// the name written plain. `emit_diff_symbol()`'s `FILEPAIR_MINUS`/`FILEPAIR_PLUS`
/// (diff.c) appends a tab when the name holds a space; this path never does.
fn dump_quoted_path(out: &mut Vec<u8>, line_prefix: &[u8], head: &[u8], name: &[u8]) {
    out.extend_from_slice(line_prefix);
    out.extend_from_slice(head);
    out.extend_from_slice(name);
    out.push(b'\n');
}

/// What `builtin_diff_combined()` (builtin/diff.c:211) hands `diff_tree_combined()`
/// that the ordinary pair machinery does not carry: which revision is the result,
/// which are its parents, and the two settings `show_combined_header()` reads
/// straight off the options rather than off a pair.
struct CombinedRequest {
    /// `ent[first_non_parent]`: the first revision on the command line.
    result: String,
    /// Every other revision, in command-line order.
    parents: Vec<String>,
    /// The output formats as they stood before the stat half narrowed them.
    fmt: u32,
    /// `-R`: `git diff` always takes `find_paths_generic()` (combine-diff.c:1378),
    /// because `cmd_diff()` sets `skip_stat_unmatch` (builtin/diff.c:525) — so the
    /// path set is folded out of the diff *queue*, whose pairs `diff_change()`
    /// (diff.c) has already swapped.
    reverse: bool,
    /// `opt->a_prefix ? : "a/"` (combine-diff.c:931), as configured: the combined
    /// header reads it directly, so `-R` does not swap it the way it swaps the
    /// ordinary `diff --git` pair's.
    a_prefix: Vec<u8>,
    /// `opt->b_prefix ? : "b/"` (combine-diff.c:932).
    b_prefix: Vec<u8>,
    /// `rev->dense_combined_merges`: `diff --cc` rather than `diff --combined`.
    dense: bool,
}

/// `-R` on a combined diff, as `intersect_paths()` (combine-diff.c:52) records it
/// off reversed pairs: it takes the result side from `pair->two` and parent `i`'s
/// from `pair->one`, and `diff_change()` has swapped those. So every parent ends
/// up holding what the result held, and the result holds what parent 0 held —
/// which is why `git diff -R <a> <b> <c>` shows one tree against the first
/// revision repeated, and drops the later parents' content entirely.
fn reverse_combined(set: &mut [CombinedPath]) {
    for cp in set {
        let (kind, id, bytes) = (cp.kind, cp.id, std::mem::take(&mut cp.bytes));
        cp.kind = cp.parents[0].kind;
        cp.patch_kind = cp.kind;
        cp.id = cp.parents[0].id;
        cp.bytes = cp.parents[0].bytes.clone();
        for p in &mut cp.parents {
            // `diff_resolve_rename_copy()` (diffcore-rename.c) names a pair from
            // its sides in order: the old result is the pre-image now, so its
            // absence reads as `A` and the parent's as `D`.
            p.status = if kind.is_none() {
                b'A'
            } else if p.kind.is_none() {
                b'D'
            } else {
                b'M'
            };
            p.kind = kind;
            p.id = id;
            p.bytes = bytes.clone();
        }
    }
}

/// What `show_patch_diff()` reads for a worktree result (combine-diff.c:1041-1117):
/// the result's bytes, `elem->mode` as the read leaves it, and `result_deleted`.
///
/// - no `lstat()`, or a file `open()` refuses, is `deleted_file:` — no content,
///   mode `0`, `result_deleted`;
/// - a symlink is its target at `canon_mode(S_IFLNK)`;
/// - a directory keeps `elem->mode` and reads `grab_blob()` of the gitlink's
///   `HEAD`, or of `elem->oid` when `repo_resolve_gitlink_ref()` finds none — the
///   null id here, which is an empty result, not a deleted one;
/// - a file is read at `canon_mode(st.st_mode)`, or at `S_IFLNK` when
///   `core.symlinks` is off and every parent is a symlink.
///
/// The last element says whether the bytes still owe `convert_to_git()`: see
/// [`CombinedPath::convert_result`].
///
/// `kind` and `id` are the path's `elem->mode` and `elem->oid` as built.
fn combined_worktree_result(
    repo: &gix::Repository,
    workdir: &std::path::Path,
    path: &BString,
    kind: Option<EntryKind>,
    id: ObjectId,
    parents: &[CombinedSide],
) -> Result<(Option<EntryKind>, Vec<u8>, bool, bool)> {
    let full = workdir.join(gix::path::from_bstr(path.as_bstr()));
    let deleted = (None, Vec::new(), true, false);
    let Ok(meta) = std::fs::symlink_metadata(&full) else {
        return Ok(deleted);
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(&full)?;
        return Ok((Some(EntryKind::Link), gix::path::into_bstr(target).into_owned().into(), false, false));
    }
    if meta.is_dir() {
        let head = gix::open(&full).ok().and_then(|sub| sub.head_id().ok().map(|h| h.detach()));
        let oid = head.unwrap_or(id);
        let bytes = grab_blob(repo, kind.unwrap_or(EntryKind::Blob), oid)?;
        return Ok((kind, bytes, false, false));
    }
    let Ok(bytes) = std::fs::read(&full) else {
        return Ok(deleted);
    };
    // `canon_mode()` (object.h:145-148): a regular file is `0755` when the owner may
    // execute it and `0644` otherwise.
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o100 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    let has_symlinks = super::update_index::ModeRules::from_repo(repo).has_symlinks;
    let is_file = has_symlinks || parents.iter().any(|p| p.kind != Some(EntryKind::Link));
    let mode = match (is_file, executable) {
        (false, _) => EntryKind::Link,
        (true, true) => EntryKind::BlobExecutable,
        (true, false) => EntryKind::Blob,
    };
    // "If not a fake symlink, apply filters, e.g. autocrlf" (combine-diff.c:1097-1107),
    // which [`convert_combined_results`] runs once the patch is known to be printed.
    Ok((Some(mode), bytes, false, is_file))
}

/// The reads `show_patch_diff()` makes of a worktree-result path set, in walk order.
///
/// With `opt->flags.allow_textconv` and a `diff.<driver>.textconv` for the path
/// (`userdiff_get_textconv()`, combine-diff.c:1031-1035), a regular worktree file is
/// the program's output over the file itself (combine-diff.c:1069-1073) — no
/// `convert_to_git()`, no fake-symlink test, `elem->mode` left as the walk set it —
/// and every parent goes through `grab_blob()`'s `fill_textconv()` arm
/// (combine-diff.c:321-325), a gitlink and a null id keeping their own forms. Such a
/// path is never binary (combine-diff.c:1130-1131).
///
/// Every other worktree result that owes it goes through `convert_to_git()`
/// (combine-diff.c:1097-1107) with `global_conv_flags_eol`: its default
/// `CONV_EOL_RNDTRP_WARN` prints the `in the working copy of` warning as each path
/// is reached, and `core.safecrlf=true` dies there.
///
/// Returns the position of the path that died — `convert_to_git()`'s refusal or
/// `fill_textconv()`'s `unable to read files to diff` — every combined section ahead
/// of it already printed, and the fatal error.
fn convert_combined_results(
    repo: &gix::Repository,
    set: &mut [CombinedPath],
    allow_textconv: bool,
    // `working_tree_file` (combine-diff.c:1014).
    worktree: bool,
) -> Result<Option<(usize, anyhow::Error)>> {
    let mut filter: Option<super::convert_to_git::WorktreeFilter> = None;
    let mut drivers: Option<DriverCache<'_>> = None;
    let mut caches: std::collections::HashMap<String, super::notes::Cache> = std::collections::HashMap::new();
    for (at, cp) in set.iter_mut().enumerate() {
        let lookup = match &mut drivers {
            Some(l) => l,
            none => none.insert(DriverCache::new(repo)?),
        };
        let driver = lookup.for_path(cp.path.as_bstr()).map_err(crate::fatal::die)?;
        let program = driver.as_ref().and_then(|d| d.settings.textconv.clone());
        if let Some(program) = program.filter(|_| allow_textconv) {
            match combined_textconv(repo, lookup, &mut caches, driver.as_deref(), &program, cp, worktree) {
                Ok(()) => continue,
                Err(e) => return Ok(Some((at, e))),
            }
        }
        cp.binary = lookup.textconv().binary_attr(cp.path.as_bstr())?;
        if !cp.convert_result {
            continue;
        }
        let f = match &mut filter {
            Some(f) => f,
            none => none.insert(super::convert_to_git::WorktreeFilter::new(repo, true, false)?),
        };
        match f.convert(repo, &gix::path::from_bstr(cp.path.as_bstr()), &cp.bytes) {
            Ok(bytes) => cp.bytes = bytes,
            Err(e) => return Ok(Some((at, crate::fatal::die(e.to_string())))),
        }
        cp.convert_result = false;
    }
    Ok(None)
}

/// [`convert_combined_results`]'s textconv arm for one path: the result first, as
/// `show_patch_diff()` reads it, then each parent as `combine_diff()` does, both through
/// `grab_blob()`, which leaves a gitlink and a null id alone (combine-diff.c:313-326).
fn combined_textconv(
    repo: &gix::Repository,
    drivers: &mut DriverCache<'_>,
    caches: &mut std::collections::HashMap<String, super::notes::Cache>,
    driver: Option<&crate::userdiff::Driver>,
    program: &str,
    cp: &mut CombinedPath,
    worktree: bool,
) -> Result<()> {
    if !worktree {
        cp.binary = Some(false);
        if cp.kind != Some(EntryKind::Commit) && !cp.id.is_null() {
            cp.bytes = cached_textconv(repo, drivers, caches, driver, program, cp.path.as_bstr(), Some(cp.id), &cp.bytes)?;
        }
        return combined_parents_textconv(repo, drivers, caches, driver, program, cp);
    }
    // `else if (textconv)` sits below the `lstat()`, symlink and directory arms
    // (combine-diff.c:1046-1068), so only a regular file reaches it, and a missing
    // one is still `deleted_file:`.
    let regular = repo.workdir().is_some_and(|w| {
        std::fs::symlink_metadata(w.join(gix::path::from_bstr(cp.path.as_bstr()))).is_ok_and(|m| m.is_file())
    });
    if cp.result_deleted || !regular {
        return Ok(());
    }
    // `fill_filespec(df, null_oid(), 0, st.st_mode)`: not oid-valid, so never cached.
    cp.bytes = cached_textconv(repo, drivers, caches, driver, program, cp.path.as_bstr(), None, &cp.bytes)?;
    cp.patch_kind = cp.kind;
    cp.convert_result = false;
    cp.binary = Some(false);
    combined_parents_textconv(repo, drivers, caches, driver, program, cp)
}

/// `combine_diff()`'s `grab_blob()` of each parent under a textconv program
/// (combine-diff.c:439).
fn combined_parents_textconv(
    repo: &gix::Repository,
    drivers: &mut DriverCache<'_>,
    caches: &mut std::collections::HashMap<String, super::notes::Cache>,
    driver: Option<&crate::userdiff::Driver>,
    program: &str,
    cp: &mut CombinedPath,
) -> Result<()> {
    for p in cp.parents.iter_mut() {
        if p.kind == Some(EntryKind::Commit) || p.id.is_null() {
            continue;
        }
        p.bytes = cached_textconv(repo, drivers, caches, driver, program, cp.path.as_bstr(), Some(p.id), &p.bytes)?;
    }
    Ok(())
}

/// One `diff-files -c|--cc` path as `show_patch_diff()` read it (combine-diff.c:
/// 1029-1131): `elem->mode` after the worktree read (`None` for `deleted_file:`),
/// the result bytes `convert_to_git()` or the textconv program left,
/// `result_deleted`, each parent as `grab_blob()` read it, and what the path's driver
/// says about it being binary.
pub(crate) struct WorktreeCombinedResult {
    pub(crate) mode: Option<EntryKind>,
    pub(crate) bytes: Vec<u8>,
    pub(crate) deleted: bool,
    pub(crate) parents: Vec<Vec<u8>>,
    pub(crate) binary: Option<bool>,
}

/// The reads `show_patch_diff()` makes for `run_diff_files()`'s two-stage paths
/// (diff-lib.c:211-215), through the same [`combined_worktree_result`] and
/// [`convert_combined_results`] `git diff` reads its unmerged results with, so the
/// readlink, gitlink, fake-symlink, `convert_to_git()` and textconv rules live in
/// one place.
///
/// Each item is the path, `dpath->mode` (`wt_mode`, `None` for a removed file) and
/// stage #2 and #3 as the two parents. `allow_textconv` is
/// `opt->flags.allow_textconv`. Returns one result per item, in order, and, when a
/// read died, the position of that path and the fatal error: the results ahead of
/// it are the sections already printed.
#[allow(clippy::type_complexity)]
pub(crate) fn worktree_combined_results(
    repo: &gix::Repository,
    workdir: &std::path::Path,
    items: &[(BString, Option<EntryKind>, [(ObjectId, EntryKind); NUM_PARENT])],
    allow_textconv: bool,
) -> Result<(Vec<WorktreeCombinedResult>, Option<(usize, anyhow::Error)>)> {
    let null = repo.object_hash().null();
    let mut set: Vec<CombinedPath> = Vec::with_capacity(items.len());
    for (path, kind, stages) in items {
        let parents: Vec<CombinedSide> = stages
            .iter()
            .map(|&(id, k)| Ok(CombinedSide { kind: Some(k), id, bytes: grab_blob(repo, k, id)?, status: b'M', path: None }))
            .collect::<Result<_>>()?;
        let (patch_kind, bytes, result_deleted, convert_result) =
            combined_worktree_result(repo, workdir, path, *kind, null, &parents)?;
        set.push(CombinedPath {
            path: path.clone(),
            kind: *kind,
            patch_kind,
            result_deleted,
            convert_result,
            binary: None,
            id: null,
            bytes,
            parents,
        });
    }
    let died = convert_combined_results(repo, &mut set, allow_textconv, true)?;
    let results = set
        .into_iter()
        .map(|cp| WorktreeCombinedResult {
            mode: cp.patch_kind,
            bytes: cp.bytes,
            deleted: cp.result_deleted,
            parents: cp.parents.into_iter().map(|p| p.bytes).collect(),
            binary: cp.binary,
        })
        .collect();
    Ok((results, died))
}

/// `show_modified()`'s combined arm (diff-lib.c:408-424) for one queued pair of
/// `git diff -c|--cc <rev>`: a path the tree (`old_entry`) and the index's stage-0
/// entry (`new_entry`) both hold, whose file `get_stat_data()` could read, becomes
/// a two-parent `combine_diff_path` instead of a pair —
///
/// ```c
/// if (revs->combine_merges && !cached &&
///     (!oideq(oid, &old_entry->oid) || !oideq(&old_entry->oid, &new_entry->oid))) {
///         p = combine_diff_path_new(new_entry->name, ..., mode, null_oid(), 2);
///         p->parent[0] ... new_entry   /* the index */
///         p->parent[1] ... old_entry   /* the tree */
///         show_combined_diff(p, 2, revs);
/// ```
///
/// — whose result `show_patch_diff()` reads from the worktree file. Every pair
/// that reached the queue already failed one of the two id tests, so the shape is
/// the whole question. `None` keeps the ordinary pair: an addition or deletion on
/// either side, a file gone from the worktree (`check_removed()` without
/// `match_missing`, which only `diff-index -m` sets), an entry marked
/// and an entry marked assume-unchanged or skip-worktree (`cached` for that entry,
/// diff-lib.c:462-463).
///
/// An unmerged path reaches `show_modified()` too: `unpack_trees()` hands
/// `oneway_diff()` its lowest stage as `idx`, whose zeroed stat never matches the
/// file, so it is that stage against the tree.
///
/// A stage-0 gitlink the tree also records as a gitlink is the same test over
/// `get_stat_data()`'s `oid`: `match_stat_with_submodule()` (diff-lib.c:88-107)
/// calls the entry changed when the submodule's `HEAD` moved off it
/// (`ce_compare_gitlink()`, read-cache.c:268-284), and a changed entry's `oid` is the
/// null id (diff-lib.c:341-343), so it combines; one whose `HEAD` still sits on the
/// entry keeps `ce->oid` and combines only when the tree disagrees with the index —
/// a submodule that is merely dirty is the ordinary pair `diff_change()` queues with
/// its `dirty_submodule`. A gitlink on one side and a blob on the other stays a pair
/// here. A repository standing at an unmerged file's path does combine, its result
/// read through `repo_resolve_gitlink_ref()` by [`combined_worktree_result`].
fn oneway_combined_path(
    repo: &gix::Repository,
    index: &gix::index::State,
    d: &Delta,
) -> Result<Option<CombinedPath>> {
    if d.old_worktree {
        return Ok(None);
    }
    let Some((tree_id, tree_kind)) = d.old else {
        return Ok(None);
    };
    let Some(workdir) = repo.workdir() else {
        return Ok(None);
    };
    // The stage-0 entry, or for a conflicted path the lowest stage it has.
    let entry = index
        .entry_by_path_and_stage(d.path.as_bstr(), gix::index::entry::Stage::Unconflicted)
        .or_else(|| {
            let path = d.path.as_bstr();
            index.entries().iter().filter(|e| e.path(index) == path).min_by_key(|e| e.stage_raw())
        });
    let Some(entry) = entry else {
        return Ok(None);
    };
    use gix::index::entry::Flags;
    if entry.flags.intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE) {
        return Ok(None);
    }
    let Some(index_kind) = index_mode_kind(entry.mode) else {
        return Ok(None);
    };
    // `get_stat_data()` (diff-lib.c:324-343): an unmerged stage's zeroed stat never
    // matches, so its mode is always `ce_mode_from_stat()` of the lowest stage after
    // `check_removed()`, and a path that check calls removed stays the pair. That is
    // a gitlink for a repository standing where the file was, whose result
    // `show_patch_diff()` reads through `repo_resolve_gitlink_ref()`.
    let rules = super::update_index::ModeRules::from_repo(repo);
    let result_kind = match &d.new {
        _ if d.unmerged || entry.stage_raw() != 0 => match conflict_worktree_kind(workdir, rules, index_kind, &d.path) {
            Some(k) => k,
            None => return Ok(None),
        },
        NewSide::Worktree(k) | NewSide::Blob(_, k) => *k,
        _ => return Ok(None),
    };
    match (tree_kind, index_kind, result_kind) {
        (EntryKind::Commit, EntryKind::Commit, EntryKind::Commit) if entry.stage_raw() == 0 => {
            // The walk's worktree side names the commit the submodule has checked
            // out; a gitlink it left as the index's blob side did not move, or was
            // never asked (`flags.ignore_submodules` zeroes `changed`).
            let changed = match &d.new {
                NewSide::Worktree(_) => d.new_commit.is_some_and(|head| head != entry.id),
                _ => false,
            };
            let oid = if changed { repo.object_hash().null() } else { entry.id };
            if oid == tree_id && tree_id == entry.id {
                return Ok(None);
            }
        }
        (EntryKind::Commit, _, _) | (_, EntryKind::Commit, _) => return Ok(None),
        _ => {}
    }
    let side = |kind: EntryKind, id: ObjectId| -> Result<CombinedSide> {
        Ok(CombinedSide { kind: Some(kind), id, bytes: grab_blob(repo, kind, id)?, status: b'M', path: None })
    };
    let parents = vec![side(index_kind, entry.id)?, side(tree_kind, tree_id)?];
    let id = repo.object_hash().null();
    // `p->mode` is `get_stat_data()`'s `ce_mode_from_stat()` answer, which
    // `show_raw_diff()` prints; the patch takes the mode the file's own `lstat()`
    // gives when it reads the result (combine-diff.c:1079).
    let (patch_kind, bytes, result_deleted, convert_result) =
        combined_worktree_result(repo, workdir, &d.path, Some(result_kind), id, &parents)?;
    Ok(Some(CombinedPath {
        path: d.path.clone(),
        kind: Some(result_kind),
        patch_kind,
        result_deleted,
        convert_result,
        binary: None,
        id,
        bytes,
        parents,
    }))
}

/// [`oneway_combined_path`] for one pair `git diff-index -c|--cc <tree-ish>` queued.
/// `cmd_diff_index()` reaches the same `run_diff_index()` (builtin/diff-index.c:68)
/// that `git diff <rev>` does, so `show_modified()`'s combined arm (diff-lib.c:408-424)
/// decides the same way for both verbs.
///
/// `tree` is `old_entry`'s mode and id; `stat` is what `get_stat_data()` handed
/// back — the index entry's id, or the null id with `ce_mode_from_stat()`'s mode
/// when the file's stat no longer matches it (diff-lib.c:337-343). `unmerged` is a
/// conflicted index path, which `unpack_trees()` hands over as its lowest stage.
pub(crate) fn diff_index_combined_path(
    repo: &gix::Repository,
    index: &gix::index::State,
    path: &BString,
    tree: (u32, ObjectId),
    stat: (u32, ObjectId),
    unmerged: bool,
) -> Result<Option<CombinedPath>> {
    let (Some(tree_kind), Some(stat_kind)) = (mode_kind(tree.0), mode_kind(stat.0)) else {
        return Ok(None);
    };
    let new = match stat.1.is_null() {
        true => NewSide::Worktree(stat_kind),
        false => NewSide::Blob(stat.1, stat_kind),
    };
    let mut d = Delta::plain(path.clone(), Some((tree.1, tree_kind)), new);
    d.unmerged = unmerged;
    // `match_stat_with_submodule()` called a gitlink changed because its submodule's
    // `HEAD` moved off the recorded commit (read-cache.c:268-284); the walk's
    // worktree side names that `HEAD`.
    if stat_kind == EntryKind::Commit && stat.1.is_null() {
        d.new_commit = repo
            .workdir()
            .and_then(|w| gix::open(w.join(gix::path::from_bstr(path.as_bstr()))).ok())
            .and_then(|sub| sub.head_id().ok().map(|h| h.detach()));
    }
    oneway_combined_path(repo, index, &d)
}

/// What `show_combined_diff()` (combine-diff.c:1284-1296) printed for the paths
/// [`diff_index_combined_path`] took out of `git diff-index`'s queue, while the walk
/// was still running and so ahead of everything `diff_flush()` prints: a
/// `show_raw_diff()` record each under `--raw`/`--name-only`/`--name-status`,
/// otherwise `show_patch_diff()` under `-p`, and nothing for any other format.
///
/// The patch reads each path first ([`convert_combined_results`]: the textconv
/// program under `--textconv`, `convert_to_git()` otherwise); a path that dies
/// there leaves the sections ahead of it in the returned bytes and its fatal beside
/// them, and the queue is never flushed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn diff_index_combined_output(
    repo: &gix::Repository,
    set: &mut [CombinedPath],
    (raw, name_only, name_status, patch): (bool, bool, bool, bool),
    raw_abbrev: usize,
    z: bool,
    full_index: bool,
    combined_all_paths: bool,
    ctx: u32,
    dense: bool,
    (a_prefix, b_prefix): (&[u8], &[u8]),
    line_prefix: &[u8],
    colors: &diff_color::DiffColors,
    allow_textconv: bool,
    xdl: CombinedXdl,
) -> Result<(Vec<u8>, Option<anyhow::Error>)> {
    let mut out: Vec<u8> = Vec::new();
    if raw || name_only || name_status {
        let fmt = match (raw, name_status) {
            (true, _) => F_RAW,
            (false, true) => F_NAME_STATUS,
            (false, false) => F_NAME,
        };
        for cp in set.iter() {
            render_combined_raw_at(&mut out, cp, fmt, raw_abbrev, z, line_prefix, combined_all_paths);
        }
        return Ok((out, None));
    }
    if !patch {
        return Ok((out, None));
    }
    let died = convert_combined_results(repo, set, allow_textconv, true)?;
    let shown = died.as_ref().map_or(set.len(), |(at, _)| *at);
    let hash_len = repo.object_hash().len_in_hex();
    let abbrev = match full_index {
        true => hash_len,
        false => crate::abbrev::configured_abbrev(repo, hash_len),
    };
    out = combined_patch(
        &set[..shown],
        ctx,
        dense,
        abbrev,
        a_prefix,
        b_prefix,
        line_prefix,
        colors,
        combined_all_paths,
        true,
        xdl,
    )?;
    Ok((out, died.map(|(_, e)| e)))
}

/// The combined half of `diff_tree_combined()` (combine-diff.c:1606-1626) for
/// `git diff <result> <parent>...`: the raw/name formats, then — separated by a
/// blank line from whatever came before it — the combined patch.
///
/// `separator` carries `needsep` in and out: the stat formats the caller already
/// rendered set it, the raw formats set it here, and the patch consumes it.
#[allow(clippy::too_many_arguments)]
fn emit_combined(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    req: &CombinedRequest,
    paths: &[String],
    ctx: u32,
    r: &Render,
    separator: &mut bool,
    line_prefix: &[u8],
    colors: &diff_color::DiffColors,
    allow_textconv: bool,
    xdl: CombinedXdl,
) -> Result<()> {
    // `-s` / `--no-patch` is an assignment, so it leaves nothing to serve unless a
    // later format flag put a bit back.
    if req.fmt & !F_NO_OUTPUT == 0 {
        return Ok(());
    }

    let result_tree = repo.rev_parse_single(req.result.as_str())?.object()?.peel_to_tree()?;
    let mut parent_trees: Vec<gix::Tree<'_>> = Vec::with_capacity(req.parents.len());
    for p in &req.parents {
        parent_trees.push(repo.rev_parse_single(p.as_str())?.object()?.peel_to_tree()?);
    }
    let mut set = combined_path_set(repo, &result_tree, &parent_trees, paths)?;
    // `if (num_paths)`: an empty intersection prints neither a separator nor a patch,
    // however much the first-parent stat formats already wrote.
    if set.is_empty() {
        return Ok(());
    }
    // Reversing pairs does not change *which* paths differ, only which side of each
    // one is the pre-image, so the intersection above is built first either way.
    if req.reverse {
        reverse_combined(&mut set);
    }

    if req.fmt & (F_RAW | F_NAME | F_NAME_STATUS) != 0 {
        for cp in &set {
            render_combined_raw(out, cp, req.fmt, r, line_prefix);
        }
        *separator = true;
    }

    if req.fmt & F_PATCH != 0 {
        if let Some((_, died)) = convert_combined_results(repo, &mut set, allow_textconv, false)? {
            return Err(died);
        }
        if *separator {
            // `printf("%s%c", diff_line_prefix(opt), opt->line_termination)`
            // (combine-diff.c:1621): under `-z` that terminator is a NUL.
            out.extend_from_slice(line_prefix);
            out.push(if r.z { 0 } else { b'\n' });
        }
        let abbrev = if r.full_index {
            r.hash_kind.len_in_hex()
        } else {
            crate::abbrev::configured_abbrev(repo, r.hash_kind.len_in_hex())
        };
        out.extend_from_slice(&combined_patch(
            &set,
            ctx,
            req.dense,
            abbrev,
            &req.a_prefix,
            &req.b_prefix,
            line_prefix,
            colors,
            false,
            false,
            xdl,
        )?);
    }
    Ok(())
}

/// The paths a merge's *combined* pair list holds, with one status letter per
/// parent — what `--name-only`/`--name-status` report for a merge under `-c`
/// (`show_raw_diff()` on a `combine_diff_path`). A path is listed only when the
/// result differs from every parent, the same filter the combined patch uses; the
/// stat formats do not go through here, because git leaves those on the
/// first-parent diff.
///
/// The third element is each parent's name for the path under
/// `--combined-all-paths` (`show_raw_diff()`, combine-diff.c:1268-1274): the
/// parent's own name for a rename or copy, the result path otherwise.
pub(crate) fn merge_combined_names(
    repo: &gix::Repository,
    commit: ObjectId,
    parents: &[ObjectId],
    paths: &[String],
    combined_all_paths: bool,
    scan: Option<&GenericScan>,
) -> Result<Vec<(BString, String, Vec<BString>)>> {
    let result_tree = repo.find_commit(commit)?.tree()?;
    let mut parent_trees: Vec<gix::Tree<'_>> = Vec::with_capacity(parents.len());
    for p in parents {
        parent_trees.push(repo.find_commit(*p)?.tree()?);
    }

    let set = tree_combined_path_set(repo, &result_tree, &parent_trees, paths, scan, combined_all_paths)?;
    Ok(set
        .into_iter()
        .map(|cp| {
            let letters = cp.parents.iter().map(|p| char::from(p.status)).collect();
            let names = cp.parents.iter().map(|p| p.path.clone().unwrap_or_else(|| cp.path.clone())).collect();
            (cp.path, letters, names)
        })
        .collect())
}

/// `diff_tree_combined()`'s refusal of `-I`, made before the commit's own header
/// (combine-diff.c:1495-1497).
pub(crate) const COMBINED_IGNORE_LINES: &str =
    "combined diff and '--ignore-matching-lines' cannot be used together";

/// The four `show_combined_header()` inputs that are not the path set: git reads
/// them straight off `diff_options`/`rev_info` (combine-diff.c:931-933, :985).
///
/// ```c
/// int abbrev = opt->flags.full_index ? the_hash_algo->hexsz : DEFAULT_ABBREV;
/// const char *a_prefix = opt->a_prefix ? opt->a_prefix : "a/";
/// const char *b_prefix = opt->b_prefix ? opt->b_prefix : "b/";
/// …
/// if (rev->combined_all_paths) { … }
/// ```
#[derive(Clone)]
pub(crate) struct CombinedHeaderOpts {
    /// `opt->flags.full_index`: the `index` line prints every id in full.
    pub(crate) full_index: bool,
    /// `opt->a_prefix ? : "a/"` — `--no-prefix` makes it empty.
    pub(crate) a_prefix: Vec<u8>,
    /// `opt->b_prefix ? : "b/"`.
    pub(crate) b_prefix: Vec<u8>,
    /// `rev->combined_all_paths`: one `--- <prefix><path>` per parent.
    pub(crate) all_paths: bool,
    /// `opt->flags.allow_textconv` (combine-diff.c:1034-1035).
    pub(crate) textconv: bool,
    /// `find_paths_generic()`'s per-parent options when `need_generic_pathscan`
    /// holds, `None` for `find_paths_multitree()`: see [`PatchOpts::generic_scan`].
    pub(crate) scan: Option<GenericScan>,
    pub(crate) xdl: CombinedXdl,
}

impl Default for CombinedHeaderOpts {
    fn default() -> Self {
        CombinedHeaderOpts {
            full_index: false,
            a_prefix: b"a/".to_vec(),
            b_prefix: b"b/".to_vec(),
            all_paths: false,
            textconv: false,
            scan: None,
            xdl: CombinedXdl::default(),
        }
    }
}

impl CombinedHeaderOpts {
    /// The same fields as a caller that already parsed the diff options holds
    /// them. `--no-prefix` leaves the two prefixes empty, which is what git's null
    /// `a_prefix`/`b_prefix` fall back from.
    ///
    /// `log`/`show` swap `src_prefix`/`dst_prefix` under `-R` for the two-way
    /// patch, whose `builtin_diff()` hands the names over the other way round
    /// (diff.c:3841-3847). `show_combined_header()` reads `opt->a_prefix` and
    /// `opt->b_prefix` as configured (combine-diff.c:931-932), so the swap is
    /// undone here. `generic_filter` is the `-S`/`-G`/`--follow` part of
    /// `need_generic_pathscan`, which the patch options do not carry.
    pub(crate) fn from_patch_opts(
        repo: &gix::Repository,
        o: &PatchOpts,
        all_paths: bool,
        generic_filter: bool,
    ) -> Self {
        let (a_prefix, b_prefix) = match o.reverse {
            true => (o.dst_prefix.clone(), o.src_prefix.clone()),
            false => (o.src_prefix.clone(), o.dst_prefix.clone()),
        };
        CombinedHeaderOpts {
            full_index: o.full_index,
            a_prefix,
            b_prefix,
            all_paths,
            textconv: o.allow_textconv,
            scan: o.generic_scan(repo, generic_filter),
            xdl: CombinedXdl {
                ws: o.ws,
                algorithm: o.algorithm.unwrap_or(gix::diff::blob::Algorithm::Myers),
                indent_heuristic: o.indent_heuristic,
                blank_lines: o.blank_lines,
            },
        }
    }
}

/// One merge commit's combined patch, as `git log -c`/`--cc` shows it: the commit's
/// own tree against every parent's, with the header flavour `dense` selects.
pub(crate) fn merge_combined_patch(
    repo: &gix::Repository,
    commit: ObjectId,
    parents: &[ObjectId],
    paths: &[String],
    ctx: u32,
    dense: bool,
    hdr: &CombinedHeaderOpts,
) -> Result<Vec<u8>> {
    merge_combined_patch_painted(
        repo,
        commit,
        parents,
        paths,
        ctx,
        dense,
        &diff_color::DiffColors::disabled(),
        hdr,
    )
}

/// [`merge_combined_patch`] with the palette `dump_sline()` paints with.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_combined_patch_painted(
    repo: &gix::Repository,
    commit: ObjectId,
    parents: &[ObjectId],
    paths: &[String],
    ctx: u32,
    dense: bool,
    colors: &diff_color::DiffColors,
    hdr: &CombinedHeaderOpts,
) -> Result<Vec<u8>> {
    let result_tree = repo.find_commit(commit)?.tree()?;
    let mut parent_trees: Vec<gix::Tree<'_>> = Vec::with_capacity(parents.len());
    for p in parents {
        parent_trees.push(repo.find_commit(*p)?.tree()?);
    }
    combined_trees_patch_painted(repo, &result_tree, &parent_trees, paths, ctx, dense, colors, hdr)
}

/// The combined diff of `result_tree` against every parent tree, with the header
/// flavour chosen: `diff --cc` for the dense form and
/// `diff --combined` for a bare `-c` (`show_combined_header()` prints whichever
/// `opt->flags.dense_combined_merges` selected).
pub(crate) fn combined_trees_patch_headed(
    repo: &gix::Repository,
    result_tree: &gix::Tree<'_>,
    parent_trees: &[gix::Tree<'_>],
    paths: &[String],
    ctx: u32,
    dense: bool,
    hdr: &CombinedHeaderOpts,
) -> Result<Vec<u8>> {
    combined_trees_patch_painted(
        repo,
        result_tree,
        parent_trees,
        paths,
        ctx,
        dense,
        &diff_color::DiffColors::disabled(),
        hdr,
    )
}

/// [`combined_trees_patch_headed`] with the palette `dump_sline()` paints with, for
/// the callers that colorize (`git show --color-words` on a merge).
#[allow(clippy::too_many_arguments)]
pub(crate) fn combined_trees_patch_painted(
    repo: &gix::Repository,
    result_tree: &gix::Tree<'_>,
    parent_trees: &[gix::Tree<'_>],
    paths: &[String],
    ctx: u32,
    dense: bool,
    colors: &diff_color::DiffColors,
    hdr: &CombinedHeaderOpts,
) -> Result<Vec<u8>> {
    let mut set = tree_combined_path_set(repo, result_tree, parent_trees, paths, hdr.scan.as_ref(), hdr.all_paths)?;
    if let Some((_, died)) = convert_combined_results(repo, &mut set, hdr.textconv, false)? {
        return Err(died);
    }
    // `show_combined_header()` (combine-diff.c:933): `opt->flags.full_index` picks
    // the whole hex, everything else `DEFAULT_ABBREV` — which `core.abbrev` moves.
    let hexsz = repo.object_hash().len_in_hex();
    let abbrev = match hdr.full_index {
        true => hexsz,
        false => crate::abbrev::configured_abbrev(repo, hexsz),
    };
    combined_patch(
        &set,
        ctx,
        dense,
        abbrev,
        &hdr.a_prefix,
        &hdr.b_prefix,
        b"",
        colors,
        hdr.all_paths,
        false,
        hdr.xdl,
    )
}

/// `show_patch_diff()` (combine-diff.c:1015) over an already-built path set: one
/// `show_combined_header()` plus `dump_sline()` per path that has hunks to show or
/// a mode that differs from a parent's.
///
/// `abbrev` is `show_combined_header()`'s own
/// `opt->flags.full_index ? the_hash_algo->hexsz : DEFAULT_ABBREV`
/// (combine-diff.c:933) — the `index` line here answers to `--full-index` but not
/// to `--abbrev`, which only reaches the raw format.
///
/// `a_prefix`/`b_prefix` are `opt->a_prefix ? : "a/"` and `opt->b_prefix ? : "b/"`
/// (combine-diff.c:931-932), which `--no-prefix` and `--src-prefix`/`--dst-prefix`
/// replace.
///
/// `line_prefix` goes on every line except the `mode <old>..<new>` one:
/// `show_combined_header()` prints that continuation with a bare `printf("mode ")`
/// (combine-diff.c:971), so `--line-prefix` misses it. Callers that prefix their
/// whole output afterwards pass an empty prefix here.
#[allow(clippy::too_many_arguments)]
fn combined_patch(
    set: &[CombinedPath],
    ctx: u32,
    dense: bool,
    abbrev: usize,
    a_prefix: &[u8],
    b_prefix: &[u8],
    line_prefix: &[u8],
    colors: &diff_color::DiffColors,
    combined_all_paths: bool,
    // `working_tree_file` (combine-diff.c:1014): the result was read from the
    // file in the worktree, and its header is printed whether or not a hunk
    // survived `make_hunks()` (combine-diff.c:1206).
    working_tree_file: bool,
    xdl: CombinedXdl,
) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    for cp in set {
        // `show_patch_diff()` handles every `num_parent` alike (combine-diff.c:1015).
        let m = Marks::new(cp.parents.len());
        // `buffer_is_binary()` over the result and every parent (combine-diff.c:
        // 1132-1147): a binary path gets the header without its `---`/`+++` pair and
        // `Binary files differ`, and no line diff is run for it.
        // The path's driver answers first (combine-diff.c:1129-1132).
        let binary = cp
            .binary
            .unwrap_or_else(|| looks_binary(&cp.bytes) || cp.parents.iter().any(|p| looks_binary(&p.bytes)));
        // `deleted_file:` (combine-diff.c:1111-1116): a worktree result that `lstat()`
        // cannot find is `result_deleted`, which `combine_diff()` and `dump_sline()`
        // both return on at once (combine-diff.c:436-437, 767-768) — the header is
        // all such a path prints.
        let result_deleted = cp.result_deleted;
        let (sline, cnt) = match binary || result_deleted {
            true => (Vec::new(), 0),
            false => {
                let parents: Vec<_> = cp.parents.iter().map(|p| (p.id, p.bytes.as_slice())).collect();
                build_combined_sline(&cp.bytes, &parents, ctx, dense, xdl)
            }
        };
        let show_hunks = !binary && !result_deleted && sline_has_marks(m, &sline, cnt);
        // `for (i = 0; i < num_parent; i++) if (elem->parent[i].mode != elem->mode)`
        // (combine-diff.c:1123-1128).
        let mode_differs = cp.parents.iter().any(|p| p.kind != cp.patch_kind);
        // `if (show_hunks || mode_differs || working_tree_file)` (combine-diff.c:1206):
        // a path whose content matches a parent but whose mode does not still gets a
        // header, with no hunks under it.
        if !binary && !show_hunks && !mode_differs && !working_tree_file {
            continue;
        }

        // ---- `show_combined_header()` (combine-diff.c:922) ------------------
        out.extend_from_slice(line_prefix);
        push_str(&mut out, if dense { "diff --cc " } else { "diff --combined " });
        out.extend_from_slice(&quoted_name(&cp.path));
        out.push(b'\n');
        out.extend_from_slice(line_prefix);
        push_str(&mut out, "index ");
        for (i, p) in cp.parents.iter().enumerate() {
            if i != 0 {
                out.push(b',');
            }
            push_str(&mut out, &p.id.to_hex_with_len(abbrev).to_string());
        }
        push_str(&mut out, "..");
        push_str(&mut out, &cp.id.to_hex_with_len(abbrev).to_string());
        out.push(b'\n');

        // `deleted` is "the result has no mode"; `added` is "and nobody had it",
        // i.e. every parent reported the path as added (combine-diff.c:958-983).
        let mut added = false;
        let mut deleted = false;
        if mode_differs {
            deleted = cp.patch_kind.is_none();
            added = !deleted && cp.parents.iter().all(|p| p.status == b'A');
            if added {
                out.extend_from_slice(line_prefix);
                push_str(&mut out, "new file mode ");
                push_str(&mut out, &mode_octal(cp.patch_kind));
            } else {
                if deleted {
                    out.extend_from_slice(line_prefix);
                    push_str(&mut out, "deleted file ");
                }
                push_str(&mut out, "mode ");
                for (i, p) in cp.parents.iter().enumerate() {
                    if i != 0 {
                        out.push(b',');
                    }
                    push_str(&mut out, &mode_octal(p.kind));
                }
                if cp.patch_kind.is_some() {
                    push_str(&mut out, "..");
                    push_str(&mut out, &mode_octal(cp.patch_kind));
                }
            }
            out.push(b'\n');
        }

        // `show_combined_header(..., 0)` then a bare `printf()` (combine-diff.c:
        // 1148-1153): no `---`/`+++` and no line prefix.
        if binary {
            push_str(&mut out, "Binary files differ\n");
            continue;
        }

        // `if (rev->combined_all_paths)` (combine-diff.c:988-1005): one `---` line
        // per parent, each naming the path as that parent knew it (`p->parent[i].path`,
        // set for a rename or copy, else the result path) — and `/dev/null` for a
        // parent that reports the path as added. Without the option it is the single
        // line git prints, `/dev/null` only when *every* parent added it.
        if combined_all_paths {
            for p in &cp.parents {
                match p.status == b'A' {
                    true => dump_quoted_path(&mut out, line_prefix, b"--- ", b"/dev/null"),
                    false => dump_quoted_path(
                        &mut out,
                        line_prefix,
                        b"--- ",
                        &quote_one(a_prefix, p.path.as_ref().unwrap_or(&cp.path)),
                    ),
                }
            }
        } else if added {
            dump_quoted_path(&mut out, line_prefix, b"--- ", b"/dev/null");
        } else {
            dump_quoted_path(&mut out, line_prefix, b"--- ", &quote_one(a_prefix, &cp.path));
        }
        if deleted {
            dump_quoted_path(&mut out, line_prefix, b"+++ ", b"/dev/null");
        } else {
            dump_quoted_path(&mut out, line_prefix, b"+++ ", &quote_one(b_prefix, &cp.path));
        }
        // `dump_sline()` prefixes every line it prints (combine-diff.c:809, 841,
        // 853), which a whole-buffer pass over its output reproduces.
        let mut hunks: Vec<u8> = Vec::new();
        if !result_deleted {
            dump_sline(m, &mut hunks, &sline, cnt, ctx);
        }
        out.extend_from_slice(&apply_line_prefix(hunks, line_prefix));
    }
    // Every path of one set has the same parents, so one count paints them all.
    let num_parent = set.first().map_or(0, |cp| cp.parents.len());
    Ok(colorize_combined(out, colors, line_prefix, num_parent))
}

/// The lines of an unprefixed combined patch (as [`combined_patch`] renders it for
/// a caller that prefixes afterwards) that git writes with a bare `printf()`, so
/// that neither `--line-prefix` nor a `--graph` padding row reaches them:
/// `show_combined_header()`'s `printf("mode ")` continuation (combine-diff.c:971;
/// a deletion's line opens with the prefixed `deleted file ` and is not one of
/// these) and `show_patch_diff()`'s `printf("Binary files differ\n")`
/// (combine-diff.c:1150). Half-open byte ranges into `patch`, ascending.
///
/// Only a buffer holding nothing but a combined patch may be scanned: there every
/// other line opens with a header keyword, an `@`, an escape sequence, or
/// `num_parent` sign columns of `' '`/`-`/`+`, so neither shape can be mistaken.
/// The record assembly offsets these to wherever it places the patch.
pub(crate) fn combined_bare_spans(patch: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut at = 0;
    for line in patch.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"mode ") || line == b"Binary files differ\n" {
            spans.push((at, at + line.len()));
        }
        at += line.len();
    }
    spans
}

/// The palette `show_patch_diff()` and `dump_sline()` paint a combined section
/// with (combine-diff.c:1015-1230): `c_meta` on the `diff --cc`/`index`/mode and
/// `---`/`+++` lines, `c_frag` on the `@@@` header, and, for a body line, `c_old`
/// when any of its sign columns is `-`, `c_new` when any is `+`, and `c_plain`
/// otherwise. Every one of them closes with `c_reset` — which is why a context
/// line comes out as the text followed by a bare reset.
///
/// Applied as a pass over the assembled section because git writes the color after
/// `diff_line_prefix(opt)` and before the text; the prefix is already in place
/// here, so it is stepped over rather than re-emitted. With a disabled table every
/// lookup is the empty string and the pass copies the bytes through unchanged.
pub(crate) fn colorize_combined(
    out: Vec<u8>,
    colors: &diff_color::DiffColors,
    line_prefix: &[u8],
    num_parent: usize,
) -> Vec<u8> {
    let reset = colors.reset();
    if reset.is_empty() {
        return out;
    }
    let mut res: Vec<u8> = Vec::with_capacity(out.len());
    for line in out.split_inclusive(|&b| b == b'\n') {
        let (nl, body) = match line.strip_suffix(b"\n") {
            Some(b) => (true, b),
            None => (false, line),
        };
        let rest = body.strip_prefix(line_prefix).unwrap_or(body);
        let slot = if rest.starts_with(b"diff --cc ")
            || rest.starts_with(b"diff --combined ")
            || rest.starts_with(b"index ")
            || rest.starts_with(b"--- ")
            || rest.starts_with(b"+++ ")
            || rest.starts_with(b"new file mode ")
            || rest.starts_with(b"deleted file mode ")
        {
            diff_color::DiffSlot::Meta
        } else if rest.starts_with(b"mode ") {
            // `printf("mode ")` takes neither the line prefix nor `c_meta`; only the
            // closing `printf("%s\n", c_reset)` is painted (combine-diff.c:965-976).
            res.extend_from_slice(body);
            push_str(&mut res, reset);
            if nl {
                res.push(b'\n');
            }
            continue;
        } else if rest == b"Binary files differ" {
            // A bare `printf("Binary files differ\n")` (combine-diff.c:1150): no
            // color at all. A hunk body line always opens with its sign columns, so
            // it can never read this way.
            res.extend_from_slice(line);
            continue;
        } else if rest.starts_with(b"@") {
            // `c_frag` on the `@@@ ... @@@` range alone; a hunk comment after it is
            // `c_reset c_context " " c_reset c_func <comment>` (combine-diff.c:
            // 809-833), and the line closes with one `c_reset` either way.
            let close = [b" ".as_slice(), &b"@".repeat(num_parent + 1)].concat();
            let header_end = rest
                .windows(close.len())
                .position(|w| w == close.as_slice())
                .map_or(rest.len(), |at| at + close.len());
            let split = body.len() - rest.len();
            res.extend_from_slice(&body[..split]);
            push_str(&mut res, colors.get(diff_color::DiffSlot::Frag));
            res.extend_from_slice(&rest[..header_end]);
            if let Some(comment) = rest[header_end..].strip_prefix(b" ") {
                push_str(&mut res, reset);
                push_str(&mut res, colors.get(diff_color::DiffSlot::Context));
                res.push(b' ');
                push_str(&mut res, reset);
                push_str(&mut res, colors.get(diff_color::DiffSlot::Func));
                res.extend_from_slice(comment);
            }
            push_str(&mut res, reset);
            if nl {
                res.push(b'\n');
            }
            continue;
        } else {
            let signs = &rest[..num_parent.min(rest.len())];
            if signs.contains(&b'-') {
                diff_color::DiffSlot::Old
            } else if signs.contains(&b'+') {
                diff_color::DiffSlot::New
            } else {
                diff_color::DiffSlot::Context
            }
        };
        let split = body.len() - rest.len();
        res.extend_from_slice(&body[..split]);
        push_str(&mut res, colors.get(slot));
        // `show_line_to_eol()` (combine-diff.c:740-750) prints a body line's trailing
        // CR after `c_reset`, not before it.
        let is_body = matches!(
            slot,
            diff_color::DiffSlot::Old | diff_color::DiffSlot::New | diff_color::DiffSlot::Context
        );
        match rest.strip_suffix(b"\r").filter(|_| is_body) {
            Some(text) => {
                res.extend_from_slice(text);
                push_str(&mut res, reset);
                res.push(b'\r');
            }
            None => {
                res.extend_from_slice(rest);
                push_str(&mut res, reset);
            }
        }
        if nl {
            res.push(b'\n');
        }
    }
    res
}

/// `run_diff()`'s unmerged arm (diff.c:4962-4966): a queued `U` pair prints the
/// notice and nothing else. The combined patch of a conflicted path is not a
/// queued pair at all — `run_diff_files()` prints it through `show_combined_diff()`
/// before the queue is flushed (see [`collect_index_worktree`]).
fn render_unmerged(out: &mut Vec<u8>, delta: &Delta) {
    push_str(out, "* Unmerged path ");
    // `name` is `p->one->path` (diff.c:5013), a rename source's when the pair took one.
    out.extend_from_slice(delta.old_path());
    out.push(b'\n');
}

fn blob_bytes(repo: &gix::Repository, id: ObjectId) -> Result<Vec<u8>> {
    Ok(repo.find_object(id)?.detach().data)
}

/// `grab_blob()` (combine-diff.c:304-335) without its textconv arm: a gitlink parent
/// reads as its `Subproject commit` line, a null id as an empty (deleted) blob, and
/// anything else as the object itself.
fn grab_blob(repo: &gix::Repository, kind: EntryKind, id: ObjectId) -> Result<Vec<u8>> {
    match kind {
        EntryKind::Commit => Ok(format!("Subproject commit {id}\n").into_bytes()),
        _ if id.is_null() => Ok(Vec::new()),
        _ => blob_bytes(repo, id),
    }
}

/// `coalesce_lines()`: LCS-merge `fresh` (the lines parent `parent` lost) into the
/// already-merged `base`, so a line lost by several parents is shown once.
fn coalesce_lines(base: &mut Vec<LostLine>, fresh: Vec<Vec<u8>>, parent: usize, ws: Whitespace) {
    if fresh.is_empty() {
        return;
    }
    if base.is_empty() {
        *base = fresh
            .into_iter()
            .map(|line| LostLine {
                line,
                parent_map: 1u64 << parent,
            })
            .collect();
        return;
    }
    let (n, m) = (base.len(), fresh.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    // 0 = BASE, 1 = NEW, 2 = MATCH — the same encoding `combine-diff.c` uses.
    let mut dir = vec![vec![0u8; m + 1]; n + 1];
    for d in dir.iter_mut() {
        d[0] = 0;
    }
    for cell in dir[0].iter_mut().skip(1) {
        *cell = 1;
    }
    for i in 1..=n {
        for j in 1..=m {
            if match_string_spaces(&base[i - 1].line, &fresh[j - 1], ws) {
                lcs[i][j] = lcs[i - 1][j - 1] + 1;
                dir[i][j] = 2;
            } else if lcs[i][j - 1] >= lcs[i - 1][j] {
                lcs[i][j] = lcs[i][j - 1];
                dir[i][j] = 1;
            } else {
                lcs[i][j] = lcs[i - 1][j];
                dir[i][j] = 0;
            }
        }
    }
    let mut merged: Vec<LostLine> = Vec::with_capacity(n + m);
    let (mut i, mut j) = (n, m);
    while i != 0 || j != 0 {
        match dir[i][j] {
            2 => {
                let mut ll = std::mem::replace(
                    &mut base[i - 1],
                    LostLine {
                        line: Vec::new(),
                        parent_map: 0,
                    },
                );
                ll.parent_map |= 1u64 << parent;
                merged.push(ll);
                i -= 1;
                j -= 1;
            }
            1 => {
                merged.push(LostLine {
                    line: fresh[j - 1].clone(),
                    parent_map: 1u64 << parent,
                });
                j -= 1;
            }
            _ => {
                merged.push(std::mem::replace(
                    &mut base[i - 1],
                    LostLine {
                        line: Vec::new(),
                        parent_map: 0,
                    },
                ));
                i -= 1;
            }
        }
    }
    merged.reverse();
    *base = merged;
}

/// The bits `make_hunks()`, `give_context()` and `dump_sline()` read off an
/// `sline` flag for `num_parent` parents (combine-diff.c:544-546, 610-611,
/// 756-757): bit `n` below `num_parent` is "parent `n` lacks this line", and the
/// two bits above them are `mark` and `no_pre_delete`. `unsigned long` in git, so
/// a 64-bit word here.
#[derive(Clone, Copy)]
pub(crate) struct Marks {
    num_parent: usize,
    /// `all_mask = (1UL<<num_parent) - 1`.
    all: u64,
    /// `mark = (1UL<<num_parent)`.
    mark: u64,
    /// `no_pre_delete = (2UL<<num_parent)`.
    no_pre_delete: u64,
}

impl Marks {
    pub(crate) fn new(num_parent: usize) -> Self {
        Self {
            num_parent,
            all: (1u64 << num_parent) - 1,
            mark: 1u64 << num_parent,
            no_pre_delete: 2u64 << num_parent,
        }
    }
}

fn interesting(sl: &SLine, m: Marks) -> bool {
    sl.flag & m.all != 0 || !sl.lost.is_empty()
}

/// `adjust_hunk_tail()`.
fn adjust_hunk_tail(m: Marks, sline: &[SLine], hunk_begin: usize, i: usize) -> usize {
    if hunk_begin < i && sline[i - 1].flag & m.all == 0 {
        i - 1
    } else {
        i
    }
}

/// `find_next()`.
fn find_next(m: Marks, sline: &[SLine], i: usize, cnt: usize, look_for_uninteresting: bool) -> usize {
    let mut i = i;
    while i <= cnt {
        let marked = sline[i].flag & m.mark != 0;
        if look_for_uninteresting != marked {
            return i;
        }
        i += 1;
    }
    i
}

/// `give_context()`.
fn give_context(m: Marks, sline: &mut [SLine], cnt: usize, context: usize) {
    let mut i = find_next(m, sline, 0, cnt, false);
    if cnt < i {
        return;
    }
    while i <= cnt {
        let mut j = i.saturating_sub(context);
        while j < i {
            if sline[j].flag & m.mark == 0 {
                sline[j].flag |= m.no_pre_delete;
            }
            sline[j].flag |= m.mark;
            j += 1;
        }
        loop {
            let mut j = find_next(m, sline, i, cnt, true);
            if cnt < j {
                return;
            }
            let k = find_next(m, sline, j, cnt, false);
            j = adjust_hunk_tail(m, sline, i, j);
            if k < j + context {
                while j < k {
                    sline[j].flag |= m.mark;
                    j += 1;
                }
                i = k;
                continue;
            }
            i = k;
            let mut j2 = j;
            let end = (j + context).min(cnt + 1);
            while j2 < end {
                sline[j2].flag |= m.mark;
                j2 += 1;
            }
            break;
        }
    }
}

/// `make_hunks()` (combine-diff.c:607-745). `dense` is `rev->dense_combined_merges`
/// (combine-diff.c:1204): `--cc` sets it and `-c` does not.
fn make_hunks(m: Marks, sline: &mut [SLine], cnt: usize, context: u32, dense: bool) {
    let context = context as usize;
    for sl in sline.iter_mut().take(cnt + 1) {
        if interesting(sl, m) {
            sl.flag |= m.mark;
        } else {
            sl.flag &= !m.mark;
        }
    }

    // `if (!dense) return give_context(sline, cnt, num_parent);` (combine-diff.c:621).
    // A bare `-c` stops here: every interesting line keeps its mark, so a hunk only
    // one parent changed still shows.
    if !dense {
        give_context(m, sline, cnt, context);
        return;
    }

    // Drop hunks whose every line differs from the same single set of parents:
    // those are changes only one side made, which `--cc` elides.
    let mut i = 0usize;
    while i <= cnt {
        while i <= cnt && sline[i].flag & m.mark == 0 {
            i += 1;
        }
        if cnt < i {
            break;
        }
        let hunk_begin = i;
        let mut j = i + 1;
        while j <= cnt {
            if sline[j].flag & m.mark == 0 {
                // Look past the gap: another marked line within `context` continues it.
                let mut la = adjust_hunk_tail(m, sline, hunk_begin, j);
                la = (la + context).min(cnt + 1);
                let mut contin = false;
                while la > 0 && j < la {
                    la -= 1;
                    if sline[la].flag & m.mark != 0 {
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

        let mut same_diff: u64 = 0;
        let mut has_interesting = false;
        for sl in sline.iter().take(hunk_end).skip(i) {
            if has_interesting {
                break;
            }
            let this_diff = sl.flag & m.all;
            if this_diff != 0 {
                if same_diff == 0 {
                    same_diff = this_diff;
                } else if same_diff != this_diff {
                    has_interesting = true;
                    break;
                }
            }
            for ll in &sl.lost {
                if has_interesting {
                    break;
                }
                if same_diff == 0 {
                    same_diff = ll.parent_map;
                } else if same_diff != ll.parent_map {
                    has_interesting = true;
                }
            }
        }

        if !has_interesting && same_diff != m.all {
            for sl in sline.iter_mut().take(hunk_end).skip(hunk_begin) {
                sl.flag &= !m.mark;
            }
        }
        i = hunk_end;
    }

    give_context(m, sline, cnt, context);
}

/// `hunk_comment_line()` (combine-diff.c:730-738): a result line opening with an
/// ASCII letter, `_` or `$` can name the combined hunks after it. The diff driver's
/// `funcname`/`xfuncname` plays no part: `show_patch_diff()` looks the driver up
/// for `binary` and `textconv` alone (combine-diff.c:1031-1035).
pub(crate) fn is_hunk_comment_line(bol: &[u8]) -> bool {
    matches!(bol.first(), Some(&ch) if ch.is_ascii_alphabetic() || ch == b'_' || ch == b'$')
}

/// The part of a hunk comment line the `@@@` header carries (combine-diff.c:
/// 816-830): its bytes up to, but not including, the last non-space byte among
/// the first 40, since `putchar(hunk_comment[i])` runs only while
/// `i < comment_end`. Empty when `comment_end` stays 0, which prints nothing,
/// not even the separating space.
pub(crate) fn combined_hunk_comment(bol: &[u8]) -> &[u8] {
    let mut comment_end = 0usize;
    for (i, &ch) in bol.iter().take(40).enumerate() {
        if ch == 0 || ch == b'\n' {
            break;
        }
        if !super::remote_fd::is_git_space(ch) {
            comment_end = i;
        }
    }
    &bol[..comment_end]
}

/// `dump_sline()`.
pub(crate) fn dump_sline(m: Marks, out: &mut Vec<u8>, sline: &[SLine], cnt: usize, context: u32) {
    let mut lno = 0usize;
    loop {
        // `hunk_comment` starts over for every hunk and follows the unmarked lines
        // scanned on the way to it (combine-diff.c:772-778).
        let mut hunk_comment: Option<&[u8]> = None;
        while lno <= cnt && sline[lno].flag & m.mark == 0 {
            if is_hunk_comment_line(&sline[lno].bol) {
                hunk_comment = Some(&sline[lno].bol);
            }
            lno += 1;
        }
        if cnt < lno {
            break;
        }
        let mut hunk_end = lno + 1;
        while hunk_end <= cnt && sline[hunk_end].flag & m.mark != 0 {
            hunk_end += 1;
        }
        let mut rlines = hunk_end - lno;
        if cnt < hunk_end {
            rlines -= 1; // pointing at the last delete hunk
        }
        let mut null_context = 0usize;
        if context == 0 {
            for sl in sline.iter().take(hunk_end).skip(lno) {
                if sl.flag & (m.mark - 1) == 0 {
                    null_context += 1;
                }
            }
            rlines = rlines.saturating_sub(null_context);
        }

        out.extend_from_slice(&b"@".repeat(m.num_parent + 1));
        for n in 0..m.num_parent {
            let l0 = sline[lno].p_lno[n];
            let l1 = sline[hunk_end].p_lno[n];
            push_str(
                out,
                &format!(" -{l0},{}", l1 as i64 - l0 as i64 - null_context as i64),
            );
        }
        push_str(out, &format!(" +{},{rlines} ", lno + 1));
        out.extend_from_slice(&b"@".repeat(m.num_parent + 1));
        // `printf("%s%s %s%s", c_reset, c_context, c_reset, c_func)` ahead of the
        // comment (combine-diff.c:825-827); [`colorize_combined`] paints it.
        let comment = hunk_comment.map(combined_hunk_comment).unwrap_or_default();
        if !comment.is_empty() {
            out.push(b' ');
            out.extend_from_slice(comment);
        }
        out.push(b'\n');

        while lno < hunk_end {
            let sl = &sline[lno];
            lno += 1;
            if sl.flag & m.no_pre_delete == 0 {
                for ll in &sl.lost {
                    for n in 0..m.num_parent {
                        out.push(if ll.parent_map & (1u64 << n) != 0 { b'-' } else { b' ' });
                    }
                    out.extend_from_slice(&ll.line);
                    out.push(b'\n');
                }
            }
            if cnt < lno {
                break;
            }
            if sl.flag & (m.mark - 1) == 0 && context == 0 {
                // Only there to hang lost lines in front of; not shown at -U0.
                continue;
            }
            for n in 0..m.num_parent {
                out.push(if sl.flag & (1u64 << n) != 0 { b'+' } else { b' ' });
            }
            out.extend_from_slice(&sl.bol);
            out.push(b'\n');
        }
    }
}

// ---------------------------------------------------------------------------
// unified-diff hunk sink
// ---------------------------------------------------------------------------

/// Format one side of a hunk header (`@@ -<here> +<here> @@`), omitting the length when
/// it is 1 and using the pre-hunk line number when it is 0, exactly like `git diff`.
fn fmt_range(start: u32, len: u32) -> String {
    match len {
        1 => format!("{start}"),
        0 => format!("{},0", start.saturating_sub(1)),
        _ => format!("{start},{len}"),
    }
}

/// A [`ConsumeHunk`] sink that renders unified-diff hunks into a byte buffer.
///
/// The tokens the differ compares may be whitespace-normalized (`-w` and friends),
/// so line *content* is taken from the original line tables instead, tracked by the
/// cursors the hunk header establishes.
struct PatchSink<'a> {
    buf: Vec<u8>,
    before: &'a [&'a [u8]],
    after: &'a [&'a [u8]],
    /// `xecfg->find_func`: the path's userdiff driver funcname pattern, when it has
    /// one. `None` leaves git's built-in [`def_ff`] in charge.
    funcname: Option<&'a crate::userdiff::FuncName>,
    /// git's `funclineprev`: the line the previous hunk's search started from, and
    /// the limit for the next one, so a heading is never scanned for twice.
    func_prev: i64,
    /// git's `func_line`, which lives across the whole file rather than one hunk.
    /// A search that finds nothing leaves it alone, so a hunk deep inside a long
    /// function keeps the heading found for the hunk above it — the search window
    /// stops at the previous hunk precisely because that answer is still good.
    func_text: Vec<u8>,
}

/// git's `def_ff` (xdiff/xemit.c:102-116): the default answer to "does this line
/// begin a section?" when no `diff=<driver>` attribute supplies a `funcname`
/// pattern. Every porcelain's hunk-header and function-context code goes through
/// this one copy.
///
/// A line qualifies when its first byte is an ASCII letter, `_`, or `$` — the
/// column-zero convention that C, shell, Rust and most other languages follow for
/// top-level definitions. The heading is [`crate::userdiff::clip_heading`]'s, so
/// `sz` = 1 answers only whether the line qualifies, the way `is_func_rec()` asks.
pub(crate) fn def_ff(rec: &[u8], sz: usize) -> Option<&[u8]> {
    let first = *rec.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return None;
    }
    Some(crate::userdiff::clip_heading(rec, sz))
}

/// git's `is_empty_rec()` (xdiff/xemit.c:159-167): a record, newline included, of
/// nothing but [`crate::userdiff::xdl_isspace`] bytes.
pub(crate) fn is_empty_rec(rec: &[u8]) -> bool {
    rec.iter().all(|&b| crate::userdiff::xdl_isspace(b))
}

/// The longest section heading git will keep: `struct func_line { char buf[80]; }`.
pub(crate) const FUNC_LINE_MAX: usize = 80;
/// git formats a hunk header into a 128-byte buffer and clips the heading to
/// whatever is left in it, so a long line number range shortens the heading.
pub(crate) const HUNK_HDR_MAX: usize = 128;

/// git's `get_func_line`: walk the pre-image from `start` toward `limit`
/// looking for a line that reads as a section heading. The direction follows
/// the endpoints — backward for the normal case where the previous hunk sits
/// above this one — and `limit` itself is never examined.
pub(crate) fn func_line<'a>(before: &[&'a [u8]], start: i64, limit: i64) -> Option<&'a [u8]> {
    func_line_with(None, before, start, limit)
}

/// [`func_line`] with `xecfg->find_func` supplied: a path whose `diff` gitattribute
/// selects a driver carrying a `funcname`/`xfuncname` pattern reads its headings off
/// that pattern instead of [`def_ff`], and a line the pattern rejects is simply not a
/// heading — there is no fall-back to the built-in heuristic.
pub(crate) fn func_line_with<'a>(
    ff: Option<&crate::userdiff::FuncName>,
    before: &[&'a [u8]],
    start: i64,
    limit: i64,
) -> Option<&'a [u8]> {
    let step: i64 = if start > limit { -1 } else { 1 };
    let mut l = start;
    while l != limit && l >= 0 && (l as usize) < before.len() {
        let rec = before[l as usize];
        let hit = match ff {
            Some(f) => f.find(rec, FUNC_LINE_MAX),
            None => def_ff(rec, FUNC_LINE_MAX),
        };
        if let Some(text) = hit {
            return Some(text);
        }
        l += step;
    }
    None
}

impl PatchSink<'_> {
    fn func_line(&self, start: i64, limit: i64) -> Option<&[u8]> {
        func_line_with(self.funcname, self.before, start, limit)
    }
}

impl ConsumeHunk for PatchSink<'_> {
    type Out = Vec<u8>;

    fn consume_hunk(&mut self, header: HunkHeader, lines: &[(DiffLineKind, &[u8])]) -> std::io::Result<()> {
        let mut hdr: Vec<u8> = Vec::with_capacity(HUNK_HDR_MAX);
        hdr.extend_from_slice(b"@@ -");
        hdr.extend_from_slice(fmt_range(header.before_hunk_start, header.before_hunk_len).as_bytes());
        hdr.extend_from_slice(b" +");
        hdr.extend_from_slice(fmt_range(header.after_hunk_start, header.after_hunk_len).as_bytes());
        hdr.extend_from_slice(b" @@");

        // The section heading: the nearest qualifying line at or above the hunk's
        // first pre-image line, searched no further back than the previous hunk's
        // own starting point. `before_hunk_start` is 1-based and git's `s1` is the
        // 0-based index of that same line.
        let s1 = header.before_hunk_start as i64 - 1;
        if let Some(func) = self.func_line(s1 - 1, self.func_prev) {
            self.func_text = func.to_vec();
        }
        self.func_prev = s1 - 1;
        if !self.func_text.is_empty() {
            // git clips the heading to what remains of its 128-byte header
            // buffer, reserving one byte for the newline.
            let room = HUNK_HDR_MAX.saturating_sub(hdr.len() + 2);
            hdr.push(b' ');
            hdr.extend_from_slice(&self.func_text[..self.func_text.len().min(room)]);
        }
        hdr.push(b'\n');
        self.buf.extend_from_slice(&hdr);

        let mut bi = header.before_hunk_start.saturating_sub(1) as usize;
        let mut ai = header.after_hunk_start.saturating_sub(1) as usize;
        for (kind, fallback) in lines {
            let (marker, content): (u8, &[u8]) = match kind {
                // `xdl_emit_diff()` emits every context record from `xe->xdf2`, the
                // *post-image* — all three context loops (pre, inter-change and post)
                // call `xdl_emit_record(&xe->xdf2, s2, " ", ecb)`. It only matters when
                // the two sides hold different bytes for a record the comparison called
                // equal, which is exactly what `-w`/`-b`/`--ignore-space-at-eol` do.
                DiffLineKind::Context => {
                    let c = self.after.get(ai).copied().unwrap_or(*fallback);
                    bi += 1;
                    ai += 1;
                    (b' ', c)
                }
                DiffLineKind::Remove => {
                    let c = self.before.get(bi).copied().unwrap_or(*fallback);
                    bi += 1;
                    (b'-', c)
                }
                DiffLineKind::Add => {
                    let c = self.after.get(ai).copied().unwrap_or(*fallback);
                    ai += 1;
                    (b'+', c)
                }
            };
            self.buf.push(marker);
            self.buf.extend_from_slice(content);
            // Tokens keep their line terminator; a token without one is the last line
            // of a file that lacks a trailing newline.
            if content.last() != Some(&b'\n') {
                self.buf.push(b'\n');
                self.buf.extend_from_slice(b"\\ No newline at end of file\n");
            }
        }
        Ok(())
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// `whitespace_rule()` (ws.c:82-110 at v2.55.0): the rule set that applies to one
/// path, which is the `whitespace` gitattribute when the path has one and
/// `core.whitespace` when it does not.
///
/// git holds one `static struct attr_check *attr_whitespace_rule` for the whole
/// process and asks it per path; this is the same amortisation scoped to one
/// command. `--check` resolves it through `attr_path` — the post-image name of the
/// pair, or the pre-image name when the two agree (`run_checkdiff()`,
/// diff.c:5112-5133 at v2.55.0) — and hands it to `builtin_checkdiff()`
/// (diff.c:4297).
///
/// The four attribute states are the four arms of `whitespace_rule()`:
///
/// | attribute | v2.55.0 ws.c | rule |
/// |---|---|---|
/// | `whitespace` (Set) | ws.c:92-100 | every rule that neither loosens an error nor is excluded from the default, plus the configured tab width |
/// | `-whitespace` (Unset) | ws.c:101-103 | the configured tab width alone — no checks at all |
/// | `!whitespace`, or no rule matched (Unspecified) | ws.c:104-106 | `core.whitespace` unchanged |
/// | `whitespace=<list>` (Value) | ws.c:107-109 | `parse_whitespace_rule(<list>)`, which starts from `WS_DEFAULT_RULE` and not from `core.whitespace` |
///
/// The last row is why `-c core.whitespace=-tab-in-indent` cannot switch off a
/// `whitespace=tab-in-indent,...` attribute: the attribute's list is parsed against
/// the *default* rule, so the configured value never enters the answer at all.
pub(crate) struct WsRules<'repo> {
    /// `whitespace_rule_cfg` (ws.c:14): the global, which every arm but the Value
    /// one is expressed in terms of.
    cfg: u32,
    /// Built lazily, and left `None` when there is nothing to read: a bare
    /// repository has no worktree stack, and every failure to build one means the
    /// same thing the Unspecified arm does.
    stack: Option<gix::AttributeStack<'repo>>,
    outcome: gix::attrs::search::Outcome,
    repo: &'repo gix::Repository,
    /// `ll_merge_marker_size()`'s own `static struct attr_check` (merge-ll.c:455-459),
    /// a stack apart from the `whitespace` one, built by its first lookup.
    marker_stack: Option<Option<gix::AttributeStack<'repo>>>,
}

/// The four states `git_check_attr()` can report, owned so the lookup does not keep
/// the outcome borrowed while the rule is being computed.
enum WsAttr {
    /// `whitespace=<list>`.
    Value(String),
    /// `whitespace`.
    Set,
    /// `-whitespace`.
    Unset,
    /// `!whitespace`, or no rule matched the path.
    Unspecified,
}

/// The `all_rule` of `whitespace_rule()`'s Set arm (ws.c:92-100): every entry of
/// `whitespace_rule_names` whose `loosens_error` and `exclude_default` bits are both
/// clear. `cr-at-eol` loosens an error and `tab-in-indent` is excluded from the
/// default, so those two are the ones left out (ws.c:22-31).
const WS_ATTR_ALL: u32 = diff_color::WS_TRAILING_SPACE
    | diff_color::WS_SPACE_BEFORE_TAB
    | diff_color::WS_INDENT_WITH_NON_TAB
    | diff_color::WS_BLANK_AT_EOL
    | diff_color::WS_BLANK_AT_EOF
    | diff_color::WS_INCOMPLETE_LINE;

impl<'repo> WsRules<'repo> {
    /// The stack reads gitattributes in git's check-in direction — the worktree
    /// files first, the index as the fallback — which is what `git_check_attr()`
    /// answers from for a diff.
    pub(crate) fn new(repo: &'repo gix::Repository) -> Self {
        Self {
            repo,
            cfg: diff_color::whitespace_rule_cfg(repo),
            stack: Self::check_stack(repo),
            outcome: gix::attrs::search::Outcome::default(),
            marker_stack: None,
        }
    }

    fn check_stack(repo: &'repo gix::Repository) -> Option<gix::AttributeStack<'repo>> {
        let index = repo.index_or_empty().ok()?;
        // Quiet: the checks report through the stacks the process shares
        // ([`crate::unpack_sparse::check_attrs`]).
        gix::attrs::search::without_parse_reports(|| {
            repo.attributes_only(
                &index,
                gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
            )
            .ok()
        })
    }

    /// `whitespace_rule(istate, pathname)`, without the reports a `whitespace=<list>`
    /// value's parse makes: the rule [`Self::rule`] answers, a contradictory list
    /// included.
    pub(crate) fn for_path(&mut self, path: &gix::bstr::BStr) -> u32 {
        match self.attribute(path) {
            WsAttr::Value(v) => diff_color::parse_whitespace_rule(&v),
            WsAttr::Set => diff_color::ws_tab_width(self.cfg) as u32 | WS_ATTR_ALL,
            WsAttr::Unset => diff_color::ws_tab_width(self.cfg) as u32,
            WsAttr::Unspecified => self.cfg,
        }
    }

    /// `whitespace_rule(istate, pathname)`. A `whitespace=<list>` value is parsed on
    /// every call, so its `tabwidth` warning repeats and its `die()` is the `Err`
    /// (ws.c:107-109).
    pub(crate) fn rule(&mut self, path: &gix::bstr::BStr) -> Result<u32, String> {
        Ok(match self.attribute(path) {
            WsAttr::Value(v) => diff_color::parse_whitespace_rule_reporting(&v)?,
            WsAttr::Set => diff_color::ws_tab_width(self.cfg) as u32 | WS_ATTR_ALL,
            WsAttr::Unset => diff_color::ws_tab_width(self.cfg) as u32,
            WsAttr::Unspecified => self.cfg,
        })
    }

    /// `ll_merge_marker_size(istate, path)` (merge-ll.c:453-470), which
    /// `builtin_checkdiff()` asks next to `whitespace_rule()` (diff.c:4276-4277):
    /// the `conflict-marker-size` gitattribute, or 7 wherever the lookup cannot
    /// answer.
    pub(crate) fn marker_size(&mut self, path: &gix::bstr::BStr) -> usize {
        let default = super::diff_files::DEFAULT_CONFLICT_MARKER_SIZE;
        if path.is_empty() {
            return default;
        }
        let repo = self.repo;
        let Some(stack) = self.marker_stack.get_or_insert_with(|| Self::check_stack(repo)).as_mut() else {
            return default;
        };
        crate::unpack_sparse::check_attrs(repo, crate::unpack_sparse::Check::MarkerSize, path);
        let path = super::cat_file::attr_lookup_path(path);
        let path = path.as_ref();
        let mode = Some(gix::index::entry::Mode::FILE);
        if stack.at_entry(path, mode).is_err() {
            return default;
        }
        self.outcome
            .initialize_with_selection(stack.attributes_collection(), ["conflict-marker-size"]);
        match stack.at_entry(path, mode) {
            Ok(platform) => platform.matching_attributes(&mut self.outcome),
            Err(_) => return default,
        };
        super::rerere::marker_size_from_attr(
            self.outcome.iter_selected().next().map(|m| m.assignment.state),
        )
    }

    /// `git_check_attr()` for the single `whitespace` attribute. Every way the
    /// lookup can decline to answer — no stack, a path the stack cannot descend to,
    /// or the empty path a root tree carries — is Unspecified, which is git's NULL
    /// value and therefore the `core.whitespace` arm.
    fn attribute(&mut self, path: &gix::bstr::BStr) -> WsAttr {
        if path.is_empty() {
            return WsAttr::Unspecified;
        }
        crate::unpack_sparse::check_attrs(self.repo, crate::unpack_sparse::Check::Whitespace, path);
        let path = super::cat_file::attr_lookup_path(path);
        let path = path.as_ref();
        let Some(stack) = self.stack.as_mut() else {
            return WsAttr::Unspecified;
        };
        let mode = Some(gix::index::entry::Mode::FILE);
        // The stack only knows an attribute's name once a file declaring it has been
        // parsed, so descend first, then size the outcome, then match.
        if stack.at_entry(path, mode).is_err() {
            return WsAttr::Unspecified;
        }
        self.outcome.initialize_with_selection(stack.attributes_collection(), ["whitespace"]);
        match stack.at_entry(path, mode) {
            Ok(platform) => platform.matching_attributes(&mut self.outcome),
            Err(_) => return WsAttr::Unspecified,
        };
        match self.outcome.iter_selected().next().map(|m| m.assignment.state) {
            Some(gix::attrs::StateRef::Value(v)) => {
                WsAttr::Value(v.as_bstr().to_str_lossy().into_owned())
            }
            Some(gix::attrs::StateRef::Set) => WsAttr::Set,
            Some(gix::attrs::StateRef::Unset) => WsAttr::Unset,
            _ => WsAttr::Unspecified,
        }
    }
}

/// `checkdiff_consume()` (diff.c): report every added line of `delta` that
/// breaks a whitespace rule into `out`, and say whether any did.
///
/// The hunk text the analysis already produced is what git walks: each `@@`
/// header resets the new-file line counter, and every `+` line is checked and,
/// when it fails, printed under a `<path>:<line>: <problems>.` header. A blank
/// line inside the run the change lengthened at end-of-file additionally trips
/// `blank-at-eof`, which is why the analysis carries that boundary.
fn report_whitespace_to(
    out: &mut Vec<u8>,
    delta: &Delta,
    analysis: &Analysis,
    mut ws_rule: u32,
    marker_size: usize,
    colors: &diff_color::DiffColors,
) -> bool {
    let set = colors.get(diff_color::DiffSlot::New);
    let ws_color = colors.get(diff_color::DiffSlot::Whitespace);
    let reset = colors.reset();
    let Some(hunks) = &analysis.hunks else {
        return false;
    };
    // "symlink being an incomplete line is not a news" (diff.c:4279-4281).
    if matches!(
        delta.new,
        NewSide::Blob(_, EntryKind::Link) | NewSide::Worktree(EntryKind::Link)
    ) {
        ws_rule &= !super::diff_color::WS_INCOMPLETE_LINE;
    }
    let mut found = false;
    let mut lineno = 0usize;
    // `data->last_line_kind` (diff.c:3546-3547): the `\ No newline at end of file`
    // record belongs to whichever side the line before it came from.
    let mut last_line_kind = 0u8;
    for line in hunks.split_inclusive(|&b| b == b'\n') {
        let previous_kind = last_line_kind;
        last_line_kind = line.first().copied().unwrap_or(0);
        if line.starts_with(b"@@") {
            // `@@ -a,b +c,d @@` — the new-side start, minus one so the first
            // line of the hunk lands on `c`.
            lineno = new_hunk_start(line).saturating_sub(1);
            continue;
        }
        match line.first() {
            Some(b' ') => lineno += 1,
            // diff.c:3576-3586: an incomplete last line, reported only when it
            // ends the post-image.
            Some(b'\\') => {
                if ws_rule & super::diff_color::WS_INCOMPLETE_LINE != 0 && previous_kind == b'+' {
                    found = true;
                    let _ = writeln!(
                        out,
                        "{}:{lineno}: {}.",
                        delta.path,
                        super::diff_color::whitespace_error_string(
                            super::diff_color::WS_INCOMPLETE_LINE
                        )
                    );
                }
            }
            Some(b'+') => {
                lineno += 1;
                let body = &line[1..];
                // diff.c:3551-3556: a leftover marker is reported ahead of, and
                // independently of, the whitespace check of the same line.
                if super::diff_files::is_conflict_marker_sized(body, marker_size) {
                    found = true;
                    let _ = writeln!(out, "{}:{lineno}: leftover conflict marker", delta.path);
                }
                let bad = super::diff_color::ws_check(body, ws_rule);
                if bad == 0 {
                    continue;
                }
                found = true;
                let _ = writeln!(
                    out,
                    "{}:{lineno}: {}.",
                    delta.path,
                    super::diff_color::whitespace_error_string(bad)
                );
                // `emit_line(o, set, reset, line, 1)` prints the `+` marker, then
                // `ws_check_emit()` repaints the body around its offending runs
                // (diff.c `checkdiff_consume`).
                push_str(out, set);
                out.push(b'+');
                push_str(out, reset);
                let mut with_nl: Vec<u8> = body.to_vec();
                if !with_nl.ends_with(b"\n") {
                    with_nl.push(b'\n');
                }
                diff_color::ws_check_emit(out, &with_nl, ws_rule, set, reset, ws_color);
            }
            _ => {}
        }
    }

    // `diff_flush_checkdiff` reports `blank-at-eof` once per file rather than per
    // line, naming where the lengthened run of blank lines starts and echoing
    // nothing — it is a property of the file, not of any one added line.
    let (blank_at_eof, _) = analysis.blank_at_eof;
    if ws_rule & super::diff_color::WS_BLANK_AT_EOF != 0 && blank_at_eof != 0 {
        found = true;
        let _ = writeln!(
            out,
            "{}:{blank_at_eof}: {}.",
            delta.path,
            super::diff_color::whitespace_error_string(super::diff_color::WS_BLANK_AT_EOF)
        );
    }
    found
}

/// `--check` for one commit of a history verb: `diff_flush_checkdiff()` over the
/// pairs `log_tree_diff()` queued, in place of every other output format.
///
/// `DIFF_FORMAT_CHECKDIFF` clears the other format bits in `diff_setup_done()`, so
/// a commit under `--check` prints its header and then only this — no patch, no
/// stat, no raw. Returns `o->flags.check_failed`, which `diff_result_code()` turns
/// into the `02` bit of the exit status.
pub(crate) fn commit_check(
    repo: &gix::Repository,
    checks: &mut AttrChecks<'_>,
    out: &mut Vec<u8>,
    commit_id: ObjectId,
    parent: Option<ObjectId>,
    opts: &PatchOpts,
    paths: &[String],
    // Under `diff_from_contents`, the pairs that report a change, by repository-relative name.
    listed: Option<&std::collections::HashSet<Vec<u8>>>,
) -> Result<bool> {
    let colors = &opts.colors;
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;
    let mut specs = match paths.is_empty() {
        true => None,
        false => Some(super::log::PathspecMatcher::new(repo, paths)?),
    };
    let r = patch_render(repo, opts);
    let deltas = commit_deltas(
        repo,
        &mut cache,
        checks.drivers()?,
        commit_id,
        parent,
        opts,
        specs.as_mut(),
        false,
        true,
        None,
    )?;
    let hash_kind = repo.object_hash();
    // `builtin_checkdiff()` asks `whitespace_rule()` per pair (diff.c:4297), so the
    // `whitespace` gitattribute reaches a history verb's `--check` the same way it
    // reaches `git diff --check`.
    let lookups = crate::unpack_sparse::HeldLookups::new(repo);
    let ws_rules = checks.ws_rules();
    let mut found = false;
    let prefix = opts.relative.as_deref().unwrap_or("").as_bytes();
    for queued in &deltas {
        if listed.is_some_and(|set| !set.contains(&[prefix, queued.path.as_slice()].concat())) {
            continue;
        }
        // `run_checkdiff()` sits downstream of `run_diff()`'s type-change split, as
        // the patch path does.
        let halves = split_type_change(queued);
        let steps: Vec<&Delta> = match &halves {
            Some((del, add)) => vec![del, add],
            None => vec![queued],
        };
        for delta in steps {
            let an = analyze(
                &mut cache,
                &repo.objects,
                delta,
                opts.ctx,
                opts.ws,
                opts.indent_heuristic,
                hash_kind,
                None,
                true,
                opts.algorithm,
                None,
                false,
                r.binary,
                opts.func_context,
                &IgnoreOpts {
                    text: opts.text,
                    blank_lines: opts.blank_lines,
                    lines: opts.ignore_lines.clone(),
                    inter_hunk_ctx: opts.inter_hunk_ctx,
                    irreversible_delete: opts.irreversible_delete,
                    loaded: true,
                },
            )?;
            let rule = ws_rules.rule(delta.path.as_bstr()).map_err(|msg| died_in_flush(crate::fatal::die(msg), out.clone()))?;
            let marker_size = ws_rules.marker_size(delta.path.as_bstr());
            found |= report_whitespace_to(out, delta, &an, rule, marker_size, colors);
        }
    }
    lookups.replace(|held| {
        let pairs: Vec<_> = deltas.iter().filter_map(Delta::flush_pair).collect();
        super::filespec::flush_lookups(repo, false, &pairs, &[super::filespec::Pass::Check], &held)
    });
    Ok(found)
}

/// The `+<start>` field of an `@@ -a,b +c,d @@` header.
fn new_hunk_start(header: &[u8]) -> usize {
    let Some(plus) = header.iter().position(|&b| b == b'+') else {
        return 1;
    };
    let digits: Vec<u8> = header[plus + 1..]
        .iter()
        .copied()
        .take_while(u8::is_ascii_digit)
        .collect();
    std::str::from_utf8(&digits)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1)
}

#[cfg(test)]
mod type_change_tests {
    use super::*;

    fn blob_id(byte: u8) -> ObjectId {
        ObjectId::from_bytes_or_panic(&[byte; 20])
    }

    fn pair(old: EntryKind, new: EntryKind) -> Delta {
        Delta::plain(
            BString::from("g.txt"),
            Some((blob_id(1), old)),
            NewSide::Blob(blob_id(2), new),
        )
    }

    /// `run_diff()` (diff.c:5054) compares `S_IFMT & mode`, so a permission change
    /// is not a type change while a blob/symlink or blob/gitlink swap is. Verified
    /// against git 2.55.0: `git diff` over a `100644` → `100755` change prints one
    /// section with `old mode`/`new mode`, and over `100644` → `120000` prints a
    /// deletion section followed by a creation section.
    #[test]
    fn only_a_change_of_s_ifmt_counts_as_a_type_change() {
        assert!(!pair(EntryKind::Blob, EntryKind::BlobExecutable).type_changed());
        assert!(!pair(EntryKind::Blob, EntryKind::Blob).type_changed());
        assert!(pair(EntryKind::Blob, EntryKind::Link).type_changed());
        assert!(pair(EntryKind::Link, EntryKind::BlobExecutable).type_changed());
        assert!(pair(EntryKind::Blob, EntryKind::Commit).type_changed());
        // A creation and a deletion have only one valid side, so neither is one.
        let creation = Delta::plain(
            BString::from("g.txt"),
            None,
            NewSide::Blob(blob_id(2), EntryKind::Link),
        );
        assert!(!creation.type_changed());
        let deletion = Delta::plain(
            BString::from("g.txt"),
            Some((blob_id(1), EntryKind::Blob)),
            NewSide::Absent,
        );
        assert!(!deletion.type_changed());
    }

    /// The two halves `run_diff()` hands to `run_diff_cmd()`: the pre-image against
    /// an invalid post-image, then an invalid pre-image against the post-image. Both
    /// keep the pair's single name, since no rename is ever scored across a type
    /// change.
    #[test]
    fn a_type_change_splits_into_a_deletion_then_a_creation() {
        let p = pair(EntryKind::Blob, EntryKind::Link);
        let (del, add) = split_type_change(&p).expect("blob -> symlink splits");

        assert_eq!(del.path, p.path);
        assert_eq!(del.old.map(|(id, k)| (id, k)), Some((blob_id(1), EntryKind::Blob)));
        assert!(matches!(del.new, NewSide::Absent));
        assert_eq!(del.status, b'D');

        assert_eq!(add.path, p.path);
        assert!(add.old.is_none());
        assert!(matches!(add.new, NewSide::Blob(id, EntryKind::Link) if id == blob_id(2)));
        assert_eq!(add.status, b'A');

        // Everything else stays whole, which is what keeps the split invisible to
        // every pair git renders as one section.
        assert!(split_type_change(&pair(EntryKind::Blob, EntryKind::BlobExecutable)).is_none());
        assert!(split_type_change(&pair(EntryKind::Blob, EntryKind::Blob)).is_none());
    }

    /// A worktree post-image splits the same way, with the creation half still
    /// reading the worktree: that is the half whose content is the new symlink.
    #[test]
    fn a_worktree_type_change_keeps_the_worktree_on_the_creation_half() {
        let p = Delta::plain(
            BString::from("g.txt"),
            Some((blob_id(1), EntryKind::Blob)),
            NewSide::Worktree(EntryKind::Link),
        );
        let (del, add) = split_type_change(&p).expect("blob -> worktree symlink splits");
        assert!(matches!(del.new, NewSide::Absent));
        assert!(matches!(add.new, NewSide::Worktree(EntryKind::Link)));
    }

    /// `diff_change()` swaps the two filespecs, `oid_valid` and the dirty-submodule
    /// bits included, before anything downstream sees the pair. A worktree
    /// post-image therefore becomes a worktree *pre*-image: no id of its own, read
    /// by path — which is the whole of what `-R` on a worktree diff needs.
    #[test]
    fn reversing_moves_the_worktree_side_onto_the_pre_image() {
        let null = ObjectId::null(gix::hash::Kind::Sha1);
        let mut d = Delta::plain(
            BString::from("f.txt"),
            Some((blob_id(1), EntryKind::Blob)),
            NewSide::Worktree(EntryKind::Blob),
        );
        reverse_delta(&mut d, null);
        assert_eq!(d.old, Some((null, EntryKind::Blob)));
        assert!(d.old_worktree, "the file is now the pre-image");
        assert!(matches!(d.new, NewSide::Blob(id, EntryKind::Blob) if id == blob_id(1)));
        // `--raw` prints the post-image id, which after the swap is the object's.
        assert_eq!(d.new_id, Some(blob_id(1)));

        // Reversing a deletion gives a creation, with no worktree side at all.
        let mut d = Delta::plain(
            BString::from("f.txt"),
            Some((blob_id(1), EntryKind::Blob)),
            NewSide::Absent,
        );
        reverse_delta(&mut d, null);
        assert_eq!(d.old, None);
        assert!(!d.old_worktree);
        assert!(matches!(d.new, NewSide::Blob(id, EntryKind::Blob) if id == blob_id(1)));
    }

    /// A worktree gitlink is the one worktree side that carries an id — the commit
    /// the submodule has checked out — so the swap moves that id onto the pre-image
    /// while `--raw` keeps printing what `p->one->oid` holds, and the `-dirty`
    /// marker travels with the side it describes.
    #[test]
    fn reversing_carries_a_submodules_commit_and_dirt_onto_the_pre_image() {
        let null = ObjectId::null(gix::hash::Kind::Sha1);
        let mut d = Delta::plain(
            BString::from("sub"),
            Some((blob_id(1), EntryKind::Commit)),
            NewSide::Worktree(EntryKind::Commit),
        );
        d.new_commit = Some(blob_id(2));
        d.dirty_submodule = 1;
        d.new_id = None; // the submodule moved, so git prints all-zero for it
        reverse_delta(&mut d, null);
        assert_eq!(d.old, Some((blob_id(2), EntryKind::Commit)));
        assert!(d.old_worktree);
        assert_eq!(d.old_dirty_submodule, 1);
        assert_eq!(d.dirty_submodule, 0);
        assert_eq!(d.old_raw_id, None, "a moved submodule has no printable id");
        assert!(matches!(d.new, NewSide::Blob(id, EntryKind::Commit) if id == blob_id(1)));
    }
}
